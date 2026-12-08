//! `l1 tx`: stage steps interactively on any channel our keys are party to, from the ideas of
//! the old `konduit-prompt`:
//!
//! - the menu offers only what the channel's stage allows (`Channel::can`, the same source the
//!   queue checks), and only steps whose signer is a key we hold. So the role follows the keys:
//!   a consumer key offers add, close, elapse, end, expire; an adaptor key sub, respond, unlock;
//! - keys come from a list of labelled candidates, or are pasted;
//! - channels and keys show by label, never as raw hex where a label is known;
//! - an open is just another staged item.

use std::{collections::BTreeMap, path::Path};

use anyhow::{Context, Result, anyhow};
use cardano_sdk::Input;
use inquire::{Confirm, CustomType, Select, Text};
use konduit_core::{Constants, Duration, Keytag, Receipt, Tag, VerifyingKey};
use konduit_tx2::{
    Channel, Queue, Ref,
    step::{Can, Want},
};

/// Labels for keys we know: ours, the adaptors', any given in a file.
#[derive(Debug, Default, Clone)]
pub struct Labels(BTreeMap<String, VerifyingKey>);

impl Labels {
    pub fn insert(&mut self, label: impl Into<String>, key: VerifyingKey) {
        self.0.insert(label.into(), key);
    }

    /// Adds the `label -> key (hex)` pairs of a JSON file.
    pub fn load(&mut self, path: &Path) -> Result<()> {
        let raw =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let entries: BTreeMap<String, VerifyingKey> =
            serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
        self.0.extend(entries);
        Ok(())
    }

    fn label_of(&self, key: &VerifyingKey) -> Option<&str> {
        self.0
            .iter()
            .find(|(_, k)| *k == key)
            .map(|(label, _)| label.as_str())
    }

    fn label_or_hex(&self, key: &VerifyingKey) -> String {
        self.label_of(key)
            .map(str::to_string)
            .unwrap_or_else(|| short(&hex::encode(<[u8; 32]>::from(*key))))
    }

    /// `A:<adaptor>, C:<consumer>`, by label where known.
    fn channel(&self, constants: &Constants) -> String {
        format!(
            "A:{}, C:{} #{}",
            self.label_or_hex(&constants.sub_vkey),
            self.label_or_hex(&constants.add_vkey),
            hex::encode(constants.tag.as_ref()),
        )
    }
}

/// Receipts by channel, from a JSON file of `keytag (hex) -> receipt`. A missing file is none.
pub fn load_receipts(path: &Path) -> Result<BTreeMap<Keytag, Receipt>> {
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))
}

const ADD_OPEN: &str = "(open a new channel)";
const DROP_OPEN: &str = "(drop an open)";
const DROP_WANT: &str = "(drop a staged step)";
const FINISH: &str = "(finish)";

