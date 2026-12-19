#![forbid(unsafe_code)]

mod cli;
mod dispatch;
mod suite;

use std::ffi::OsString;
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
use exactory_core::plugin::{
    MULTICALL_WRAPPER_NAMES, execute_plugin_hook, format_hook_argument_error,
    format_hook_output_error, format_stdin_read_error, generate_plugin_files,
};
use exactory_core::settings::{UpdateMode, load_app_config};
use exactory_core::update::{
    PLUGIN_ARCHIVE_TIMEOUT_SECS, PLUGIN_CHECKSUM_TIMEOUT_SECS, PluginStartupSyncOptions,
    PluginStartupSyncOutcome, UPDATE_MODE_ENV_NAME, UPDATE_REEXEC_ENV_NAME, UpdateEndpoints,
    canonicalize_or_owned, is_process_auto_update_eligible, is_version_strictly_newer,
    load_update_state, resolve_current_unix, resolve_effective_update_mode,
    run_plugin_startup_sync,
};
use exactory_core::{CLI_VERSION_STR, DEFAULT_API_BASE_URL};
use tracing::debug;
use tracing_subscriber::EnvFilter;

use crate::cli::{
    AgentConfigCommand, AgentRouteCommand, Cli, Command, ConfigCommand, KeysCommand, MathCommand,
    PluginCommand, SkillsCommand, ZenodoCommand,
};
use crate::dispatch::{RuntimeContext, dispatch_command, dispatch_math_audit};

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
    // Explicit plugin commands are also run through exactory-native.
    let is_plugin = raw_args
        .iter()
        .skip(1)
        .find(|arg| arg.as_str() != "--verbose")
        .is_some_and(|arg| arg == "plugin");
    if is_plugin {
        return raw_args;
    }
    let base = {
        let invoked = invoked_override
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
            } else if matches!(first.as_str(), "value-review" | "strategy-packet") {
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
                // The workspace option belongs to collect, not the cohort group.
                rest[..=sub_idx].rotate_right(1);
            }
        }
        let mut rewritten = Vec::with_capacity(rest.len() + 2);
        rewritten.push(program);
        rewritten.push(target_group.to_string());
        rewritten.extend(rest);
        return rewritten;
    }

    let prefix = MULTICALL_WRAPPER_NAMES
        .iter()
        .find(|&&name| name == base)
        .and_then(|name| name.strip_prefix("exactory-"));

    let mut rewritten = Vec::with_capacity(rest.len() + 2);
    rewritten.push(program);
    if let Some(sub) = prefix {
        rewritten.push(sub.to_string());
    }
    rewritten.extend(rest);
    rewritten
}

