use konduit_core::{
    Cheque, Constants, Cont, Duration, Eol, Secret, Squash, Stage, Step, Unlocked, Unpend,
    VerifyingKey,
};
use minicbor::{Decode, Encode};

use crate::channel::Channel;

#[derive(Debug, Clone, PartialEq, Eq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Can {
    #[n(0)]
    Add,
    #[n(1)]
    Sub {
        #[n(0)]
        available: u64,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Respond {
        #[n(0)]
        before: Duration,
        #[n(1)]
        available: u64,
    },
    /// None: nothing pending, so no time bound. Else after the last pending's timeout.
    #[n(4)]
    End {
        #[n(0)]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        after: Option<Duration>,
    },
    #[n(5)]
    Elapse {
        #[n(0)]
        after: Duration,
    },
    /// Before the last pending's timeout.
    #[n(6)]
    Unlock {
        #[n(0)]
        before: Duration,
    },
    /// After the first pending's timeout.
    #[n(7)]
    Expire {
        #[n(0)]
        after: Duration,
    },
}

impl Can {
    /// What a channel in `stage` holding `amount` can do, and the deadlines it must keep: the
    /// stage's own, so `can` and `Channel::resolve` don't disagree. Advisory: a tx's interval
    /// must still clear them.
    pub fn of(stage: &Stage, amount: u64) -> Vec<Can> {
        match stage {
            Stage::Opened(..) => vec![Can::Add, Can::Sub { available: amount }, Can::Close],
            Stage::Closed(_, _, elapse_at) => vec![
                Can::Respond {
                    before: *elapse_at,
                    available: amount,
                },
                Can::Elapse { after: *elapse_at },
            ],
            Stage::Responded(_, pendings) => {
                let timeouts = pendings.iter().map(|p| p.timeout);
                match (timeouts.clone().min(), timeouts.max()) {
                    (Some(first), Some(last)) => vec![
                        Can::Unlock { before: last },
                        Can::Expire { after: first },
                        Can::End { after: Some(last) },
                    ],
                    _ => vec![Can::End { after: None }],
                }
            }
        }
    }

    /// Whether the adaptor signs this step (`Sub`, `Respond`, `Unlock`); else the consumer.
    pub fn is_adaptor(&self) -> bool {
        matches!(
            self,
            Can::Sub { .. } | Can::Respond { .. } | Can::Unlock { .. }
        )
    }
}

// Want: flat and unconstrained — validation happens in `Channel::resolve`,
// not here.

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Want {
    #[n(0)]
    Add {
        #[n(0)]
        amount: u64,
    },
    #[n(1)]
    Sub {
        #[n(0)]
        squash: Squash,
        #[n(1)]
        cheques: Vec<Unlocked>,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Respond {
        #[n(0)]
        squash: Squash,
        #[n(1)]
        cheques: Vec<Cheque>,
    },
    #[n(4)]
    End,
    #[n(5)]
    Elapse,
    #[n(6)]
    Unlock {
        #[n(0)]
        secrets: Vec<Secret>,
    },
    #[n(7)]
    Expire,
}

impl Want {
    pub fn label(&self) -> &'static str {
        match self {
            Want::Add { .. } => "Add",
            Want::Sub { .. } => "Sub",
            Want::Close => "Close",
            Want::Respond { .. } => "Respond",
            Want::End => "End",
            Want::Elapse => "Elapse",
            Want::Unlock { .. } => "Unlock",
            Want::Expire => "Expire",
        }
    }

    /// Batch path: derive an intent from a squash + cheques against the
    /// channel's current stage — funnels through `Channel::resolve` same
    /// as the interactive path. `squash` is unused for `Responded`
    /// (nothing left to sub/respond against); only the `Unlocked`
    /// cheques are relevant there.
    pub fn from_claim(stage: &Stage, squash: Squash, cheques: Vec<Cheque>) -> Want {
        match stage {
            Stage::Opened(..) => Want::Sub {
                squash,
                cheques: cheques
                    .into_iter()
                    .filter_map(|u| u.as_unlocked())
                    .collect(),
            },
            Stage::Closed(..) => Want::Respond { squash, cheques },
            Stage::Responded(..) => Want::Unlock {
                secrets: cheques
                    .into_iter()
                    .filter_map(|u| u.as_unlocked().map(|x| x.secret().to_owned()))
                    .collect(),
            },
        }
    }
}

// Will: Cont carries the continuing Channel; Eol carries none.

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Will {
    #[n(0)]
    Cont {
        #[n(0)]
        #[cbor(with = "crate::cbor_box")]
        output: Box<Channel>,
        #[n(1)]
        step: WillCont,
    },
    #[n(1)]
    Eol {
        #[n(0)]
        step: WillEol,
    },
}

impl Will {
    pub fn cont(output: Channel, step: WillCont) -> Self {
        Self::Cont {
            output: Box::new(output),
            step,
        }
    }

    pub fn eol(step: WillEol) -> Self {
        Self::Eol { step }
    }

    // `bounds()` is deliberately not here — `Channel::resolve` enforces
    // time against an `Interval` fixed upstream instead.

    pub fn to_step(&self) -> Step {
        match self {
            Will::Cont { step, .. } => Step::Cont(step.to_step()),
            Will::Eol { step } => Step::Eol(step.to_step()),
        }
    }

    pub fn is_adaptor(&self) -> bool {
        match self {
            Will::Cont { step, .. } => step.is_adaptor(),
            _ => false,
        }
    }

