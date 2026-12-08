//! The cln rail's answers that need no network: what it says about a
//! payee it cannot reach, constraints it cannot work within, and a lock
//! it knows nothing about.

use cln_dto::{commit::Request as CommitInstruction, quote::Request as QuoteInstruction};
use cln_rail::{Channels, Commits, Ctx, Signer, signer};
use konduit_core::{Duration, Lock, SigningKey};
use konduit_rail::{Constraints, Rail, Registry, Relative, commit, quote};

/// A rail with no outbound peers at all.
fn rail() -> Ctx {
    Ctx::new(
        Channels::new(),
        Commits::new(),
        Signer::new(signer::Config { key: [7; 32] }),
    )
}

fn payee() -> konduit_core::VerifyingKey {
    SigningKey::from([9; 32]).verifying_key()
}

/// Pay the whole ceiling the constraints allow.
fn quote_instruction() -> QuoteInstruction {
    QuoteInstruction { payee: payee() }
}

fn commit_instruction() -> CommitInstruction {
    CommitInstruction {
        payee: payee(),
        amount: 1_000,
    }
}

fn constraints(timeout: Relative) -> Constraints {
    Constraints {
        amount: 1_000,
        timeout,
        lock: Lock([1; 32]),
    }
}

#[tokio::test]
async fn a_payee_with_no_channel_is_unroutable() {
    let outcome = rail()
        .commit(commit::Request {
            constraints: constraints(Relative::from_secs(60)),
            instruction: commit_instruction(),
        })
        .await;
    assert_eq!(outcome.unwrap_err().slug(), "unroutable");
}

#[tokio::test]
async fn no_time_left_is_insufficient_margin() {
    // Konduit's margin has eaten the whole timeout, so there is nothing
    // to commit within. The rail keeps no margin of its own, but it
    // still cannot write a cheque that has already elapsed.
    let outcome = rail()
        .commit(commit::Request {
            constraints: constraints(Relative::from_secs(0)),
            instruction: commit_instruction(),
        })
        .await;
    assert_eq!(outcome.unwrap_err().slug(), "insufficient-margin");
}

#[tokio::test]
async fn paying_more_than_the_constraints_allow_is_refused() {
    // The ceiling is the inbound cheque net of konduit's fee; the
    // instruction is the consumer's. Over it, nothing is committed.
    let over = CommitInstruction {
        payee: payee(),
        amount: 1_001,
    };
    let outcome = rail()
        .commit(commit::Request {
            constraints: constraints(Relative::from_secs(60)),
            instruction: over,
        })
        .await;
    assert_eq!(outcome.unwrap_err().slug(), "insufficient-margin");
}

#[tokio::test]
async fn an_unroutable_quote_is_not_a_rail_fault() {
    let problem = rail()
        .quote(quote::Request {
            amount: 1_000,
            instruction: quote_instruction(),
        })
        .await
        .expect_err("no channel to quote over");
    assert_eq!(problem.slug(), "unroutable");
}

#[tokio::test]
async fn a_lock_never_committed_is_unknown() {
    assert_eq!(
        rail().reveal(&Lock([2; 32])).await,
        commit::Resolution::Unknown
    );
}

#[tokio::test]
async fn the_rail_registers_as_cln() {
    let mut registry = Registry::new();
    registry.insert(rail()).expect("cln is not reserved");
    assert_eq!(registry.names(), vec!["cln"]);

    // And is reachable with its instruction erased to bytes, as the platform
    // will hand it over.
    let instruction =
        konduit_rail::Encoded::Json(serde_json::to_vec(&commit_instruction()).unwrap());
    let outcome = registry
        .get("cln")
        .unwrap()
        .commit(commit::Request {
            constraints: constraints(Relative::from_secs(60)),
            instruction: &instruction,
        })
        .await;
    assert_eq!(outcome.unwrap_err().slug(), "unroutable");
}

