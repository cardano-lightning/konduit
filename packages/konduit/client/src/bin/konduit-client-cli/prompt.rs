//! The CLI's prompts, on stderr: what is being agreed to, as text, then a yes/no question.

use anyhow::Result;

/// Shows `offer` (as [`crate::output::text`] writes it) on stderr, then asks `question`.
/// Empty or `n` is no.
pub fn ask(offer: &impl serde::Serialize, question: &str) -> Result<bool> {
    use std::io::{BufRead, Write};
    let crate::output::Output::Value(offer) = crate::output::Output::of(offer)? else {
        unreachable!("a value")
    };
    eprint!("{}", crate::output::text(&offer));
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
