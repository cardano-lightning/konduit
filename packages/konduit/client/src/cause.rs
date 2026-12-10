//! An error and its causes, as one line for a person.

/// An error and its causes, as one line: the library's own labels dropped, and a cause the one
/// before already says left out.
#[derive(Debug)]
pub struct Cause(pub anyhow::Error);

/// What the http client calls its errors: nothing to a person.
const LABELS: &[&str] = &[
    "Transport error",
    "reqwest error",
    "Encode error",
    "Decode error",
    "HTTP error",
];

impl std::fmt::Display for Cause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut shown: Vec<String> = Vec::new();
        for cause in self.0.chain() {
            let text = cause.to_string();
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty()
                || LABELS.contains(&text.as_str())
                || shown.last().is_some_and(|last| last.contains(&text))
            {
                continue;
            }
            shown.push(text);
        }
        f.write_str(&shown.join(": "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn a_cause_drops_labels_and_repeats() {
        let e = anyhow!("Connection refused (os error 111)")
            .context("tcp connect error: Connection refused (os error 111)")
            .context("reqwest error")
            .context("Transport error")
            .context("asking for an invoice");
        assert_eq!(
            Cause(e).to_string(),
            "asking for an invoice: tcp connect error: Connection refused (os error 111)"
        );
        assert_eq!(Cause(anyhow!("a\n  b")).to_string(), "a b");
    }
}