#[test]
fn a_secret_is_cached_as_long_as_the_commitment_it_unlocked() {
    use cln_rail::commits::{Claim, Commit};
    use konduit_core::Secret;

    let commits = Commits::new();
    let lock = Lock([3; 32]);
    let timeout = Duration::from_secs(100);
    assert!(matches!(
        commits.claim(lock, Commit::new(1, 1_000, timeout)),
        Claim::Fresh
    ));

    // A repeat under the one lock replays the first outcome rather than
    // paying again or erroring.
    assert!(matches!(
        commits.claim(lock, Commit::new(2, 1_000, timeout)),
        Claim::Existing(Ok(commit::Response::Pending))
    ));

    let secret = Secret([4; 32]);
    commits.resolve(&lock, secret).unwrap();
    assert!(matches!(
        commits.claim(lock, Commit::new(2, 1_000, timeout)),
        Claim::Existing(Ok(commit::Response::Success(s))) if s == secret
    ));

    commits.prune(Duration::from_secs(99));
    assert!(commits.get(&lock).is_some(), "cached until the timeout");
    commits.prune(Duration::from_secs(100));
    assert!(commits.get(&lock).is_none(), "and no longer");
}

#[test]
fn giving_up_a_claim_frees_the_lock() {
    use cln_rail::commits::{Claim, Commit};

    let commits = Commits::new();
    let lock = Lock([5; 32]);
    let commit = Commit::new(1, 1_000, Duration::from_secs(100));
    assert!(matches!(commits.claim(lock, commit.clone()), Claim::Fresh));
    commits.release(&lock);
    assert!(
        matches!(commits.claim(lock, commit), Claim::Fresh),
        "nothing was sent, so a retry is free to proceed"
    );
}

mod follow {
    use super::*;
    use cln_rail::{Channel, Receipt, channel::KnownKey, ctx::Opened};
    use konduit_core::{SquashBody, Tag};
    use std::collections::BTreeMap;

    /// The payee as a peer the rail knows, at a url nothing answers.
    fn known() -> KnownKey {
        KnownKey {
            key: payee(),
            base_url: "http://127.0.0.1:1".into(),
            media_type: Default::default(),
        }
    }

    fn opened(tag: &str) -> BTreeMap<konduit_core::VerifyingKey, Opened> {
        BTreeMap::from([(
            payee(),
            Opened {
                tag: Tag::from(tag.as_bytes().to_vec()),
                amount: 10_000_000,
            },
        )])
    }

    /// A rail paying the payee over the channel tagged `tag`.
    fn paying_over(tag: &str) -> Ctx {
        let signer = Signer::new(signer::Config { key: [7; 32] });
        let tag = Tag::from(tag.as_bytes().to_vec());
        let receipt = Receipt::new(signer.squash(tag.clone(), SquashBody::zero()));
        let channels = Channels::new();
        channels.upsert(payee(), Channel::new(&known(), tag, receipt, "auth".into()));
        Ctx::new(channels, Commits::new(), signer).with_known(vec![known()])
    }

    #[tokio::test]
    async fn the_same_channel_is_kept_without_asking_the_peer() {
        let rail = paying_over("a");
        assert!(rail.follow(&opened("a")).await.is_empty());
        assert!(rail.channels().contains(&payee()));
    }

    #[tokio::test]
    async fn a_channel_the_chain_no_longer_shows_is_dropped() {
        let rail = paying_over("a");
        assert!(rail.follow(&BTreeMap::new()).await.is_empty());
        assert!(!rail.channels().contains(&payee()));
    }

    #[tokio::test]
    async fn an_adoption_that_fails_is_not_kept_and_is_retried() {
        let rail = paying_over("a");
        // A new channel, but the peer can't be reached for its receipt: not adopted.
        let results = rail.follow(&opened("b")).await;
        assert!(matches!(results.as_slice(), [(p, Err(_))] if *p == payee()));
        assert!(
            !rail.channels().contains(&payee()),
            "the old one is gone too"
        );
        // Next time, tried again.
        assert_eq!(rail.follow(&opened("b")).await.len(), 1);
    }

    #[tokio::test]
    async fn a_peer_not_known_is_ignored() {
        let rail = rail();
        assert!(rail.follow(&opened("a")).await.is_empty());
        assert!(!rail.channels().contains(&payee()));
    }
}
