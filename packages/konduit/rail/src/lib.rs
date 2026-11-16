//! The konduit side of the outbound rail boundary.
//!
//! Konduit verifies inbound and owns its own fee and time margin; a rail
//! owns its network, its addressing and its settlement. This crate is the
//! whole of what the two say to each other: the constraints konduit
//! supplies, the terms a rail reports back, and nothing about HTTP.
//!
//! A rail is compiled in and selected by configuration at startup, which
//! is what [`Registry`] holds.

pub mod commit;
pub mod quote;

pub mod fx;

pub mod registry;
pub use registry::Registry;

use konduit_core::{Duration, Lock};
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};

/// The name no rail may take: it is konduit's own, for what no rail owns.
pub const RESERVED_NAME: &str = "konduit";

/// A duration forward from now, never a point in time.
///
/// `konduit_core::Duration` is used both ways across these crates, and
/// the boundary is where the two get mixed: every timeout here is
/// relative, and a rail converts back to absolute exactly once, when it
/// builds its own outbound commitment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[repr(transparent)]
pub struct Relative(pub Duration);

impl Relative {
    pub fn from_millis(millis: u64) -> Self {
        Self(Duration::from_millis(millis))
    }

    pub fn from_secs(secs: u64) -> Self {
        Self(Duration::from_secs(secs))
    }

    /// The absolute deadline this names, given the clock reading `now`.
    pub fn absolute(&self, now: Duration) -> Duration {
        now.saturating_add(self.0)
    }

    /// How long is left of an absolute `deadline`, zero once past it.
    pub fn until(deadline: Duration, now: Duration) -> Self {
        Self(deadline.saturating_sub(now))
    }

    pub fn saturating_sub(self, rhs: Self) -> Self {
        Self(self.0.saturating_sub(rhs.0))
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_zero()
    }
}

impl std::fmt::Display for Relative {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What konduit has verified it can claim, net of konduit's own fee and
/// time margin. A rail spends at most `amount`, resolves before
/// `timeout`, and commits against `lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Constraints {
    /// In the instance asset, net of konduit's fee.
    pub amount: u64,
    /// Net of konduit's time margin.
    pub timeout: Relative,
    pub lock: Lock,
}

/// A rail's own instruction type, as it arrives over a content-negotiated
/// boundary. Both codecs, because the boundary serves both.
pub trait Instruction: for<'de> Deserialize<'de> + for<'b> minicbor::Decode<'b, ()> + Send {}

impl<T> Instruction for T where
    T: for<'de> Deserialize<'de> + for<'b> minicbor::Decode<'b, ()> + Send
{
}

/// An instruction still in the codec it arrived in: konduit does not
/// parse instructions, it carries them, and the variant says which codec
/// to read it back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Encoded {
    Json(Vec<u8>),
    Cbor(Vec<u8>),
}

impl Encoded {
    /// Deserializes into a rail's own instruction type. The erasing layer
    /// calls this, so no rail hand rolls `bad-instruction`.
    pub fn decode<T: Instruction>(&self) -> Result<T, quote::Error> {
        match self {
            Self::Json(bytes) => serde_json::from_slice(bytes)
                .map_err(|err| quote::Error::BadInstruction(err.to_string())),
            Self::Cbor(bytes) => {
                minicbor::decode(bytes).map_err(|err| quote::Error::BadInstruction(err.to_string()))
            }
        }
    }
}

/// Konduit supplies the inbound constraints and the rail owns everything
/// after them, so constraints come first. Each operation takes the rail's
/// own instruction type. The quote amount is explicit and the commit
/// amount is part of the commit instruction, allowing a rail to quote on a
/// different amount from the eventual commitment. Konduit contributes only
/// what it has verified — the constraints a commit stays within.
pub trait Rail: Send + Sync {
    /// Identifier, and the config key. Konduit serves it at `/pay/{NAME}/`.
    const NAME: &'static str;
    type QuoteInstruction: Instruction;
    type CommitInstruction: Instruction;

    /// Establish what the rail's network costs to carry the request.
    /// `quote::Error` is a handled rail/domain failure; errors reaching the
    /// adaptor over HTTP (for example, the server being unreachable) belong
    /// to the client call and are not represented here.
    fn quote(
        &self,
        request: quote::Request<Self::QuoteInstruction>,
    ) -> impl Future<Output = Result<quote::Response, quote::Error>> + Send;

    /// Commit outbound within the request's constraints. The lock is the
    /// idempotency key: repeated commits under one lock pay at most once.
    /// A handled refusal or downstream failure is `commit::Error`; only a
    /// successful or pending commit is `commit::Response`.
    fn commit(
        &self,
        request: commit::Request<Self::CommitInstruction>,
    ) -> impl Future<Output = Result<commit::Response, commit::Error>> + Send;

    /// Delayed resolution. A rail caches a revealed secret at least as
    /// long as the corresponding commitment timeout.
    fn reveal(&self, lock: &Lock) -> impl Future<Output = commit::Resolution> + Send;
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// [`Rail`] with its associated types erased, so the registry can hold
/// one of each. Deserializing the instruction happens here, which is why
/// `bad-instruction` is nobody's hand rolled error.
pub trait DynRail: Send + Sync {
    fn name(&self) -> &'static str;

    fn quote<'a>(
        &'a self,
        request: quote::Request<&'a Encoded>,
    ) -> BoxFuture<'a, Result<quote::Response, quote::Error>>;

