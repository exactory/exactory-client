#![forbid(unsafe_code)]

mod cli;
mod dispatch;
mod suite;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use clap::Parser;
use exactory_core::DEFAULT_API_BASE_URL;
use exactory_core::config::{ApiBaseUrl, resolve_app_config_path, resolve_home_dir};
use exactory_core::error::{CoreError, CoreResult, EXIT_CODE_ERROR, EXIT_CODE_OK};
use exactory_core::plugin::{execute_plugin_hook, format_stdin_read_error, generate_plugin_files};
use exactory_core::settings::load_app_config;
use tracing::debug;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, Command, MathCommand, PluginCommand};
use crate::dispatch::{RuntimeContext, dispatch_command};

const MAX_HOOK_STDIN_BYTES: u64 = 16 * 1024 * 1024;

const RELOCATED_PROBLEM_SUBCOMMANDS: &[&str] = &[
    "area",
    "assessment",
    "attempt",
    "candidate",
    "candidate-transfer",
    "decision",
    "export",
    "init",
    "objections-carry",
    "openness",
    "openness-export",
    "post-external",
    "post-fact",
    "posted",
    "readiness",
    "report",
    "search-step",
    "slate",
    "statement",
    "value",
];

const RELOCATED_REVIEW_SUBCOMMANDS: &[&str] = &[
    "adjudication",
    "assignment",
    "attempt",
    "budget",
    "context",
    "output-correction",
    "probe",
    "refusal",
    "route",
    "route-assess",
    "run",
    "series",
    "state",
    "stop",
    "strategy-packet",
    "value-review",
];

fn find_flag_value(args: &[String], flag: &str) -> Option<(usize, usize, String)> {
    let prefix = format!("{flag}=");
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--" {
            break;
        }
        if let Some(val) = tok.strip_prefix(&prefix) {
            return Some((i, i + 1, val.to_string()));
        }
        if tok == flag && i + 1 < args.len() {
            return Some((i, i + 2, args[i + 1].clone()));
        }
        i += 1;
    }
    None
}

fn find_first_subcommand_index(args: &[String]) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        if tok == "--verbose" || tok == "-v" || tok.starts_with("--workspace=") {
            i += 1;
            continue;
        }
        if tok == "--workspace" {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            return None;
        }
        return Some(i);
    }
    None
}

fn rewrite_multicall_args(
    mut raw_args: Vec<String>,
    invoked_override: Option<&str>,
) -> Vec<String> {
    if raw_args.is_empty() {
        return raw_args;
    }
    let argv0_name = raw_args[0]
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(raw_args[0].as_str());
    let argv0_base = argv0_name.strip_suffix(".exe").unwrap_or(argv0_name);
    // Never let an inherited EXACTORY_INVOKED_AS alias hijack `exactory plugin ...`.
    let effective_override =
        if argv0_base == "exactory" && raw_args.get(1).map(String::as_str) == Some("plugin") {
            None
        } else {
            invoked_override
        };
    let base = {
        let invoked = effective_override
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| raw_args[0].as_str());
        let name = invoked.rsplit(['/', '\\']).next().unwrap_or(invoked);
        name.strip_suffix(".exe").unwrap_or(name).to_string()
    };
    let mut rest: Vec<String> = raw_args.drain(1..).collect();
    let program = raw_args.pop().unwrap_or_else(|| "exactory".to_string());

    if base == "exactory-research" {
        let mut target_group = "research";
        if let Some(sub_idx) = find_first_subcommand_index(&rest) {
            let first = rest[sub_idx].clone();
            if matches!(first.as_str(), "forming" | "form-outcome") {
                target_group = "problem";
            } else if first == "value-review" {
                target_group = "review";
            } else if first == "export"
                && let Some((rel_start, rel_end, kind)) =
                    find_flag_value(&rest[sub_idx + 1..], "--kind")
            {
                let start = sub_idx + 1 + rel_start;
                let end = sub_idx + 1 + rel_end;
                match kind.as_str() {
                    "problem" | "problem-override" => {
                        target_group = "problem";
                    }
                    "problem-openness" => {
                        target_group = "problem";
                        rest[sub_idx] = "openness-export".to_string();
                        rest.drain(start..end);
                    }
                    "outputs" => {
                        rest.drain(start..end);
                    }
                    _ => {}
                }
            } else if let Some(stripped) = first.strip_prefix("problem-")
                && RELOCATED_PROBLEM_SUBCOMMANDS.contains(&stripped)
            {
                target_group = "problem";
                rest[sub_idx] = stripped.to_string();
            } else if let Some(stripped) = first.strip_prefix("review-")
                && RELOCATED_REVIEW_SUBCOMMANDS.contains(&stripped)
            {
                target_group = "review";
                rest[sub_idx] = stripped.to_string();
            } else if first == "collect" {
                target_group = "cohort";
            }
        }
        let mut rewritten = Vec::with_capacity(rest.len() + 2);
        rewritten.push(program);
        rewritten.push(target_group.to_string());
        rewritten.extend(rest);
        return rewritten;
    }

    let prefix: Option<&str> = match base.as_str() {
        "exactory-check" => Some("check"),
        "exactory-cohort" => Some("cohort"),
        "exactory-derive" => Some("derive"),
        "exactory-draft" => Some("draft"),
        "exactory-lab" => Some("lab"),
        "exactory-math" => Some("math"),
        "exactory-problem" => Some("problem"),
        "exactory-review" => Some("review"),
        _ => None,
    };

    let mut rewritten = Vec::with_capacity(rest.len() + 2);
    rewritten.push(program);
    if let Some(sub) = prefix {
        rewritten.push(sub.to_string());
    }
    rewritten.extend(rest);
    rewritten
}

