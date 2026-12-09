#![forbid(unsafe_code)]

mod cli;
mod dispatch;

use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;
use exactory_core::DEFAULT_API_BASE_URL;
use exactory_core::config::ApiBaseUrl;
use exactory_core::error::{CoreError, EXIT_CODE_ERROR};
use tracing::debug;
use tracing_subscriber::EnvFilter;

use crate::cli::Cli;
use crate::dispatch::{RuntimeContext, dispatch_command};

#[tokio::main]
async fn main() -> ExitCode {
    let parsed = Cli::parse();
    init_tracing(parsed.verbose);

    match run_cli(parsed).await {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(err) => {
            if let Some(core_err) = err.downcast_ref::<CoreError>() {
                report_core_error(core_err);
                return ExitCode::from(core_err.resolve_exit_code().clamp(0, 255) as u8);
            }
            eprintln!("error: {err}");
            ExitCode::from(EXIT_CODE_ERROR as u8)
        }
    }
}

fn init_tracing(verbose: bool) {
    let filter = if verbose {
        EnvFilter::new("debug")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"))
    };
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .try_init();
}

async fn run_cli(parsed: Cli) -> Result<i32> {
    let raw_api_url =
        std::env::var("EXACTORY_API_URL").unwrap_or_else(|_| DEFAULT_API_BASE_URL.to_string());
    let base_url = ApiBaseUrl::parse(&raw_api_url)?;
    debug!(api_base_url = %base_url.as_str(), "validated EXACTORY_API_URL");
    let ctx = RuntimeContext::build(base_url)?;
    Ok(dispatch_command(&ctx, parsed.command).await?)
}

fn report_core_error(err: &CoreError) {
    match err {
        CoreError::Http {
            status,
            message,
            detail,
            error_code,
            successor_id,
        } => {
            eprintln!("HTTP {status}: {message}");
            if error_code.as_deref() == Some("verification_superseded")
                && let Some(succ) = successor_id
            {
                eprintln!("Verification superseded by successorId: {succ}");
            }
            if !detail.trim().is_empty() {
                eprintln!("{detail}");
            }
        }
        other => eprintln!("{other}"),
    }
}
