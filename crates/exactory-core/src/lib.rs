#![forbid(unsafe_code)]

pub mod acquisition;
pub mod assets;
pub mod check;
pub mod cohort;
pub mod config;
pub mod credentials;
pub mod derive;
pub mod draft;
pub mod error;
pub mod execution;
pub mod fs_atomic;
pub mod gates;
pub mod http_guard;
pub mod lab;
pub mod market;
pub mod math_preflight;
pub mod math_search;
pub mod openness;
pub mod package;
pub mod plugin;
pub mod problem;
pub mod problem_v7;
pub mod problem_v8;
pub mod research;
pub mod review;
pub mod secret;
pub mod settings;
pub mod sources;
pub mod store;
pub mod update;
pub mod validation;
pub mod vault;

pub const CLI_VERSION_STR: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_API_BASE_URL: &str = "https://www.exactory.ai";
pub const TERMS_URL: &str = "https://www.exactory.ai/policies/terms";
pub const PRIVACY_URL: &str = "https://www.exactory.ai/policies/privacy";
