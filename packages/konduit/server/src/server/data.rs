use crate::server::mediation::MediaType;
use crate::{
    Channel, Invoices, Margins, admin,
    channel::{self, apply_locked, apply_secrets, apply_squash, apply_timeout},
    db, margins,
    time::{self, now},
};
use cln_dto::invoice;
use konduit_core::{Keytag, Receipt, Squash};
use konduit_l2_dto::{commit, info, quote, squash};
use konduit_rail::{
    Encoded, RESERVED_NAME, Registry, Relative, commit as rail_commit, quote as rail_quote,
};
/// Actix web server "Data" ie the context of handlers.
use std::sync::Arc;
use tokio::sync::RwLock;

/// An instruction is carried in whichever codec the request was in, so
/// the rail decodes it with that one.
fn encoded(codec: MediaType, instruction: Vec<u8>) -> Encoded {
    match codec {
        MediaType::Json => Encoded::Json(instruction),
        MediaType::Cbor => Encoded::Cbor(instruction),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// This should be impossible
    #[error("no time")]
    Time(#[from] time::Error),

    /// A problem raised by a rail, or by konduit itself. Slug and
    /// status come with it; this type adds nothing.
    #[error("{slug}: {detail}")]
    Problem {
        slug: &'static str,
        status: u16,
        detail: String,
    },

    #[error("no such rail: {0}")]
    NoRail(String),

    #[error("Missing middleware data")]
    Auth,

    #[error("No channel")]
    NoChannel,

    #[error("channel : {0}")]
    Channel(#[from] channel::Error),

    #[error("DB Contended")]
    DbContended,

    #[error("DB returned: {0}")]
    DbBackend(String),

    #[error("commitment: {0}")]
    Commitment(#[from] CommitmentError),

    #[error("Other")]
    Other,
}

impl From<rail_quote::Error> for Error {
    fn from(problem: rail_quote::Error) -> Self {
        Error::Problem {
            slug: problem.slug(),
            status: problem.status(),
            detail: problem.detail(),
        }
    }
}

impl From<rail_commit::Error> for Error {
    fn from(problem: rail_commit::Error) -> Self {
        Error::Problem {
            slug: problem.slug(),
            status: problem.status(),
            detail: problem.detail(),
        }
    }
}

impl From<margins::Error> for Error {
    fn from(problem: margins::Error) -> Self {
        Error::Problem {
            slug: problem.slug(),
            status: problem.status(),
            detail: problem.to_string(),
        }
    }
}

impl From<db::Error> for Error {
    fn from(value: db::Error) -> Self {
        match value {
            db::Error::Contended => Error::DbContended,
            db::Error::Backend(error) => Error::DbBackend(error),
            db::Error::NoChannel => Error::NoChannel,
            db::Error::Channel(error) => Error::Channel(error),
        }
    }
}

pub struct Data {
    /// The rails this adaptor was configured with. Nothing here knows
    /// which they are.
    rails: Arc<Registry>,
    /// Konduit's own invoices, for a payment that ends here.
    invoices: Arc<Invoices>,
    db: Arc<db::Db>,
    fx: Arc<RwLock<fx_client::State>>,
    info: Arc<info::Response<info::TxHelp>>,
    /// Konduit's own fee and time margin, and the only place either is
    /// added or stripped.
    margins: Margins,
    admin: Arc<dyn admin::SyncApi + Send + Sync + 'static>,
}

impl Data {
    pub fn new(
        rails: Arc<Registry>,
        invoices: Arc<Invoices>,
        db: Arc<db::Db>,
        fx: Arc<RwLock<fx_client::State>>,
        info: Arc<info::Response<info::TxHelp>>,
        margins: Margins,
        admin: Arc<dyn admin::SyncApi + Send + Sync + 'static>,
    ) -> Self {
        Self {
            rails,
            invoices,
            db,
            fx,
            info,
            margins,
            admin,
        }
    }

    pub fn fx(&self) -> Arc<tokio::sync::RwLock<fx_client::State>> {
        self.fx.clone()
    }

    pub fn db(&self) -> Arc<db::Db> {
        self.db.clone()
    }

    pub fn rails(&self) -> Arc<Registry> {
        self.rails.clone()
    }

    pub fn admin(&self) -> Arc<dyn admin::SyncApi + Send + Sync + 'static> {
        self.admin.clone()
    }

    pub fn info(&self) -> Arc<info::Response<info::TxHelp>> {
        self.info.clone()
    }

    pub fn channel(&self, keytag: &Keytag) -> Result<Channel, Error> {
        self.db.get(keytag)?.ok_or(Error::NoChannel)
    }

    pub fn receipt(&self, keytag: &Keytag) -> Result<Option<Receipt>, Error> {
        Ok(self.channel(keytag)?.receipt().to_owned())
    }

    #[tracing::instrument(name = "server.squash_proposal", level = "debug", skip_all)]
    pub fn squash_proposal(&self, keytag: &Keytag) -> Result<squash::Proposal, Error> {
        self.db().update(keytag, apply_timeout(now()?))?;
        Ok(self.channel(keytag)?.propose_squash()?)
    }

    // FIXME :: This is permissive against stale and bad squashes
    #[tracing::instrument(name = "server.squash", level = "debug", skip_all)]
    pub fn squash(&self, keytag: &Keytag, squash: Squash) -> Result<(), Error> {
        match self.db().update(keytag, apply_squash(squash)) {
            Ok(()) | Err(db::Error::Channel(channel::Error::Receipt(_))) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Konduit's own invoice, for a payment that ends here.
    #[tracing::instrument(name = "server.invoice", skip_all, fields(amount = request.amount))]
    pub fn invoice(&self, request: invoice::Request) -> Result<invoice::Response, Error> {
        let invoice = self.invoices.insert(request.amount, now()?);
        // The lock isn't known until the invoice is created; logged here
        // (rather than as an instrument field) so it can be matched
        // against the same lock in quote/pay spans, including across
        // separate terminals.
        tracing::info!(lock = %invoice.lock, "server.invoice_created");
        Ok(invoice::Response {
            payee: self.info.channel_parameters.adaptor_key,
            amount: invoice.amount,
            lock: invoice.lock,
            timeout: invoice.timeout,
        })
    }

    /// What it costs to be carried by `rail`: its terms, padded with
    /// konduit's. The reserved name has nothing downstream to ask.
    #[tracing::instrument(name = "server.quote", skip_all, fields(rail, amount = request.amount))]
    pub async fn quote(
        &self,
        keytag: &Keytag,
        rail: &str,
        request: quote::Request,
        codec: MediaType,
    ) -> Result<quote::Response, Error> {
        let channel = self.channel(keytag)?;
        let downstream = if rail == RESERVED_NAME {
            rail_quote::Response {
                fee: 0,
                timeout: Relative(konduit_core::Duration::from_millis(0)),
            }
        } else {
            // The amount is the rail's to read out of the instruction.
            // Konduit keeps its own copy for the arithmetic below, and
            // tells the rail nothing it did not instruct.
            let instruction = encoded(codec, request.instruction);
            self.rail(rail)?
                .quote(rail_quote::Request {
                    amount: request.amount,
                    instruction: &instruction,
                })
                .await?
        };
        let offered = self.margins.pad(downstream);
        let index = channel.can_commit(request.amount + offered.fee)?;
        Ok(quote::Response {
            index,
            amount: request.amount + offered.fee,
            fee: offered.fee,
            relative_timeout: offered.timeout.0.as_millis() as u64,
        })
    }

    /// Verifies the inbound commitment, strips konduit's fee and margin
    /// off it, and hands what is left to `rail` with the consumer's
    /// instruction. The reserved name has no rail: the payment ends
    /// here, and konduit reveals its own secret.
    #[tracing::instrument(name = "server.commit", skip_all, fields(rail, lock = %request.inbound.lock()))]
    pub async fn commit(
        &self,
        keytag: &Keytag,
        rail: &str,
        request: commit::Request,
        codec: MediaType,
    ) -> Result<commit::Response, Error> {
        // Konduit's alone: that the channel is backed, and that the
        // cheque is one it can claim.
        self.channel(keytag)?.assert_backed()?;
        // Konduit's fee and margin come off here and nowhere else. A
        // cheque that cannot cover them calls no rail — and is not
        // banked either: refusing before the receipt is what keeps a
        // cheque konduit will not honour out of it, which is cheaper
        // than taking it in and trying to drop it afterwards.
        let constraints = self.margins.strip(&request.inbound, now()?)?;
        self.db()
            .update(keytag, apply_locked(request.inbound.clone()))?;

        let outcome = if rail == RESERVED_NAME {
            // Konduit is the payee, and pays itself out of what is left
            // after its own fee — being the end of the route is not a
            // discount.
            match self
                .invoices
                .reveal(&constraints.lock, constraints.amount, now()?)
            {
                Ok(secret) => rail_commit::Response::Success(secret),
                Err(err) => {
                    return Err(rail_commit::Error::from(rail_commit::BeforeError::Quote(
                        rail_quote::Error::Unroutable(err.to_string()),
                    ))
                    .into());
                }
            }
        } else {
            let instruction = encoded(codec, request.instruction);
            let start = std::time::Instant::now();
            let outcome = self
                .rail(rail)?
                .commit(rail_commit::Request {
                    constraints,
                    instruction: &instruction,
                })
                .await;
            let elapsed_ms = start.elapsed().as_millis() as u64;
            if elapsed_ms >= SLOW_COMMIT_MS {
                let outcome = match &outcome {
                    Ok(rail_commit::Response::Success(_)) => "success",
                    Ok(rail_commit::Response::Pending) => "pending",
                    Err(_) => "error",
                };
                tracing::warn!(rail, elapsed_ms, outcome, "server.commit_slow");
            }
            outcome?
        };

        match outcome {
            rail_commit::Response::Success(secret) => {
                // The span holds the lock. Never log the secret itself.
                tracing::info!("server.secret_revealed");
                self.db().update(keytag, apply_secrets(vec![secret]))?;
                Ok(commit::Response::Success(secret))
            }
            // Committed and unresolved: the consumer polls squash
            // status, where the secret arrives as an unlocked cheque.
            rail_commit::Response::Pending => Ok(commit::Response::Pending),
        }
    }

    fn rail(&self, name: &str) -> Result<&Arc<dyn konduit_rail::DynRail>, Error> {
        self.rails
            .get(name)
            .ok_or_else(|| Error::NoRail(name.to_string()))
    }

    // FIXME :: REMOVE THIS TEMPORARY PATCH!!
    #[tracing::instrument(name = "server.squash_status", level = "debug", skip_all)]
    pub fn squash_status(&self, keytag: &Keytag) -> Result<squash::Response, Error> {
        let squash_proposal = self.squash_proposal(keytag)?;
        Ok(squash::Response::Incomplete(squash_proposal))
    }
}

/// A rail commit taking at least this long is logged (`server.commit_slow`): a client
/// waits about 10 s for its answer.
const SLOW_COMMIT_MS: u64 = 5_000;

/// Konduit's own grounds for not committing. Note what is absent: the
/// lock. Konduit takes it from the cheque and compares it to nothing —
/// whether an instruction disagrees with it is the rail's question, and
/// its pre-commit error to raise.
#[derive(Debug, thiserror::Error)]
pub enum CommitmentError {
    #[error("no or insufficient fee")]
    Fee,
    #[error("no or insufficient time")]
    Time,
}
