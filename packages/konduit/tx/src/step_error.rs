use konduit_core::Duration;

#[derive(Debug, Clone, thiserror::Error)]
pub enum StepError {
    #[error("step had no effect")]
    NoStep,
    #[error("lower bound required")]
    NoLower,
    #[error("too early: lower bound {0}, need after {1}")]
    Early(Duration, Duration),
    #[error("{0} cannot {1}")]
    Pair(String, String),
    #[error("terminal expire: end instead")]
    Expire,
    #[error("{0}")]
    Other(String),
}

impl StepError {
    /// Constructs a Pair variant from any two types that can be converted to a String
    pub fn pair<T, U>(stage: T, step: U) -> Self
    where
        T: ToString,
        U: ToString,
    {
        Self::Pair(stage.to_string(), step.to_string())
    }
}
