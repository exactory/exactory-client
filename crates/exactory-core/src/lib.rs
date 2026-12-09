#![forbid(unsafe_code)]

pub mod assets;
pub mod cohort;
pub mod config;
pub mod credentials;
pub mod derive;
pub mod error;
pub mod fs_atomic;
pub mod http_guard;
pub mod lab;
pub mod market;
pub mod secret;
pub mod validation;

pub const CLI_VERSION_STR: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_API_BASE_URL: &str = "https://www.exactory.ai";
pub const TERMS_URL: &str = "https://www.exactory.ai/policies/terms";
pub const PRIVACY_URL: &str = "https://www.exactory.ai/policies/privacy";
