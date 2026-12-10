use crate::core::{Keytag, Locked, Tag};
use http_client::{ClientError, Decoder, HeaderPolicy, Transport, codec, header_policy};
use konduit_l2_dto::{commit, info, quote, receipt, squash};

const HEADER_NAME_KEYTAG: &str = "KONDUIT";

/// What went wrong asking an adaptor. Every [`Adaptor`] call fails with one, inside its
/// `anyhow::Error`: downcast to tell them apart.
///
/// The server answers some refusals as its error json (`Refused`, with a slug), and others as
/// bare text; the bare texts a client acts on are classified here, once (`NoChannel`,
/// `NoReceipt`), until the server sends slugs for them too.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// No answer: not up, not tunnelled, timed out. The innermost cause.
    #[error("unreachable ({0})")]
    Unreachable(String),
    /// It answered no, with its error json.
    #[error("refused: {}: {}", .0.slug, tidy(&.0.detail))]
    Refused(konduit_l2_dto::Error),
    /// It answered a quote with no, with its error json: the detail is what we learn.
    #[error("quote failed: {}", tidy(&.0.detail))]
    QuoteFailed(konduit_l2_dto::Error),
    /// It has no record of the channel (keytag) asked about.
    #[error("doesn't know the channel")]
    NoChannel,
    /// It knows the channel, but holds no squash from us yet: it takes no quote or cheque
    /// until it has the null squash.
    #[error("squash required: it holds none from us yet")]
    NoReceipt,
    /// It answered no, as bare text.
    #[error("{status}: {body}")]
    Rejected { status: String, body: String },
    /// It answered, but not in a shape we read.
    #[error("unreadable answer ({0})")]
    Unreadable(String),
    /// Ours: the request couldn't be made.
    #[error("{0}")]
    Request(String),
}

impl Error {
    /// The error inside `e`, if `e` is from asking an adaptor.
    pub fn of(e: &anyhow::Error) -> Option<&Self> {
        e.downcast_ref()
    }

    fn from_client<T, E, D>(e: ClientError<T, E, D>) -> Self
    where
        ClientError<T, E, D>: std::error::Error,
    {
        match &e {
            ClientError::Transport(_) => Self::Unreachable(innermost(&e)),
            ClientError::Decode(_) => Self::Unreadable(innermost(&e)),
            ClientError::Status(status, body) => {
                let body = body.as_deref().unwrap_or_default();
                if let Ok(error) =
                    Decoder::<konduit_l2_dto::Error>::decode(&codec::Json, body.as_bytes())
                {
                    return Self::Refused(error);
                }
                let body = body.strip_prefix("data: ").unwrap_or(body).trim();
                if body.contains("No channel") {
                    Self::NoChannel
                } else if body.contains("no receipt") {
                    Self::NoReceipt
                } else {
                    Self::Rejected {
                        status: status.to_string(),
                        body: body.to_string(),
                    }
                }
            }
            ClientError::Encode(_) | ClientError::Http(_) | ClientError::BuilderCorrupted => {
                Self::Request(innermost(&e))
            }
        }
    }
}

fn into_anyhow<T, E, D>(e: ClientError<T, E, D>) -> anyhow::Error
where
    ClientError<T, E, D>: std::error::Error,
{
    Error::from_client(e).into()
}

/// The last cause in `e`'s chain: what actually happened (`Connection refused (os error 111)`),
/// without the layers that wrap it.
fn innermost(e: &dyn std::error::Error) -> String {
    let mut at = e;
    while let Some(next) = at.source() {
        at = next;
    }
    at.to_string()
}

/// What the http client writes for an answer that isn't a success.
const STATUS_ERROR: &str = "Server returned status error: ";
const MSG: &str = ", Msg: ";

