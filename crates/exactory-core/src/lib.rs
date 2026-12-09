#![forbid(unsafe_code)]

pub mod assets;
pub mod config;
pub mod credentials;
pub mod error;
pub mod fs_atomic;
pub mod secret;

pub const CLI_VERSION_STR: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_API_BASE_URL: &str = "https://www.exactory.ai";
pub const TERMS_URL: &str = "https://www.exactory.ai/policies/terms";
pub const PRIVACY_URL: &str = "https://www.exactory.ai/policies/privacy";
