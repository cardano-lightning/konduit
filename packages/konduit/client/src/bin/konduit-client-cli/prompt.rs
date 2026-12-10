//! The CLI's answer to the lib's questions ([`Confirm`]): `-y` says yes; otherwise the offer
//! is shown as text on stderr, then a yes/no question is read from stdin.

use crate::output;
use konduit_client::confirm::{Confirm, Error, Offer};

pub struct Prompt {
    /// `-y`: yes to everything, unasked.
    pub yes: bool,
}

impl Confirm for Prompt {
    async fn confirm(&self, offer: &Offer<'_>) -> Result<bool, Error> {
        if self.yes {
            return Ok(true);
        }
        let question = match offer {
            Offer::Submit(_) => "Sign and submit?".to_string(),
            Offer::Pay { quote, .. } => format!("Pay {}?", output::ada(quote.amount)),
            Offer::Squash { .. } => "Sign squash?".to_string(),
        };
        ask(offer, &question).map_err(|e| Error::Unasked(e.to_string()))
    }
}

/// Shows `offer` (as [`output::text`] writes it) on stderr, then asks `question`. Empty or `n`
/// is no.
fn ask(offer: &Offer<'_>, question: &str) -> anyhow::Result<bool> {
    use std::io::{BufRead, Write};
    let output::Output::Value(offer) = output::Output::of(offer)? else {
        unreachable!("a value")
    };
    eprint!("{}", output::text(&offer));
    loop {
        eprint!("{question} [y/N] ");
        std::io::stderr().flush()?;
        let mut input = String::new();
        std::io::stdin().lock().read_line(&mut input)?;
        match input.trim().to_lowercase().as_str() {
            "" | "n" | "no" => return Ok(false),
            "y" | "yes" => return Ok(true),
            _ => {}
        }
    }
}