/// A refusal's detail, as a person reads it. A rail relays its peer's failure in the detail, as
/// the http client wrote it: `Server returned status error: <status>, Msg: Some("<body>")`
/// becomes `<status>: <body>`, a body that is an error json `<slug>: <detail>`, the server's
/// `data: ` label dropped; nested ones too.
pub(crate) fn tidy(msg: &str) -> String {
    let Some(at) = msg.find(STATUS_ERROR) else {
        return msg.split_whitespace().collect::<Vec<_>>().join(" ");
    };
    let (head, rest) = msg.split_at(at);
    let rest = &rest[STATUS_ERROR.len()..];
    let Some(comma) = rest.find(MSG) else {
        return msg.to_string();
    };
    let status = &rest[..comma];
    let rest = &rest[comma + MSG.len()..];
    let (body, tail) = if let Some(tail) = rest.strip_prefix("None") {
        (None, tail)
    } else if let Some(quoted) = rest.strip_prefix("Some(")
        && let Some((body, after)) = debug_str(quoted)
        && let Some(tail) = after.strip_prefix(')')
    {
        (Some(body), tail)
    } else {
        return msg.to_string();
    };
    let body =
        body.map(
            |b| match Decoder::<konduit_l2_dto::Error>::decode(&codec::Json, b.as_bytes()) {
                Ok(e) => format!("{}: {}", e.slug, tidy(&e.detail)),
                Err(_) => tidy(b.strip_prefix("data: ").unwrap_or(&b)),
            },
        );
    let shown = match body {
        Some(body) => format!("{status}: {body}"),
        None => status.to_string(),
    };
    format!("{head}{shown}{}", tidy(tail))
}