fn read_bounded_stdin(limit_bytes: u64) -> std::result::Result<String, String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take(limit_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| format!("failed to read hook stdin: {e}"))?;
    if buf.len() as u64 > limit_bytes {
        return Err(format!("hook stdin exceeds {limit_bytes}-byte limit"));
    }
    String::from_utf8(buf).map_err(|e| format!("hook stdin is not valid UTF-8: {e}"))
}

pub(crate) fn run_sync_plugin_command(action: PluginCommand) -> CoreResult<i32> {
    match action {
        PluginCommand::Hook {
            host,
            event,
            target,
            plugin_root,
        } => {
            let core_host = host.into_core();
            let core_event = event.into_core();
            let core_target = target.into_core();
            let response = match read_bounded_stdin(MAX_HOOK_STDIN_BYTES) {
                Ok(raw_stdin) => {
                    let resolved_root = plugin_root.or_else(|| {
                        std::env::var_os("EXACTORY_PLUGIN_ROOT")
                            .filter(|v| !v.is_empty())
                            .map(PathBuf::from)
                    });
                    execute_plugin_hook(
                        core_host,
                        core_event,
                        core_target,
                        resolved_root.as_deref(),
                        &raw_stdin,
                    )
                }
                Err(msg) => format_stdin_read_error(core_host, core_event, core_target, &msg),
            };
            if let Some(err_text) = response.stderr {
                eprintln!("{err_text}");
            }
            if let Some(out_text) = response.stdout {
                println!("{out_text}");
            }
            Ok(response.exit_code)
        }
        PluginCommand::Generate { root, check } => {
            let files = generate_plugin_files(&root, check)?;
            if check {
                println!("ok: {} generated plugin files are up to date", files.len());
            } else {
                println!("generated {} plugin files", files.len());
            }
            Ok(EXIT_CODE_OK)
        }
    }
}

pub(crate) fn run_math_skill_dir() -> CoreResult<i32> {
    let candidate = std::env::var_os("EXACTORY_PLUGIN_ROOT")
        .filter(|v| !v.is_empty())
        .map(|root| PathBuf::from(root).join("skills/math-solver"))
        .or_else(|| {
            std::env::current_exe()
                .and_then(std::fs::canonicalize)
                .ok()
                .and_then(|exe| {
                    exe.ancestors()
                        .skip(1)
                        .take(4)
                        .map(|dir| dir.join("skills/math-solver"))
                        .find(|p| p.is_dir())
                })
        });
    let Some(skill_dir) = candidate.filter(|p| p.is_dir()) else {
        return Err(CoreError::Validation(
            "math-solver skill directory not found; set EXACTORY_PLUGIN_ROOT to the plugin root"
                .into(),
        ));
    };
    println!("{}", skill_dir.display());
    Ok(EXIT_CODE_OK)
}

fn format_exit(result: Result<i32>) -> ExitCode {
    match result {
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

fn main() -> ExitCode {
    let invoked_override = std::env::var("EXACTORY_INVOKED_AS").ok();
    let argv = rewrite_multicall_args(std::env::args().collect(), invoked_override.as_deref());
    let parsed = Cli::parse_from(argv);

    // Execute plugin hooks, manifest generation, and skill-dir synchronously.
    match parsed.command {
        Some(Command::Plugin { action }) => {
            return format_exit(run_sync_plugin_command(action).map_err(Into::into));
        }
        Some(Command::Math {
            action: MathCommand::SkillDir,
            ..
        }) => return format_exit(run_math_skill_dir().map_err(Into::into)),
        _ => {}
    }

    init_tracing(parsed.verbose);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("error: failed to start async runtime: {err}");
            return ExitCode::from(EXIT_CODE_ERROR as u8);
        }
    };
    format_exit(runtime.block_on(run_cli(parsed)))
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
    let raw_api_url = match std::env::var("EXACTORY_API_URL") {
        Ok(val) => val,
        Err(_) => {
            let xdg = std::env::var("XDG_CONFIG_HOME").ok();
            let home = resolve_home_dir();
            resolve_app_config_path(xdg.as_deref(), home.as_deref())
                .ok()
                .and_then(|p| load_app_config(&p).ok())
                .and_then(|c| c.api_base_url)
                .unwrap_or_else(|| DEFAULT_API_BASE_URL.to_string())
        }
    };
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn verifies_clap_command_tree_has_no_conflicts() {
        Cli::command().debug_assert();
    }

    #[test]
    fn rewrites_legacy_multicall_names_with_leading_global_flags() {
        let args = rewrite_multicall_args(
            vec![
                "C:\\bin\\exactory.exe".into(),
                "--verbose".into(),
                "--workspace".into(),
                "/tmp/ws".into(),
                "review-series".into(),
                "--assignment".into(),
                "a1".into(),
            ],
            Some("exactory-research"),
        );
        assert_eq!(
            args,
            vec![
                "C:\\bin\\exactory.exe",
                "review",
                "--verbose",
                "--workspace",
                "/tmp/ws",
                "series",
                "--assignment",
                "a1",
            ]
        );
    }
}