/// Stages on `queue` until the user finishes. `ours` says which keys we hold.
pub fn stage(
    queue: &mut Queue,
    labels: &Labels,
    receipts: &BTreeMap<Keytag, Receipt>,
    ours: impl Fn(&VerifyingKey) -> bool,
) -> Result<()> {
    loop {
        let inputs: Vec<Input> = queue.channels().keys().cloned().collect();
        let mut menu: Vec<String> = inputs
            .iter()
            .map(|input| {
                let staged = queue
                    .wants()
                    .get(&Ref::ByInput(input.clone()))
                    .map(|w| format!("  [{} staged]", w.label()))
                    .unwrap_or_default();
                format!("{}{staged}", describe(labels, &queue.channels()[input]))
            })
            .collect();
        menu.push(ADD_OPEN.to_string());
        if !queue.opens().is_empty() {
            menu.push(DROP_OPEN.to_string());
        }
        if !queue.wants().is_empty() {
            menu.push(DROP_WANT.to_string());
        }
        menu.push(FINISH.to_string());

        let chosen = Select::new("Act on which channel?", menu.clone()).prompt()?;
        match chosen.as_str() {
            FINISH => return Ok(()),
            ADD_OPEN => {
                let channel = build_open(labels, &ours)?;
                if !queue.add_open(channel) {
                    eprintln!("replaced the open staged for that keytag");
                }
            }
            DROP_OPEN => {
                let opens: Vec<(Keytag, String)> = queue
                    .opens()
                    .iter()
                    .map(|(k, c)| (k.clone(), format!("open {}", describe(labels, c))))
                    .collect();
                let keytag = pick(&opens, "drop which open?")?;
                queue.drop_open(&keytag);
            }
            DROP_WANT => {
                let wants: Vec<(Ref, String)> = queue
                    .wants()
                    .iter()
                    .map(|(r, w)| {
                        let on = queue
                            .resolve(r)
                            .map(|i| describe(labels, &queue.channels()[&i]))
                            .unwrap_or_else(|| "(channel gone)".to_string());
                        (r.clone(), format!("{} on {on}", w.label()))
                    })
                    .collect();
                let r = pick(&wants, "drop which step?")?;
                queue.drop_want(&r);
            }
            _ => {
                let idx = menu.iter().position(|m| *m == chosen).expect("in menu");
                let input = inputs[idx].clone();
                let channel = queue.channels()[&input].clone();
                let Some(want) = build_want(&channel, receipts, &ours)? else {
                    eprintln!("nothing we can do on that channel with the keys we hold");
                    continue;
                };
                let label = want.label();
                match queue.propose_input(input, want) {
                    Ok(()) => eprintln!("staged {label}"),
                    Err(e) => eprintln!("refused: {e}"),
                }
            }
        }
    }
}

/// What a pick took, before signing.
pub fn preview(queue: &Queue, labels: &Labels) {
    eprintln!("\n-- ready to build, sign and submit --");
    for (input, will) in queue.picked_wills() {
        eprintln!(
            "  {} on {}",
            will.label(),
            describe(labels, &queue.channels()[input])
        );
    }
    for channel in queue.picked_opens().values() {
        eprintln!("  Open {}", describe(labels, channel));
    }
    eprintln!("  net out of channels: {} lovelace", queue.picked_gain());
    for key in queue.picked_signers() {
        eprintln!("  signs: {}", labels.label_or_hex(&VerifyingKey::from(key)));
    }
    let left = queue.wants().len() + queue.opens().len();
    if left > 0 {
        eprintln!("  left staged (not possible now, or no room): {left}");
    }
    eprintln!();
}

pub fn confirm_submit() -> Result<bool> {
    Ok(Confirm::new("sign and submit?")
        .with_default(false)
        .prompt()?)
}

fn describe(labels: &Labels, channel: &Channel) -> String {
    format!(
        "{} - {} - {} lovelace",
        labels.channel(channel.constants()),
        channel.stage().label(),
        channel.amount()
    )
}

fn pick<T: Clone>(items: &[(T, String)], prompt: &str) -> Result<T> {
    let menu: Vec<String> = items.iter().map(|(_, l)| l.clone()).collect();
    let chosen = Select::new(prompt, menu.clone()).prompt()?;
    let idx = menu.iter().position(|m| *m == chosen).expect("in menu");
    Ok(items[idx].0.clone())
}