    fn commit<'a>(
        &'a self,
        request: commit::Request<&'a Encoded>,
    ) -> BoxFuture<'a, Result<commit::Response, commit::Error>>;

    fn reveal<'a>(&'a self, lock: &'a Lock) -> BoxFuture<'a, commit::Resolution>;
}

impl<R: Rail> DynRail for R {
    fn name(&self) -> &'static str {
        R::NAME
    }

    fn quote<'a>(
        &'a self,
        request: quote::Request<&'a Encoded>,
    ) -> BoxFuture<'a, Result<quote::Response, quote::Error>> {
        Box::pin(async move {
            let instruction = request.instruction.decode::<R::QuoteInstruction>()?;
            Rail::quote(
                self,
                quote::Request {
                    amount: request.amount,
                    instruction,
                },
            )
            .await
        })
    }

    fn commit<'a>(
        &'a self,
        request: commit::Request<&'a Encoded>,
    ) -> BoxFuture<'a, Result<commit::Response, commit::Error>> {
        Box::pin(async move {
            match request.instruction.decode::<R::CommitInstruction>() {
                Ok(instruction) => {
                    Rail::commit(
                        self,
                        commit::Request {
                            constraints: request.constraints,
                            instruction,
                        },
                    )
                    .await
                }
                Err(error) => Err(commit::BeforeError::Quote(error).into()),
            }
        })
    }

    fn reveal<'a>(&'a self, lock: &'a Lock) -> BoxFuture<'a, commit::Resolution> {
        Box::pin(Rail::reveal(self, lock))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minicbor::{Decode, Encode};

    /// Amount included, as a rail's own quote instruction carries it.
    #[derive(Debug, Serialize, Deserialize, Encode, Decode)]
    struct Outbound(#[n(0)] u64);

    #[derive(Debug, Serialize, Deserialize, Encode, Decode)]
    struct Payee(#[n(0)] u64);

    struct Stub;

    impl Rail for Stub {
        const NAME: &'static str = "stub";
        type QuoteInstruction = Payee;
        type CommitInstruction = Outbound;

        async fn quote(
            &self,
            request: quote::Request<Payee>,
        ) -> Result<quote::Response, quote::Error> {
            Ok(quote::Response {
                fee: request.amount,
                timeout: Relative::from_secs(1),
            })
        }

        async fn commit(
            &self,
            _: commit::Request<Outbound>,
        ) -> Result<commit::Response, commit::Error> {
            Ok(commit::Response::Pending)
        }

        async fn reveal(&self, _: &Lock) -> commit::Resolution {
            commit::Resolution::Unknown
        }
    }

    struct Reserved;

    impl Rail for Reserved {
        const NAME: &'static str = RESERVED_NAME;
        type QuoteInstruction = Payee;
        type CommitInstruction = Outbound;

        async fn quote(&self, _: quote::Request<Payee>) -> Result<quote::Response, quote::Error> {
            unreachable!()
        }
        async fn commit(
            &self,
            _: commit::Request<Outbound>,
        ) -> Result<commit::Response, commit::Error> {
            unreachable!()
        }
        async fn reveal(&self, _: &Lock) -> commit::Resolution {
            unreachable!()
        }
    }

    fn constraints() -> Constraints {
        Constraints {
            amount: 100,
            timeout: Relative::from_secs(10),
            lock: Lock([0; 32]),
        }
    }

    #[test]
    fn konduit_is_rejected_at_registration() {
        let mut registry = Registry::new();
        assert_eq!(registry.insert(Reserved), Err(registry::Error::Reserved));
        assert!(registry.is_empty());
    }

    #[test]
    fn one_rail_per_name() {
        let mut registry = Registry::new();
        assert!(registry.insert(Stub).is_ok());
        assert_eq!(
            registry.insert(Stub),
            Err(registry::Error::Duplicate("stub"))
        );
        assert_eq!(registry.names(), vec!["stub"]);
    }

    #[test]
    fn an_instruction_reaches_a_rail_in_either_codec() {
        let mut registry = Registry::new();
        registry.insert(Stub).unwrap();
        let rail = registry.get("stub").unwrap().clone();

        let json = Encoded::Json(serde_json::to_vec(&Payee(42)).unwrap());
        let mut buf = Vec::new();
        minicbor::encode(Payee(42), &mut buf).unwrap();
        let cbor = Encoded::Cbor(buf);

        for instruction in [json, cbor] {
            let quoted = futures_lite_block_on(rail.quote(quote::Request {
                amount: 42,
                instruction: &instruction,
            }));
            assert_eq!(quoted.unwrap().fee, 42);
        }
    }

    #[test]
    fn an_undecodable_instruction_is_a_pre_commitment_failure() {
        let mut registry = Registry::new();
        registry.insert(Stub).unwrap();
        let rail = registry.get("stub").unwrap().clone();
        let instruction = Encoded::Json(b"not an outbound".to_vec());

        let error = futures_lite_block_on(rail.commit(commit::Request {
            constraints: constraints(),
            instruction: &instruction,
        }))
        .unwrap_err();
        assert_eq!(error.slug(), "bad-instruction");
    }

    /// Enough of an executor to poll a future that never yields, so the
    /// crate's tests need no runtime of their own.
    fn futures_lite_block_on<T>(future: impl Future<Output = T>) -> T {
        use std::task::{Context, Poll, Waker};
        let mut future = Box::pin(future);
        let mut cx = Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("stub rail futures never yield"),
        }
    }
}
