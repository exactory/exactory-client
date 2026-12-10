#![forbid(unsafe_code)]

pub mod codex_declarations;
pub mod probe;
pub mod provider;
pub mod repl;
pub mod review_runner;
pub mod session;
pub mod tools;
pub mod ui;
pub mod wizard;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("provider not configured: {0}")]
    NotConfigured(String),

    #[error("provider HTTP {status}: {message}")]
    ProviderHttp { status: u16, message: String },

    #[error(
        "{binary} failed with exit code {}: {message}",
        exit_code.map_or_else(|| "unknown".to_string(), |code| code.to_string())
    )]
    SubprocessFailed {
        binary: String,
        exit_code: Option<i32>,
        message: String,
    },

    #[error("provider network error: {0}")]
    Network(String),

    #[error("invalid provider response: {0}")]
    InvalidResponse(String),

    #[error("unknown skill '{0}'")]
    UnknownSkill(String),

    #[error("turn limit reached ({0} turns)")]
    TurnLimitReached(usize),

    #[error("I/O error: {0}")]
    Io(String),
}

pub type AgentResult<T> = Result<T, AgentError>;