/// The steps `channel` allows whose signer we hold, as a menu. `None` if there are none.
fn build_want(
    channel: &Channel,
    receipts: &BTreeMap<Keytag, Receipt>,
    ours: &impl Fn(&VerifyingKey) -> bool,
) -> Result<Option<Want>> {
    let constants = channel.constants();
    let receipt = receipts.get(&channel.keytag());
    // `None`: an add, whose amount is asked once chosen.
    let options: Vec<(&'static str, Option<Want>)> = channel
        .can()
        .iter()
        .filter(|can| {
            let signer = if can.is_adaptor() {
                &constants.sub_vkey
            } else {
                &constants.add_vkey
            };
            ours(signer)
        })
        .filter_map(|can| match can {
            Can::Add => Some(("Add", None)),
            Can::Close => Some(("Close", Some(Want::Close))),
            Can::Elapse { .. } => Some(("Elapse", Some(Want::Elapse))),
            Can::End => Some(("End", Some(Want::End))),
            Can::Expire => Some(("Expire", Some(Want::Expire))),
            // A claim needs the consumer's receipt.
            Can::Sub { .. } | Can::Respond { .. } | Can::Unlock => {
                let receipt = receipt?;
                let want = Want::from_claim(
                    channel.stage(),
                    receipt.squash().clone().into_unverified(),
                    receipt
                        .cheques()
                        .cloned()
                        .map(|c| c.into_unverified())
                        .collect(),
                );
                Some((want.label(), Some(want)))
            }
        })
        .collect();
    if options.is_empty() {
        return Ok(None);
    }
    let labels: Vec<&str> = options.iter().map(|(l, _)| *l).collect();
    let chosen = Select::new("Step:", labels).prompt()?;
    let (_, want) = options
        .into_iter()
        .find(|(l, _)| *l == chosen)
        .expect("in menu");
    Ok(Some(match want {
        Some(want) => want,
        None => Want::Add {
            amount: prompt_u64("amount (lovelace)")?,
        },
    }))
}

/// A new channel: keys picked from the labels or pasted, then tag, close period and amount.
/// Delegation is not asked for yet.
fn build_open(labels: &Labels, ours: &impl Fn(&VerifyingKey) -> bool) -> Result<Channel> {
    let mine: Vec<(String, VerifyingKey)> = labels
        .0
        .iter()
        .filter(|(_, k)| ours(k))
        .map(|(l, k)| (l.clone(), *k))
        .collect();
    let others: Vec<(String, VerifyingKey)> = labels
        .0
        .iter()
        .filter(|(_, k)| !ours(k))
        .map(|(l, k)| (l.clone(), *k))
        .collect();
    let add_vkey = prompt_key("consumer key", &mine)?;
    let sub_vkey = prompt_key("adaptor key", &others)?;
    let tag = Tag::from(hex::decode(
        Text::new("tag (hex, up to 32 bytes):").prompt()?.trim(),
    )?);
    let close_period = prompt_duration("close period (e.g. 24h)")?;
    let amount = prompt_u64("amount (lovelace)")?;
    Ok(Channel::new_open(
        None,
        Constants {
            tag,
            add_vkey,
            sub_vkey,
            close_period,
        },
        amount,
    ))
}

const PASTE: &str = "(paste a key)";

fn prompt_key(field: &str, candidates: &[(String, VerifyingKey)]) -> Result<VerifyingKey> {
    let mut menu: Vec<String> = candidates.iter().map(|(l, _)| l.clone()).collect();
    menu.push(PASTE.to_string());
    let chosen = Select::new(&format!("{field}:"), menu).prompt()?;
    if let Some((_, key)) = candidates.iter().find(|(l, _)| *l == chosen) {
        return Ok(*key);
    }
    let raw = Text::new(&format!("{field} (hex, 32 bytes):")).prompt()?;
    let bytes: [u8; 32] = hex::decode(raw.trim())?
        .try_into()
        .map_err(|_| anyhow!("{field}: expected 32 bytes"))?;
    Ok(VerifyingKey::from(bytes))
}

fn prompt_u64(field: &str) -> Result<u64> {
    Ok(CustomType::<u64>::new(&format!("{field}:")).prompt()?)
}

fn prompt_duration(field: &str) -> Result<Duration> {
    loop {
        let raw = Text::new(&format!("{field}:")).prompt()?;
        match raw.trim().parse::<Duration>() {
            Ok(d) => return Ok(d),
            Err(e) => eprintln!("{e}; try again"),
        }
    }
}

fn short(hex: &str) -> String {
    format!("{}…", &hex[..hex.len().min(12)])
}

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
