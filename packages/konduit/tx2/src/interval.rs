use std::cmp;

use konduit_core::Duration;

/// A tx validity interval, as posix time. Pure data: the caller reads the clock and passes `now`
/// in (see [`Interval::around`]). This crate never reads the clock.
#[derive(Debug, Clone, Default)]
pub struct Interval {
    pub lower: Option<Duration>,
    pub upper: Option<Duration>,
}

impl Interval {
    pub fn lower(lower: Duration) -> Self {
        Self {
            lower: Some(lower),
            upper: None,
        }
    }

    pub fn upper(upper: Duration) -> Self {
        Self {
            lower: None,
            upper: Some(upper),
        }
    }

    /// From `before` ahead of `now` until `after` past it. A lower bound in the past absorbs
    /// clock skew between this machine and the node.
    pub fn around(now: Duration, before: Duration, after: Duration) -> Self {
        Self {
            lower: Some(now.saturating_sub(before)),
            upper: Some(now.saturating_add(after)),
        }
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let lower = match (self.lower, other.lower) {
            (Some(a), Some(b)) => Some(cmp::max(a, b)),
            (a, b) => a.or(b),
        };
        let upper = match (self.upper, other.upper) {
            (Some(a), Some(b)) => Some(cmp::min(a, b)),
            (a, b) => a.or(b),
        };

        Self { lower, upper }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn around_is_pure() {
        let now = Duration::from_secs(1_000);
        let i = Interval::around(now, Duration::from_secs(60), Duration::from_secs(300));
        assert_eq!(i.lower, Some(Duration::from_secs(940)));
        assert_eq!(i.upper, Some(Duration::from_secs(1_300)));
    }

    #[test]
    fn around_saturates_at_epoch() {
        let i = Interval::around(
            Duration::from_secs(10),
            Duration::from_secs(60),
            Duration::from_secs(0),
        );
        assert_eq!(i.lower, Some(Duration::from_secs(0)));
    }
}
