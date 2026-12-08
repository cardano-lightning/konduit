//! Failures as a person reads them: one line, the http client's debug shapes tidied away, and,
//! where the cause is recognised, what to do about it.

/// What the http client writes for an answer that isn't a success.
const STATUS_ERROR: &str = "Server returned status error: ";
const MSG: &str = ", Msg: ";

/// The one line `main` writes for a failure.
pub fn line(e: &anyhow::Error) -> String {
    let text = tidy(&format!("{e:#}"));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `msg` with each `Server returned status error: <status>, Msg: Some("<body>")` written
/// `<status>: <body>`; a body that is the adaptor's error json as `<slug>: <detail>`; the
/// server's `data: ` label dropped. Nested ones too (a rail relays its peer's answer).
pub fn tidy(msg: &str) -> String {
    let Some(at) = msg.find(STATUS_ERROR) else {
        return msg.to_string();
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
    let body = body.map(
        |b| match serde_json::from_str::<konduit_l2_dto::Error>(&b) {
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

/// A failure asking adaptor `name` (at `url`), saying so; a hint if it couldn't be reached.
pub fn asking(e: &anyhow::Error, name: &str, url: &str) -> anyhow::Error {
    let text = line(e);
    if text.contains("Transport error") {
        anyhow::anyhow!(
            "could not reach adaptor {name} ({url}): is it up, and its port tunnelled? ({text})"
        )
    } else {
        anyhow::anyhow!("adaptor {name} ({url}): {text}")
    }
}

/// A failure that isn't the adaptor's (asking a payee for an invoice): [`explain`] leaves it be.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct NotAdaptor(pub String);

/// The channel an L2 command acts on, as a person names it.
pub struct OnChannel<'a> {
    /// `@text` or hex.
    pub tag: &'a str,
    pub key: &'a str,
    pub adaptor: &'a str,
}

/// A failure of an L2 command on `on`, with what to do about it where the cause is known:
/// the adaptor not knowing our channel, the payee not knowing the adaptor's (a relayed
/// `No channel`), the adaptor holding no squash from us (`no receipt`), the adaptor
/// unreachable. Anything else as it was.
pub fn explain(e: anyhow::Error, on: &OnChannel) -> anyhow::Error {
    if e.is::<NotAdaptor>() {
        return e;
    }
    let text = line(&e);
    let OnChannel { tag, key, adaptor } = on;
    if text.contains("rail-unavailable") && text.contains("No channel") {
        anyhow::anyhow!(
            "adaptor {adaptor} has no route to the payee: the payee has no channel from {adaptor} (or hasn't seen it yet); this is the adaptor's channel onward, not yours ({tag}): ask the adaptor's operator to open one ({text})"
        )
    } else if text.contains("No channel") {
        anyhow::anyhow!(
            "adaptor {adaptor} has no open channel {tag} for key {key}: run `l1 open`, then wait for the adaptor to see it (`status` says when)"
        )
    } else if text.contains("no receipt") {
        anyhow::anyhow!(
            "adaptor {adaptor} has no squash from us on {tag} yet: run `l2 squash` to send the null squash, then try again ({text})"
        )
    } else if text.contains("Transport error") {
        anyhow::anyhow!(
            "could not reach adaptor {adaptor}: is it up, and its port tunnelled? ({text})"
        )
    } else {
        anyhow::anyhow!(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: OnChannel = OnChannel {
        tag: "@demo",
        key: "alice",
        adaptor: "gateway",
    };

    /// As the http client writes it.
    fn status_error(status: &str, body: Option<&str>) -> String {
        format!("{STATUS_ERROR}{status}{MSG}{:?}", body)
    }

    #[test]
    fn a_bare_answer_is_tidied() {
        let raw = status_error("400 Bad Request", Some("data: No channel"));
        assert_eq!(tidy(&raw), "400 Bad Request: No channel");
        assert_eq!(
            tidy(&format!("squash: {}", status_error("404 Not Found", None))),
            "squash: 404 Not Found"
        );
        assert_eq!(tidy("nothing to do"), "nothing to do");
    }

    /// The smoke run's cln failure: the gateway's 503, relaying the merchant's 400.
    fn relayed() -> String {
        let inner = status_error("400 Bad Request", Some("data: No channel"));
        let body = serde_json::json!({
            "slug": "rail-unavailable", "status": 503, "detail": inner,
        })
        .to_string();
        status_error("503 Service Unavailable", Some(&body))
    }

    #[test]
    fn a_relayed_answer_is_tidied_through() {
        assert_eq!(
            tidy(&relayed()),
            "503 Service Unavailable: rail-unavailable: 400 Bad Request: No channel"
        );
    }

    #[test]
    fn our_channel_unknown_says_open_and_wait() {
        let e = explain(
            anyhow::anyhow!(status_error("400 Bad Request", Some("data: No channel"))),
            &ON,
        );
        assert_eq!(
            e.to_string(),
            "adaptor gateway has no open channel @demo for key alice: run `l1 open`, then wait for the adaptor to see it (`status` says when)"
        );
    }

    #[test]
    fn a_relayed_no_channel_blames_the_adaptors_route() {
        let e = explain(anyhow::anyhow!(relayed()), &ON).to_string();
        assert!(
            e.starts_with("adaptor gateway has no route to the payee"),
            "{e}"
        );
        assert!(e.contains("not yours (@demo)"), "{e}");
        assert!(!e.contains("Msg:") && !e.contains('\n'), "{e}");
    }

    /// The T14 run's cln failure on a fresh channel.
    #[test]
    fn no_receipt_says_l2_squash() {
        let raw = status_error(
            "400 Bad Request",
            Some("data: channel : no receipt: submit a null squash first"),
        );
        let e = explain(anyhow::anyhow!(raw), &ON).to_string();
        assert!(
            e.starts_with("adaptor gateway has no squash from us on @demo yet: run `l2 squash`"),
            "{e}"
        );
        assert!(e.ends_with("(400 Bad Request: channel : no receipt: submit a null squash first)"));
    }

    #[test]
    fn unreachable_and_other_failures() {
        let e = explain(
            anyhow::anyhow!("connection refused").context("Transport error"),
            &ON,
        );
        assert!(e.to_string().starts_with("could not reach adaptor gateway"));
        let e = explain(anyhow::anyhow!("unroutable:\n no route"), &ON);
        assert_eq!(e.to_string(), "unroutable: no route");
        // The payee's failure is not the adaptor's.
        let e = explain(NotAdaptor("payee: Transport error".into()).into(), &ON);
        assert_eq!(e.to_string(), "payee: Transport error");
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
