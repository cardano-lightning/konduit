//! The CLI's prompts, on stderr: a yes/no question, and what is being agreed to.

use anyhow::Result;

/// Asks a yes/no question on stderr, `offer` (what is being agreed to) on the line before.
/// Empty or `n` is no.
pub fn ask(offer: &str, question: &str) -> Result<bool> {
    use std::io::{BufRead, Write};
    eprintln!("{offer}");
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

/// A squash proposal, as the prompt to sign it shows it.
pub fn squash_offer(adaptor: &str, proposal: &konduit_core::SquashProposal) -> String {
    let now = proposal.current.body();
    let next = &proposal.proposal;
    format!(
        "{adaptor} proposes squash {} at index {} (now {} at index {}): +{} for {} unlocked cheque(s).",
        crate::output::ada(next.amount()),
        next.index(),
        crate::output::ada(now.amount()),
        now.index(),
        crate::output::ada(next.amount().saturating_sub(now.amount())),
        proposal.unlockeds.len()
    )
}