fn prepare_cli_args(raw: &[OsString], invoked_override: Option<&str>) -> Option<Vec<String>> {
    let args = raw
        .iter()
        .map(|arg| arg.to_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    Some(rewrite_multicall_args(args, invoked_override))
}

fn write_hook_diagnostic(text: &str) {
    // stderr may have gone away. Never panic or prevent delivery on stdout.
    let _ = writeln!(std::io::stderr().lock(), "{text}");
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
            // An undelivered hook decision must bypass ordinary CLI broken-pipe handling.
            if let Some(out_text) = response.stdout {
                let mut stdout = std::io::stdout().lock();
                if writeln!(stdout, "{out_text}")
                    .and_then(|()| stdout.flush())
                    .is_err()
                {
                    write_hook_diagnostic(&format_hook_output_error(
                        core_host,
                        core_event,
                        core_target,
                    ));
                    return Ok(2);
                }
            }
            if let Some(err_text) = response.stderr {
                write_hook_diagnostic(&err_text);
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
    let raw: Vec<_> = std::env::args_os().collect();
    let mut commands = raw.iter().skip(1).filter(|arg| *arg != "--verbose");
    let is_hook = commands.next().is_some_and(|arg| arg == "plugin")
        && commands.next().is_some_and(|arg| arg == "hook");
    let Some(argv) = prepare_cli_args(&raw, invoked_override.as_deref()) else {
        if is_hook {
            // Clap can recover the typed identity even when a PathBuf isn't Unicode.
            let identity = match Cli::try_parse_from(&raw)
                .ok()
                .and_then(|parsed| parsed.command)
            {
                Some(Command::Plugin {
                    action:
                        PluginCommand::Hook {
                            host,
                            event,
                            target,
                            ..
                        },
                }) => Some((host.into_core(), event.into_core(), target.into_core())),
                _ => None,
            };
            write_hook_diagnostic(&format_hook_argument_error(identity));
        } else {
            let _ = writeln!(
                std::io::stderr().lock(),
                "error: CLI arguments must be valid UTF-8"
            );
        }
        return ExitCode::from(2);
    };
    let parsed = match Cli::try_parse_from(argv) {
        Ok(parsed) => parsed,
        Err(err) if is_hook && err.use_stderr() => {
            write_hook_diagnostic(&format_hook_argument_error(None));
            return ExitCode::from(2);
        }
        Err(err) => err.exit(),
    };

    // Keep these commands independent of configuration, updates and the async runtime.
    match parsed.command {
        Some(Command::Plugin { action }) => {
            return format_exit(run_sync_plugin_command(action).map_err(Into::into));
        }
        Some(Command::Math {
            action: MathCommand::SkillDir,
            ..
        }) => return format_exit(run_math_skill_dir().map_err(Into::into)),
        Some(Command::Math {
            attack_root,
            workspace_root,
            action: MathCommand::Audit { args },
        }) => {
            return format_exit(
                dispatch_math_audit(&attack_root, workspace_root.as_deref(), args)
                    .map_err(Into::into),
            );
        }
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
        let is_machine_readable = is_machine_readable_command(&parsed.command);
        let quiet_diagnostics = is_quiet_background_diagnostics(
            &parsed.command,
            parsed.verbose,
            std::io::stderr().is_terminal(),
        );
        if let Some(msg) = warning {
            emit_background_notice(quiet_diagnostics, &msg);
        }
        ctx.effective_update_mode = effective_mode;

        let is_doctor_cmd = matches!(parsed.command, Some(Command::Doctor { .. }));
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
                        is_machine_readable,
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

#[cfg(unix)]
fn reexec_updated_binary(binary_path: &Path, quiet_diagnostics: bool) {
    let err = std::process::Command::new(binary_path)
        .args(std::env::args_os().skip(1))
        .env(UPDATE_REEXEC_ENV_NAME, "1")
        .exec();
    emit_background_notice(
        quiet_diagnostics,
        &format!(
            "warning: updated plugin binary at {} but failed to re-execute it: {err}",
            binary_path.display()
        ),
    );
}

#[cfg(not(unix))]
fn reexec_updated_binary(_binary_path: &Path, _quiet_diagnostics: bool) {}

async fn maybe_sync_plugin_binary(
    state_dir: &Path,
    current_exe: &Path,
    plugin_root: &Path,
    effective_mode: UpdateMode,
    quiet_diagnostics: bool,
    is_machine_readable: bool,
) {
    let path_env = std::env::var_os("PATH");
    let endpoints = UpdateEndpoints::production();
    let opts = PluginStartupSyncOptions {
        state_dir,
        current_version: CLI_VERSION_STR,
        current_exe,
        plugin_root,
        path_env: path_env.as_deref(),
        effective_mode,
        endpoints: &endpoints,
        now_unix: resolve_current_unix(),
        quiet_diagnostics,
        is_machine_readable,
        is_stdin_tty: std::io::stdin().is_terminal(),
        is_stderr_tty: std::io::stderr().is_terminal(),
        checksum_timeout: Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
        archive_timeout: Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
    };
    match run_plugin_startup_sync(&opts, |prompt| {
        matches!(prompt_update_confirmation(prompt, true), Ok(true))
    })
    .await
    {
        PluginStartupSyncOutcome::Installed { native_path, .. } => {
            reexec_updated_binary(&native_path, quiet_diagnostics);
        }
        PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer {
            native_path,
            should_reexec: true,
            ..
        } => {
            reexec_updated_binary(&native_path, quiet_diagnostics);
        }
        PluginStartupSyncOutcome::SkippedPrompt { notice }
        | PluginStartupSyncOutcome::LockContended { notice }
        | PluginStartupSyncOutcome::Failed { notice, .. } => {
            emit_background_notice(quiet_diagnostics, &notice);
        }
        PluginStartupSyncOutcome::SkippedDisabled
        | PluginStartupSyncOutcome::UpToDate
        | PluginStartupSyncOutcome::CooldownActive
        | PluginStartupSyncOutcome::TargetAlreadyCurrentOrNewer {
            should_reexec: false,
            ..
        } => {}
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

    fn parse_multicall(name: &str, args: &[&str]) -> Result<Cli> {
        let raw = std::iter::once(name)
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        Ok(Cli::try_parse_from(rewrite_multicall_args(raw, None))?)
    }

    #[test]
    fn parses_all_multicall_names() -> Result<()> {
        use crate::cli::{
            CheckCommand, CohortCommand, DeriveCommand, DraftCommand, LabCommand, ProblemCommand,
            ResearchCommand, ReviewCommand,
        };
        assert!(matches!(
            parse_multicall("exactory-check", &["gate"])?.command,
            Some(Command::Check {
                action: CheckCommand::Gate { .. }
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-cohort", &["status"])?.command,
            Some(Command::Cohort {
                action: CohortCommand::Status { .. }
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-derive", &["check", "--steps-file", "s"])?.command,
            Some(Command::Derive {
                action: DeriveCommand::Check { .. }
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-draft", &["attach-problem"])?.command,
            Some(Command::Draft {
                action: DraftCommand::AttachProblem { .. }
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-lab", &["keys"])?.command,
            Some(Command::Lab {
                action: LabCommand::Keys
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-math", &["skill-dir"])?.command,
            Some(Command::Math {
                action: MathCommand::SkillDir,
                ..
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-problem", &["readiness"])?.command,
            Some(Command::Problem {
                action: Some(ProblemCommand::Readiness),
                ..
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-research", &["status"])?.command,
            Some(Command::Research {
                action: ResearchCommand::Status { .. },
                ..
            })
        ));
        assert!(matches!(
            parse_multicall("exactory-review", &["budget"])?.command,
            Some(Command::Review {
                action: ReviewCommand::Budget { .. },
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn preserves_multicall_paths_and_unified_invocations() -> Result<()> {
        for (name, args, root) in [
            (
                "exactory-math",
                vec![
                    "--workspace-root",
                    "/workspace β",
                    "--attack-root=relative dir",
                    "search",
                    "next",
                    "--spec",
                    "file π.json",
                ],
                "relative dir",
            ),
            (
                "exactory",
                vec![
                    "math",
                    "search",
                    "next",
                    "--file=file π.json",
                    "--workspace=/workspace β",
                    "--attack-root",
                    "/absolute dir",
                ],
                "/absolute dir",
            ),
        ] {
            let Some(Command::Math {
                workspace_root,
                attack_root,
                action: MathCommand::Search { spec, command, .. },
            }) = parse_multicall(name, &args)?.command
            else {
                anyhow::bail!("expected math search")
            };
            assert_eq!(command, "next");
            assert_eq!(workspace_root.as_deref(), Some(Path::new("/workspace β")));
            assert_eq!(attack_root, Path::new(root));
            assert_eq!(spec.as_deref(), Some(Path::new("file π.json")));
        }
        Ok(())
    }

    #[test]
    fn relocates_research_collect_with_leading_workspace() -> Result<()> {
        for mut args in [
            vec!["--workspace", "workspace β", "--verbose"],
            vec!["--verbose", "--workspace=workspace β"],
        ] {
            args.extend([
                "collect",
                "--request-id",
                "req 1",
                "--definition",
                "file π.json",
            ]);
            let parsed = parse_multicall("exactory-research", &args)?;
            assert!(parsed.verbose);
            let Some(Command::Cohort {
                action: cli::CohortCommand::Collect(opts),
            }) = parsed.command
            else {
                anyhow::bail!("expected cohort collect")
            };
            assert_eq!(opts.workspace.as_deref(), Some(Path::new("workspace β")));
            assert_eq!(opts.definition.as_deref(), Some(Path::new("file π.json")));
            assert_eq!(opts.request_id, "req 1");
        }
        Ok(())
    }

    #[test]
    fn parses_research_relocations() -> Result<()> {
        for (group, commands) in [
            ("problem", RELOCATED_PROBLEM_SUBCOMMANDS),
            ("review", RELOCATED_REVIEW_SUBCOMMANDS),
        ] {
            for command in commands {
                let args: &[&str] = match *command {
                    "readiness" | "budget" | "export" => &[],
                    "openness-export" => &["--preview"],
                    "stage-claim-links" => &["--export-dir", "dir", "--links-file", "links"],
                    "route-assess" => &["--route-id", "id"],
                    "strategy-packet" => &["--role", "role", "--reviewer-id", "id"],
                    "series" | "state" => &["--assignment-id", "id"],
                    _ => &["--file", "input.json", "--check"],
                };
                let alias = format!("{group}-{command}");
                let mut flags = vec!["--workspace=workspace β", alias.as_str()];
                flags.extend_from_slice(args);
                let parsed = parse_multicall("exactory-research", &flags)?;
                match (group, parsed.command) {
                    (
                        "problem",
                        Some(Command::Problem {
                            workspace,
                            action: Some(_),
                            ..
                        }),
                    )
                    | ("review", Some(Command::Review { workspace, .. })) => {
                        assert_eq!(workspace.as_deref(), Some(Path::new("workspace β")))
                    }
                    _ => anyhow::bail!("incorrect relocation for {alias}"),
                }
            }
        }
        let packet = parse_multicall(
            "exactory-research",
            &["strategy-packet", "--role", "role", "--reviewer-id", "id"],
        )?;
        assert!(matches!(
            packet.command,
            Some(Command::Review {
                action: cli::ReviewCommand::StrategyPacket { .. },
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn rewrites_research_exports_preserving_options() -> Result<()> {
        for kind in ["problem", "problem-override"] {
            let parsed = parse_multicall(
                "exactory-research",
                &["export", "--kind", kind, "--destination", "out dir"],
            )?;
            let Some(Command::Problem {
                action:
                    Some(cli::ProblemCommand::Export {
                        kind: parsed_kind,
                        destination,
                    }),
                ..
            }) = parsed.command
            else {
                anyhow::bail!("expected problem export")
            };
            assert_eq!(parsed_kind, kind);
            assert_eq!(destination.as_deref(), Some(Path::new("out dir")));
        }
        let parsed = parse_multicall(
            "exactory-research",
            &[
                "export",
                "--spec",
                "test file",
                "--kind=problem-openness",
                "--accept-gaps",
            ],
        )?;
        let Some(Command::Problem {
            action:
                Some(cli::ProblemCommand::OpennessExport {
                    accept_gaps, spec, ..
                }),
            ..
        }) = parsed.command
        else {
            anyhow::bail!("expected openness export")
        };
        assert!(accept_gaps);
        assert_eq!(spec.as_deref(), Some(Path::new("test file")));
        let parsed = parse_multicall(
            "exactory-research",
            &["export", "--kind=outputs", "--workspace", "my dir"],
        )?;
        let Some(Command::Research {
            action: cli::ResearchCommand::Export,
            workspace,
        }) = parsed.command
        else {
            anyhow::bail!("expected research export")
        };
        assert_eq!(workspace.as_deref(), Some(Path::new("my dir")));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_args_without_lossy_path_rewriting() {
        use std::os::unix::ffi::OsStringExt;
        let raw = [
            "exactory",
            "plugin",
            "hook",
            "--host",
            "codex",
            "--event",
            "pre-tool-use",
            "guard-attack-files",
            "--plugin-root",
        ]
        .map(std::ffi::OsString::from)
        .into_iter()
        .chain([std::ffi::OsString::from_vec(vec![0xff])])
        .collect::<Vec<_>>();
        assert!(prepare_cli_args(&raw, Some("exactory-review")).is_none());
    }

    #[test]
    fn ignores_inherited_alias_for_plugin() -> Result<()> {
        for name in ["exactory", "/bin/exactory-native"] {
            let raw = [name, "plugin", "generate", "--check"]
                .map(str::to_owned)
                .to_vec();
            let parsed = Cli::try_parse_from(rewrite_multicall_args(raw, Some("exactory-lab")))?;
            assert!(matches!(
                parsed.command,
                Some(Command::Plugin {
                    action: PluginCommand::Generate { check: true, .. }
                })
            ));
        }
        Ok(())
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
