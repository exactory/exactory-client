use thiserror::Error;

pub const EXIT_CODE_OK: i32 = 0;
pub const EXIT_CODE_ERROR: i32 = 1;
pub const EXIT_CODE_USAGE: i32 = 2;
pub const EXIT_CODE_REMOVED_PROBLEM_LINK: i32 = 3;
pub const EXIT_CODE_RESPONSE_ECHO_MISMATCH: i32 = 4;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("{0}")]
    Usage(String),

    #[error("{0}")]
    AuthMissing(String),

    #[error("{0}")]
    Validation(String),

    #[error("refused redirect: {0}")]
    RefusedRedirect(String),

    #[error("HTTP {status}: {message}")]
    Http {
        status: u16,
        message: String,
        detail: String,
        error_code: Option<String>,
        successor_id: Option<String>,
        retry_after_seconds: Option<u64>,
    },

    #[error("network error: {0}")]
    Network(String),

    #[error("gate denied: {0}")]
    GateDenied(String),

    #[error("removed problem link: {0}")]
    RemovedProblemLink(String),

    #[error("response echo mismatch: {0}")]
    ResponseEchoMismatch(String),

    #[error("I/O error ({path}): {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON error: {0}")]
    Json(String),
}

pub type CoreResult<T> = Result<T, CoreError>;

impl CoreError {
    #[must_use]
    pub fn resolve_exit_code(&self) -> i32 {
        match self {
            Self::Usage(_) | Self::AuthMissing(_) => EXIT_CODE_USAGE,
            Self::RemovedProblemLink(_) => EXIT_CODE_REMOVED_PROBLEM_LINK,
            Self::ResponseEchoMismatch(_) => EXIT_CODE_RESPONSE_ECHO_MISMATCH,
            Self::Validation(_)
            | Self::RefusedRedirect(_)
            | Self::Http { .. }
            | Self::Network(_)
            | Self::GateDenied(_)
            | Self::Io { .. }
            | Self::Json(_) => EXIT_CODE_ERROR,
        }
    }

    #[must_use]
    pub fn format_io(path: &std::path::Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.display().to_string(),
            source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_exit_codes_to_documented_values() {
        assert_eq!(CoreError::Usage("bad".into()).resolve_exit_code(), 2);
        assert_eq!(
            CoreError::AuthMissing("no key".into()).resolve_exit_code(),
            2
        );
        assert_eq!(
            CoreError::Validation("invalid".into()).resolve_exit_code(),
            1
        );
        assert_eq!(
            CoreError::RefusedRedirect("cross".into()).resolve_exit_code(),
            1
        );
        assert_eq!(CoreError::Network("timeout".into()).resolve_exit_code(), 1);
        assert_eq!(
            CoreError::GateDenied("blocked".into()).resolve_exit_code(),
            1
        );
        assert_eq!(
            CoreError::RemovedProblemLink("409".into()).resolve_exit_code(),
            3
        );
        assert_eq!(
            CoreError::ResponseEchoMismatch("diff".into()).resolve_exit_code(),
            4
        );
    }
}