/// A string literal as `{:?}` writes it, at the start of `s`: its value, and what follows.
fn debug_str(s: &str) -> Option<(String, &str)> {
    let mut chars = s.strip_prefix('"')?.char_indices();
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &s[i + 2..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '0' => out.push('\0'),
                'u' => {
                    let mut hex = String::new();
                    for (_, c) in chars.by_ref() {
                        match c {
                            '{' => {}
                            '}' => break,
                            c => hex.push(c),
                        }
                    }
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

pub type Client<T> = http_client::Client<T, codec::Json>;

pub struct Adaptor<T: Transport> {
    http_client: Client<T>,
    info: info::Response<info::TxHelp>,
    keytag: Option<(Tag, String)>,
}

/// An isomorphic Adaptor (a.k.a konduit-server) client that selectively pick a platform-compatible
/// http client internally. From the outside, it provides the exact same interface.
impl<T: Transport> Adaptor<T> {
    pub async fn new(http_client: Client<T>, keytag: Option<&Keytag>) -> anyhow::Result<Self> {
        let info = http_client
            .get::<info::Response<info::TxHelp>>("/info")
            .await
            .map_err(into_anyhow)?;
        Ok(Self::with_info(http_client, info, keytag))
    }

    /// As [`Self::new`], with `/info` as already known: asks nothing.
    pub fn with_info(
        http_client: Client<T>,
        info: info::Response<info::TxHelp>,
        keytag: Option<&Keytag>,
    ) -> Self {
        let mut adaptor = Self {
            http_client,
            info,
            keytag: None,
        };
        adaptor.set_keytag(keytag);
        adaptor
    }

    fn with_keytag_header(&self) -> Vec<Box<dyn HeaderPolicy>> {
        let mut headers = vec![];

        if let Some((_, keytag)) = self.keytag.as_ref() {
            headers.push(header_policy::Custom::new(HEADER_NAME_KEYTAG, keytag).boxed());
        }

        headers
    }

    pub fn set_keytag(&mut self, keytag: Option<&Keytag>) {
        self.keytag = keytag.map(|k| {
            let (_, tag) = k.split();
            (tag, k.to_string())
        });
    }

    pub fn info(&self) -> &info::Response<info::TxHelp> {
        &self.info
    }

    pub fn tag(&self) -> Option<&Tag> {
        self.keytag.as_ref().map(|(tag, _)| tag)
    }

    pub fn base_url(&self) -> &str {
        self.http_client.base_url()
    }

    pub async fn receipt(&self) -> anyhow::Result<receipt::Response> {
        self.http_client
            .get_with_headers::<receipt::Response>(
                "/pay/konduit/receipt",
                self.with_keytag_header(),
            )
            .await
            .map_err(into_anyhow)
    }

    /// What `rail` charges to carry `amount`, konduit's own terms
    /// included. `instruction` is the rail's, and empty for the reserved
    /// `konduit` name.
    pub async fn quote(
        &self,
        rail: &str,
        amount: u64,
        instruction: Vec<u8>,
    ) -> anyhow::Result<quote::Response> {
        let request = quote::Request {
            amount,
            instruction,
        };
        self.http_client
            .post_with_headers::<quote::Request, quote::Response>(
                &format!("/pay/{rail}/quote"),
                &request,
                self.with_keytag_header(),
            )
            .await
            .map_err(|e| match Error::from_client(e) {
                Error::Refused(error) => Error::QuoteFailed(error).into(),
                e => e.into(),
            })
    }

    /// Submit the commit stage of a pay flow to `/pay/{rail}/commit`. A refusal comes back as
    /// [`Error::Refused`].
    pub async fn commit(
        &self,
        rail: &str,
        inbound: Locked,
        instruction: Vec<u8>,
    ) -> anyhow::Result<commit::Response> {
        let request = commit::Request {
            inbound,
            instruction,
        };
        self.http_client
            .post_with_headers::<commit::Request, commit::Response>(
                &format!("/pay/{rail}/commit"),
                &request,
                self.with_keytag_header(),
            )
            .await
            .map_err(into_anyhow)
    }

    /// Where the inbound leg stands: what konduit expects signed next,
    /// and the unlocked cheques a pending payment has resolved into.
    pub async fn squash_status(&self) -> anyhow::Result<squash::Response> {
        self.http_client
            .get_with_headers::<squash::Response>("/pay/konduit/squash", self.with_keytag_header())
            .await
            .map_err(into_anyhow)
    }

    // FIXME : This used to be cbor,
    // but everything else is json.
    // The newer http_client does not support switching between encodings.
    // Rather than hacking this back to where it was,
    // we need to fix this elsewhere: the server, and then permit the client to
    // switch between json and cbor.
    pub async fn squash(&self, squash: squash::Request) -> anyhow::Result<squash::Response> {
        let headers = self.with_keytag_header();

        let res = self
            .http_client
            .post_with_headers::<squash::Request, squash::Response>(
                "/pay/konduit/squash",
                &squash,
                headers,
            )
            .await;
        res.map_err(into_anyhow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type E = ClientError<std::io::Error, std::io::Error, std::io::Error>;

    fn status(code: u16, body: Option<&str>) -> Error {
        let code = http::StatusCode::from_u16(code).unwrap();
        Error::from_client(E::Status(code, body.map(str::to_string)))
    }

    /// As the http client writes it.
    fn status_text(status: &str, body: Option<&str>) -> String {
        format!("{STATUS_ERROR}{status}{MSG}{:?}", body)
    }

    #[test]
    fn bare_text_answers_are_classified() {
        assert_eq!(status(400, Some("data: No channel")), Error::NoChannel);
        assert_eq!(
            status(
                400,
                Some("data: channel : no receipt: submit a null squash first")
            ),
            Error::NoReceipt
        );
        let e = status(400, Some("data: channel : insufficient funds"));
        assert_eq!(
            e.to_string(),
            "400 Bad Request: channel : insufficient funds"
        );
        assert_eq!(status(500, None).to_string(), "500 Internal Server Error: ");
    }

    #[test]
    fn a_refused_quote_says_quote_failed_and_the_detail_alone() {
        let e = Error::QuoteFailed(konduit_l2_dto::Error {
            slug: "unroutable".into(),
            status: 422,
            detail: "no route found".into(),
        });
        assert_eq!(e.to_string(), "quote failed: no route found");
    }

    #[test]
    fn an_error_json_is_a_refusal() {
        let body = r#"{"slug":"unroutable","status":422,"detail":"no route"}"#;
        let e = status(422, Some(body));
        assert!(matches!(&e, Error::Refused(r) if r.slug == "unroutable"));
        assert_eq!(e.to_string(), "refused: unroutable: no route");
    }

    /// The smoke run's cln failure: the gateway's 503, relaying the merchant's 400.
    #[test]
    fn a_relayed_answer_reads_through() {
        let inner = status_text("400 Bad Request", Some("data: No channel"));
        let body = serde_json::json!({
            "slug": "rail-unavailable", "status": 503, "detail": inner,
        })
        .to_string();
        assert_eq!(
            status(503, Some(&body)).to_string(),
            "refused: rail-unavailable: 400 Bad Request: No channel"
        );
    }

    #[test]
    fn unreachable_names_the_innermost_cause() {
        let cause =
            std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "connection refused");
        let e = Error::from_client(E::Transport(cause));
        assert_eq!(e.to_string(), "unreachable (connection refused)");
    }

    #[test]
    fn debug_strings_unescape() {
        let s = format!("{:?})rest", "a \"b\"\n\u{7}é");
        assert_eq!(
            debug_str(&s),
            Some(("a \"b\"\n\u{7}é".to_string(), ")rest"))
        );
    }
}