    /// What the adaptor takes out of the channel: `Sub`, `Respond` and `Unlock` gain; every
    /// other step 0.
    pub fn gain(&self) -> u64 {
        match self {
            Will::Cont {
                step:
                    WillCont::Sub { gain, .. }
                    | WillCont::Respond { gain, .. }
                    | WillCont::Unlock { gain, .. },
                ..
            } => *gain,
            _ => 0,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Will::Cont { step, .. } => match step {
                WillCont::Add { .. } => "Add",
                WillCont::Sub { .. } => "Sub",
                WillCont::Close => "Close",
                WillCont::Respond { .. } => "Respond",
                WillCont::Unlock { .. } => "Unlock",
                WillCont::Expire { .. } => "Expire",
            },
            Will::Eol { step } => match step {
                WillEol::End => "End",
                WillEol::Elapse { .. } => "Elapse",
            },
        }
    }

    pub fn signer(&self, constants: &Constants) -> VerifyingKey {
        if self.is_adaptor() {
            constants.sub_vkey
        } else {
            constants.add_vkey
        }
    }
}

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WillCont {
    #[n(0)]
    Add {
        #[n(0)]
        amount: u64,
    },
    #[n(1)]
    Sub {
        #[n(0)]
        squash: Squash,
        #[n(1)]
        unlockeds: Vec<Unlocked>,
        #[n(2)]
        gain: u64,
    },
    #[n(2)]
    Close,
    #[n(3)]
    Respond {
        #[n(0)]
        squash: Squash,
        #[n(1)]
        cheques: Vec<Cheque>,
        #[n(2)]
        gain: u64,
    },
    #[n(4)]
    Unlock {
        #[n(0)]
        unpends: Vec<Unpend>,
        #[n(1)]
        gain: u64,
    },
    #[n(5)]
    Expire {
        #[n(0)]
        unpends: Vec<Unpend>,
    },
}

impl WillCont {
    pub fn add(amount: u64) -> Self {
        Self::Add { amount }
    }
    pub fn sub(squash: Squash, unlockeds: Vec<Unlocked>, gain: u64) -> Self {
        Self::Sub {
            squash,
            unlockeds,
            gain,
        }
    }
    pub fn close() -> Self {
        Self::Close
    }
    pub fn respond(squash: Squash, cheques: Vec<Cheque>, gain: u64) -> Self {
        Self::Respond {
            squash,
            cheques,
            gain,
        }
    }
    pub fn unlock(unpends: Vec<Unpend>, gain: u64) -> Self {
        Self::Unlock { unpends, gain }
    }
    pub fn expire(unpends: Vec<Unpend>) -> Self {
        Self::Expire { unpends }
    }

    pub fn to_step(&self) -> Cont {
        match self {
            WillCont::Add { .. } => Cont::Add,
            WillCont::Sub {
                squash, unlockeds, ..
            } => Cont::Sub(squash.clone(), unlockeds.clone()),
            WillCont::Close => Cont::Close,
            WillCont::Respond {
                squash, cheques, ..
            } => Cont::Respond(squash.clone(), cheques.clone()),
            WillCont::Unlock { unpends, .. } => Cont::Unlock(unpends.clone()),
            WillCont::Expire { unpends } => Cont::Expire(unpends.clone()),
        }
    }

    fn is_adaptor(&self) -> bool {
        matches!(
            self,
            WillCont::Sub { .. } | WillCont::Respond { .. } | WillCont::Unlock { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Encode, Decode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum WillEol {
    #[n(0)]
    End,
    #[n(1)]
    Elapse {
        #[n(0)]
        lower: Duration,
    },
}

impl WillEol {
    pub fn end() -> Self {
        Self::End
    }
    pub fn elapse(lower: Duration) -> Self {
        Self::Elapse { lower }
    }

    pub fn to_step(&self) -> Eol {
        match self {
            WillEol::End => Eol::End,
            WillEol::Elapse { .. } => Eol::Elapse,
        }
    }
}

/// Per-channel: `Want` is invalid for this `Channel` (wrong stage, or
/// incompatible with the fixed interval). Squash/Cheque verification is
/// assumed to have already happened before a `Want` is constructed.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Error {
    #[error("no legal step: {from} cannot {to}")]
    Pair { from: String, to: &'static str },
    #[error("nothing to do")]
    NoStep,
    #[error("time bound infeasible: {reason}")]
    Bound { reason: &'static str },
}

impl Error {
    pub fn pair(from: impl Into<String>, to: &'static str) -> Self {
        Self::Pair {
            from: from.into(),
            to,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use konduit_core::{Lock, Pending};

    fn at(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn pending(timeout_ms: u64) -> Pending {
        Pending::new(1, at(timeout_ms), Lock([0; 32]))
    }

    #[test]
    fn can_per_stage_carries_its_times() {
        let opened = Stage::Opened(0, vec![]);
        let open = [Can::Add, Can::Sub { available: 5 }, Can::Close];
        assert_eq!(Can::of(&opened, 5), open);
        let closed = Stage::Closed(0, vec![], at(100));
        let respond = Can::Respond {
            before: at(100),
            available: 5,
        };
        assert_eq!(
            Can::of(&closed, 5),
            [respond, Can::Elapse { after: at(100) }]
        );
        let nothing_pending = Stage::Responded(0, vec![]);
        assert_eq!(Can::of(&nothing_pending, 5), [Can::End { after: None }]);
        let pendings = Stage::Responded(2, vec![pending(300), pending(200)]);
        let end = Can::End {
            after: Some(at(300)),
        };
        assert_eq!(
            Can::of(&pendings, 5),
            [
                Can::Unlock { before: at(300) },
                Can::Expire { after: at(200) },
                end
            ]
        );
    }
}
