#![forbid(unsafe_code)]

mod cli;
mod dispatch;
mod suite;

use std::io::{ErrorKind, IsTerminal, Read, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use exactory_agent::ui::prompt_update_confirmation;
use exactory_core::config::{ApiBaseUrl, resolve_app_config_path, resolve_home_dir};
use exactory_core::error::{CoreError, CoreResult, EXIT_CODE_ERROR, EXIT_CODE_OK};
use exactory_core::plugin::{execute_plugin_hook, format_stdin_read_error, generate_plugin_files};
use exactory_core::settings::{UpdateMode, load_app_config};
use exactory_core::update::{
    FOREGROUND_LOCK_POLL_MS, FOREGROUND_LOCK_WAIT_MS, PLUGIN_ARCHIVE_TIMEOUT_SECS,
    PLUGIN_CHECKSUM_TIMEOUT_SECS, UPDATE_MODE_ENV_NAME, UPDATE_REEXEC_ENV_NAME, UpdateEndpoints,
    UpdateRuntimeOptions, acquire_update_lock_with_wait, canonicalize_or_owned,
    install_release_version, is_process_auto_update_eligible, is_regular_executable_file,
    is_version_strictly_newer, load_update_state, read_plugin_manifest_version,
    resolve_current_unix, resolve_effective_update_mode, resolve_plugin_native_path,
    resolve_plugin_sync_failure_cooldown_secs, sanitize_error_for_state, save_update_state,
    should_sync_plugin_version, try_acquire_update_lock,
};
use exactory_core::{CLI_VERSION_STR, DEFAULT_API_BASE_URL};
use tracing::debug;
use tracing_subscriber::EnvFilter;

use crate::cli::{
    AgentConfigCommand, AgentRouteCommand, Cli, Command, ConfigCommand, KeysCommand, MathCommand,
    PluginCommand, SkillsCommand, ZenodoCommand,
};
use crate::dispatch::{RuntimeContext, dispatch_command};

const MAX_HOOK_STDIN_BYTES: u64 = 16 * 1024 * 1024;

pub(crate) fn write_stdout(text: &str) -> CoreResult<()> {
    std::io::stdout()
        .lock()
        .write_all(text.as_bytes())
        .map_err(|e| CoreError::format_io(Path::new("stdout"), e))
}

pub(crate) fn write_stdout_line(text: &str) -> CoreResult<()> {
    writeln!(std::io::stdout().lock(), "{text}")
        .map_err(|e| CoreError::format_io(Path::new("stdout"), e))
}

const RELOCATED_PROBLEM_SUBCOMMANDS: &[&str] = &[
    "area",
    "assessment",
    "attempt",
    "candidate",
    "candidate-transfer",
    "citation-metadata",
    "decision",
    "export",
    "form-outcome",
    "forming",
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
    "stage-claim-links",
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
                write_stdout_line(&out_text)?;
            }
            Ok(response.exit_code)
        }
        PluginCommand::Generate { root, check } => {
            let files = generate_plugin_files(&root, check)?;
            if check {
                write_stdout_line(&format!(
                    "ok: {} generated plugin files are up to date",
                    files.len()
                ))?;
            } else {
                write_stdout_line(&format!("generated {} plugin files", files.len()))?;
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
    write_stdout_line(&skill_dir.display().to_string())?;
    Ok(EXIT_CODE_OK)
}

fn format_exit(result: Result<i32>) -> ExitCode {
    match result {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(err) => {
            if let Some(core_err) = err.downcast_ref::<CoreError>() {
                if matches!(
                    core_err,
                    CoreError::Io { source, .. } if source.kind() == ErrorKind::BrokenPipe
                ) {
                    return ExitCode::from(EXIT_CODE_OK as u8);
                }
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

    let startup_exe = std::env::current_exe()
        .ok()
        .map(|path| canonicalize_or_owned(&path));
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
    format_exit(runtime.block_on(run_cli(parsed, startup_exe)))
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

async fn run_cli(parsed: Cli, startup_exe: Option<PathBuf>) -> Result<i32> {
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
    let mut ctx = RuntimeContext::build(base_url, startup_exe)?;

    let is_strict_update_cmd = matches!(
        parsed.command,
        Some(
            Command::Update { .. }
                | Command::Config {
                    action: ConfigCommand::SetDefault {
                        update_mode: Some(_),
                        ..
                    },
                }
        )
    );
    if !is_strict_update_cmd {
        let config_mode = load_app_config(&ctx.config_path)
            .map(|c| c.update_mode)
            .unwrap_or_default();
        let env_update_mode = std::env::var(UPDATE_MODE_ENV_NAME).ok();
        let (effective_mode, warning) =
            resolve_effective_update_mode(config_mode, env_update_mode.as_deref());
        if let Some(msg) = warning {
            eprintln!("{msg}");
        }
        ctx.effective_update_mode = effective_mode;

        let is_doctor_cmd = matches!(parsed.command, Some(Command::Doctor { .. }));
        let quiet_diagnostics = is_quiet_background_diagnostics(
            &parsed.command,
            parsed.verbose,
            std::io::stderr().is_terminal(),
        );
        let eligible = !is_doctor_cmd
            && is_process_auto_update_eligible(
                cfg!(debug_assertions),
                env_update_mode.as_deref(),
                effective_mode,
            );
        if eligible {
            if let (Some(plugin_root), Some(state_dir), Some(current_exe)) = (
                ctx.plugin_root.as_deref(),
                ctx.state_dir.as_deref(),
                ctx.current_exe.as_deref(),
            ) {
                if std::env::var_os(UPDATE_REEXEC_ENV_NAME).is_none() {
                    maybe_sync_plugin_binary(
                        state_dir,
                        current_exe,
                        plugin_root,
                        effective_mode,
                        quiet_diagnostics,
                    )
                    .await;
                }
            } else {
                let is_interactive_chat = matches!(parsed.command, Some(Command::Chat { .. }))
                    || (parsed.command.is_none() && std::io::stdin().is_terminal());
                if !is_interactive_chat {
                    maybe_trigger_standalone_background_update(
                        &ctx,
                        effective_mode,
                        quiet_diagnostics,
                    );
                }
            }
        }
    }

    Ok(dispatch_command(&ctx, parsed.command).await?)
}

fn is_machine_readable_command(command: &Option<Command>) -> bool {
    matches!(
        command,
        Some(
            Command::Research { .. }
                | Command::Review { .. }
                | Command::Problem { .. }
                | Command::Math { .. }
                | Command::Doctor { .. }
                | Command::Lab { .. }
                | Command::Cohort { .. }
                | Command::Derive { .. }
                | Command::Check { .. }
                | Command::Draft { .. }
                | Command::GateCheck { .. }
                | Command::Whoami
                | Command::Me
                | Command::Status { .. }
                | Command::Tasks(_)
                | Command::Task { .. }
                | Command::Paper { .. }
                | Command::Challenges(_)
                | Command::Challenge { .. }
                | Command::Problems(_)
                | Command::ProblemHistory { .. }
                | Command::Proofs { .. }
                | Command::Proof { .. }
                | Command::LeanChecks { .. }
                | Command::LeanCheck { .. }
                | Command::Discussion { .. }
                | Command::DiscussionPost { .. }
                | Command::Connect { json: true, .. }
                | Command::Keys {
                    action: KeysCommand::List { json: true }
                }
                | Command::Skills {
                    action: SkillsCommand::List { json: true }
                }
                | Command::Zenodo {
                    action: ZenodoCommand::Show { json: true }
                        | ZenodoCommand::Verify { json: true, .. }
                }
                | Command::Config {
                    action: ConfigCommand::Show
                        | ConfigCommand::Path
                        | ConfigCommand::Agent {
                            action: AgentConfigCommand::List { json: true }
                                | AgentConfigCommand::Show { .. }
                                | AgentConfigCommand::Route {
                                    action: AgentRouteCommand::List { json: true, .. }
                                }
                        }
                }
        )
    )
}

fn is_quiet_background_diagnostics(
    command: &Option<Command>,
    is_verbose: bool,
    is_stderr_tty: bool,
) -> bool {
    !is_verbose && (!is_stderr_tty || is_machine_readable_command(command))
}

fn emit_background_notice(quiet_diagnostics: bool, message: &str) {
    if quiet_diagnostics {
        debug!("{message}");
    } else {
        eprintln!("{message}");
    }
}

fn format_plugin_mismatch_notice(manifest_version: &str) -> String {
    format!(
        "exactory plugin expects v{manifest_version}, running v{CLI_VERSION_STR} (run \"exactory update --plugin-bin --version {manifest_version}\")"
    )
}

#[cfg(unix)]
fn reexec_updated_binary(binary_path: &Path) {
    let err = std::process::Command::new(binary_path)
        .args(std::env::args_os().skip(1))
        .env(UPDATE_REEXEC_ENV_NAME, "1")
        .exec();
    eprintln!(
        "warning: updated plugin binary at {} but failed to re-execute it: {err}",
        binary_path.display()
    );
}

#[cfg(not(unix))]
fn reexec_updated_binary(_binary_path: &Path) {}

async fn maybe_sync_plugin_binary(
    state_dir: &Path,
    current_exe: &Path,
    plugin_root: &Path,
    effective_mode: UpdateMode,
    quiet_diagnostics: bool,
) {
    let manifest_version = match read_plugin_manifest_version(plugin_root) {
        Ok(version) => version,
        Err(err) => {
            debug!(error = %err, "skipping plugin version sync after manifest read error");
            return;
        }
    };
    if !should_sync_plugin_version(&manifest_version, CLI_VERSION_STR) {
        debug!(
            manifest_version = %manifest_version,
            current_version = CLI_VERSION_STR,
            "skipping plugin version sync because current binary is equal or newer"
        );
        return;
    }
    let native_path = match resolve_plugin_native_path(plugin_root) {
        Ok(path) => path,
        Err(err) => {
            debug!(error = %err, "skipping plugin version sync after plugin root resolution error");
            return;
        }
    };
    let path_env = std::env::var_os("PATH");
    let endpoints = UpdateEndpoints::production();
    let now_unix = resolve_current_unix();
    let opts = UpdateRuntimeOptions {
        state_dir,
        current_version: CLI_VERSION_STR,
        current_exe,
        plugin_root: Some(plugin_root),
        path_env: path_env.as_deref(),
        effective_mode,
        endpoints: &endpoints,
        now_unix,
    };

    match effective_mode {
        UpdateMode::Off => {}
        UpdateMode::Ask => {
            let can_prompt = !quiet_diagnostics
                && std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal();
            if !can_prompt {
                emit_background_notice(
                    quiet_diagnostics,
                    &format_plugin_mismatch_notice(&manifest_version),
                );
                return;
            }
            let prompt = format!(
                "Plugin expects exactory v{manifest_version} (running v{CLI_VERSION_STR}). Install to plugin bin?"
            );
            if !matches!(prompt_update_confirmation(&prompt, true), Ok(true)) {
                emit_background_notice(
                    quiet_diagnostics,
                    &format_plugin_mismatch_notice(&manifest_version),
                );
                return;
            }
            let lock = acquire_update_lock_with_wait(
                state_dir,
                Duration::from_millis(FOREGROUND_LOCK_WAIT_MS),
                Duration::from_millis(FOREGROUND_LOCK_POLL_MS),
            )
            .await;
            let Ok(_guard) = lock else {
                emit_background_notice(
                    quiet_diagnostics,
                    &format_plugin_mismatch_notice(&manifest_version),
                );
                return;
            };
            match install_release_version(
                &opts,
                &native_path,
                &manifest_version,
                Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
                Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
            )
            .await
            {
                Ok(_) => reexec_updated_binary(&native_path),
                Err(err) => {
                    emit_background_notice(
                        quiet_diagnostics,
                        &format!(
                            "exactory plugin expects v{manifest_version}, running v{CLI_VERSION_STR} (sync failed: {})",
                            sanitize_error_for_state(&err)
                        ),
                    );
                }
            }
        }
        UpdateMode::Auto => {
            if load_update_state(state_dir).is_plugin_target_in_cooldown(
                plugin_root,
                &manifest_version,
                now_unix,
            ) {
                return;
            }
            let _guard = match try_acquire_update_lock(state_dir) {
                Ok(Some(guard)) => guard,
                Ok(None) => {
                    emit_background_notice(
                        quiet_diagnostics,
                        &format!(
                            "exactory plugin expects v{manifest_version}, running v{CLI_VERSION_STR} (another update is in progress)"
                        ),
                    );
                    return;
                }
                Err(err) => {
                    let sanitized = sanitize_error_for_state(&err);
                    debug!(error = %err, "failed acquiring update lock for plugin sync");
                    emit_background_notice(
                        quiet_diagnostics,
                        &format!(
                            "exactory plugin expects v{manifest_version}, running v{CLI_VERSION_STR} (auto-sync skipped: {sanitized})"
                        ),
                    );
                    return;
                }
            };
            let state = load_update_state(state_dir);
            if state.is_plugin_target_in_cooldown(plugin_root, &manifest_version, now_unix) {
                return;
            }
            if native_path != current_exe
                && is_regular_executable_file(&native_path)
                && state
                    .find_target_record(&native_path)
                    .and_then(|r| r.last_installed_version.as_deref())
                    .is_some_and(|installed| {
                        installed == manifest_version
                            && is_version_strictly_newer(installed, CLI_VERSION_STR)
                    })
            {
                reexec_updated_binary(&native_path);
                return;
            }
            match install_release_version(
                &opts,
                &native_path,
                &manifest_version,
                Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
                Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
            )
            .await
            {
                Ok(_) => reexec_updated_binary(&native_path),
                Err(err) => {
                    let sanitized = sanitize_error_for_state(&err);
                    let cooldown_secs = resolve_plugin_sync_failure_cooldown_secs(
                        &err,
                        CLI_VERSION_STR,
                        &manifest_version,
                    );
                    let mut failed_state = load_update_state(state_dir);
                    failed_state.last_error = Some(sanitized.clone());
                    failed_state.record_plugin_target_failure(
                        plugin_root,
                        &manifest_version,
                        now_unix.saturating_add(cooldown_secs),
                        now_unix,
                    );
                    let _ = save_update_state(state_dir, &failed_state, now_unix);
                    emit_background_notice(
                        quiet_diagnostics,
                        &format!(
                            "exactory plugin expects v{manifest_version}, running v{CLI_VERSION_STR} (auto-sync skipped: {sanitized})"
                        ),
                    );
                }
            }
        }
    }
}

fn maybe_trigger_standalone_background_update(
    ctx: &RuntimeContext,
    effective_mode: UpdateMode,
    quiet_diagnostics: bool,
) {
    let (Some(state_dir), Some(current_exe)) =
        (ctx.state_dir.as_deref(), ctx.current_exe.as_deref())
    else {
        return;
    };
    let state = load_update_state(state_dir);
    let endpoints = UpdateEndpoints::production();
    let now_unix = resolve_current_unix();
    if effective_mode == UpdateMode::Ask
        && let Some(latest) = state.find_cached_track_update(&endpoints, CLI_VERSION_STR)
    {
        emit_background_notice(
            quiet_diagnostics,
            &format!(
                "exactory update available: v{CLI_VERSION_STR} -> v{latest} (run \"exactory update\")"
            ),
        );
    }
    let Ok(track_url) = endpoints.resolve_track_metadata_url(CLI_VERSION_STR) else {
        return;
    };
    if state.is_track_cooldown_active(&track_url, now_unix) {
        return;
    }
    if effective_mode == UpdateMode::Auto
        && state
            .find_target_record(current_exe)
            .and_then(|r| r.last_installed_version.as_deref())
            .is_some_and(|staged| is_version_strictly_newer(staged, CLI_VERSION_STR))
    {
        return;
    }
    if let Err(err) = std::process::Command::new(current_exe)
        .args(["update", "--background"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("EXACTORY_INVOKED_AS")
        .spawn()
    {
        debug!(error = %err, "failed spawning detached background update worker");
    }
}

fn report_core_error(err: &CoreError) {
    match err {
        CoreError::Http {
            status,
            message,
            detail,
            error_code,
            successor_id,
            ..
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

    #[test]
    fn rewrites_problem_relocated_and_keeps_research_vs_review_budget_distinct() {
        let meta = rewrite_multicall_args(
            vec![
                "exactory".into(),
                "problem-citation-metadata".into(),
                "--help".into(),
            ],
            Some("exactory-research"),
        );
        assert_eq!(
            meta,
            vec!["exactory", "problem", "citation-metadata", "--help"]
        );

        let form = rewrite_multicall_args(
            vec!["exactory".into(), "problem-forming".into(), "--help".into()],
            Some("exactory-research"),
        );
        assert_eq!(form, vec!["exactory", "problem", "forming", "--help"]);

        let res_budget = rewrite_multicall_args(
            vec!["exactory".into(), "budget".into(), "--help".into()],
            Some("exactory-research"),
        );
        assert_eq!(res_budget, vec!["exactory", "research", "budget", "--help"]);

        let rev_budget = rewrite_multicall_args(
            vec!["exactory".into(), "review-budget".into(), "--help".into()],
            Some("exactory-research"),
        );
        assert_eq!(rev_budget, vec!["exactory", "review", "budget", "--help"]);
    }

    #[test]
    fn suppresses_background_diagnostics_on_non_tty_or_json_commands_unless_verbose() {
        let status_cmd = Cli::parse_from(["exactory", "research", "status"]).command;
        assert!(is_quiet_background_diagnostics(&status_cmd, false, true));
        assert!(is_quiet_background_diagnostics(&status_cmd, false, false));
        assert!(!is_quiet_background_diagnostics(&status_cmd, true, false));

        let setup_cmd = Cli::parse_from(["exactory", "setup"]).command;
        assert!(!is_quiet_background_diagnostics(&setup_cmd, false, true));
        assert!(is_quiet_background_diagnostics(&setup_cmd, false, false));
    }
}
