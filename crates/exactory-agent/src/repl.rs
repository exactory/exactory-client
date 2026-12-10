use std::collections::HashSet;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use console::Style;
use exactory_core::CLI_VERSION_STR;
use exactory_core::assets::{extract_skill_description, list_embedded_skills};
use exactory_core::credentials::{WhoamiStatus, inspect_whoami, remove_credentials};
use exactory_core::draft::ZenodoEnvironment;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_pre_tool_gate};
use exactory_core::settings::{
    AppConfig, ApprovalMode, ModelRoute, ProviderId, ThinkingLevel, UpdateMode, load_app_config,
    resolve_agent_settings, save_app_config, validate_agent_name,
};
use exactory_core::update::{
    BackgroundOutcome, FOREGROUND_LOCK_POLL_MS, FOREGROUND_LOCK_WAIT_MS, ForegroundUpdateRequest,
    PLUGIN_ARCHIVE_TIMEOUT_SECS, PLUGIN_CHECKSUM_TIMEOUT_SECS, UPDATE_MODE_ENV_NAME,
    UpdateEndpoints, UpdateRuntimeOptions, UpdateStatus, acknowledge_running_version,
    execute_foreground_update, format_shadow_notice, is_process_auto_update_eligible,
    is_valid_env_update_mode, resolve_current_unix, run_background_update,
};
use exactory_core::vault::{SecretSource, list_secret_statuses, resolve_secret_with_source};
use rustyline::completion::{Completer, Pair};
use rustyline::error::ReadlineError;
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Context, Editor, Helper};
use tokio::sync::oneshot;
use tokio::sync::oneshot::error::TryRecvError;

use crate::probe::{
    DEFAULT_MODEL_LIST_TIMEOUT, DEFAULT_PROBE_TIMEOUT_SECS, ModelCatalogSource, ProbeStatus,
    ProbeTarget, fetch_provider_models, inspect_quick_status, run_live_probe,
};
use crate::provider::{
    ProviderKind, build_cli_exec_args, build_provider_from_settings, format_command_preview,
};
use crate::session::AgentSession;
use crate::tools::{ApprovalReply, WorkspaceToolbox};
use crate::ui::{
    BannerState, format_approval_badge, format_update_mode_badge, prompt_cli_exec_approval,
    prompt_terminal_approval, prompt_update_confirmation, render_agent_routes_table,
    render_agents_table, render_help_text, render_probe_table, render_secrets_table,
    render_startup_banner, render_zenodo_summary, shorten_home_path,
};
use crate::wizard::{
    CliStoragePaths, ModelPickOutcome, format_agent_list_names, pick_approval_interactive,
    pick_backend_interactive, pick_model_or_route_interactive, pick_thinking_interactive,
    prompt_masked_secret, remove_named_secret, run_agent_config_interactive,
    run_exactory_auth_menu, run_exactory_code_exchange, run_exactory_code_request,
    run_exactory_password_login, run_exactory_password_signup, run_secret_set_interactive,
    run_setup_wizard, run_zenodo_setup_interactive,
};
use crate::{AgentError, AgentResult};

const DEFAULT_MAX_TURNS_COUNT: usize = 24;

const SLASH_COMMANDS: &[&str] = &[
    "/agent",
    "/auto",
    "/clear",
    "/config",
    "/connect",
    "/exactory",
    "/exit",
    "/gates",
    "/help",
    "/keys",
    "/mode",
    "/model",
    "/provider",
    "/quit",
    "/routes",
    "/setup",
    "/skill",
    "/skills",
    "/status",
    "/thinking",
    "/update",
    "/zenodo",
];

#[derive(Debug, Clone)]
pub struct ReplLaunchOptions {
    pub paths: CliStoragePaths,
    pub history_path: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub current_exe: Option<PathBuf>,
    pub plugin_root: Option<PathBuf>,
    pub effective_update_mode: UpdateMode,
    pub agent_override: Option<String>,
    pub provider_override: Option<ProviderKind>,
    pub model_override: Option<String>,
    pub thinking_override: Option<ThinkingLevel>,
    pub approval_override: Option<ApprovalMode>,
    pub initial_skill: Option<String>,
}

struct ReplHelper {
    skill_names: Vec<String>,
    agent_names: Vec<String>,
    model_names: Vec<String>,
}

impl ReplHelper {
    fn build(
        config: &AppConfig,
        active_provider: Option<ProviderId>,
        discovered_models: Option<&(ProviderId, Vec<String>)>,
    ) -> Self {
        let skill_names = list_embedded_skills()
            .iter()
            .map(|s| s.name.to_string())
            .collect();
        let agent_names = format_agent_list_names(config);
        let model_names = match (active_provider, discovered_models) {
            (Some(provider), Some((cached_provider, models))) if *cached_provider == provider => {
                models.clone()
            }
            (Some(provider), _) => provider
                .suggested_models()
                .iter()
                .map(|m| (*m).to_string())
                .collect(),
            (None, _) => Vec::new(),
        };
        Self {
            skill_names,
            agent_names,
            model_names,
        }
    }

    fn compute_candidates(&self, line: &str) -> (usize, Vec<String>) {
        if !line.starts_with('/') {
            return (0, Vec::new());
        }
        let Some((cmd, rest)) = line.split_once(char::is_whitespace) else {
            let matches = SLASH_COMMANDS
                .iter()
                .filter(|c| c.starts_with(line))
                .map(|c| (*c).to_string())
                .collect();
            return (0, matches);
        };
        let trimmed_start = line.len() - rest.trim_start().len();
        let prefix = rest.trim_start();
        if cmd == "/update"
            && let Some(mode_rest) = prefix.strip_prefix("mode")
            && mode_rest.starts_with(char::is_whitespace)
        {
            let mode_prefix = mode_rest.trim_start();
            let mode_start = line.len() - mode_prefix.len();
            if mode_prefix.contains(char::is_whitespace) {
                return (mode_start, Vec::new());
            }
            let matches = UpdateMode::ALL
                .iter()
                .map(|m| m.as_str())
                .filter(|item| item.starts_with(mode_prefix))
                .map(str::to_string)
                .collect();
            return (mode_start, matches);
        }
        if prefix.contains(char::is_whitespace) {
            return (trimmed_start, Vec::new());
        }
        let pool: Vec<&str> = match cmd {
            "/provider" => ProviderId::ALL.iter().map(|p| p.as_str()).collect(),
            "/thinking" => ThinkingLevel::ALL.iter().map(|t| t.as_str()).collect(),
            "/mode" => ApprovalMode::ALL.iter().map(|m| m.as_str()).collect(),
            "/skill" => self.skill_names.iter().map(String::as_str).collect(),
            "/model" => self.model_names.iter().map(String::as_str).collect(),
            "/agent" => {
                let mut v = vec!["list", "set"];
                v.extend(self.agent_names.iter().map(String::as_str));
                v
            }
            "/routes" => {
                let mut v = vec!["list"];
                v.extend(self.agent_names.iter().map(String::as_str));
                v
            }
            "/connect" => vec![
                "all",
                "--quick",
                "exactory",
                "openai",
                "anthropic",
                "gemini",
                "openrouter",
                "custom",
                "codex-cli",
                "claude-cli",
                "zenodo-sandbox",
                "zenodo-production",
            ],
            "/keys" => vec!["list", "set", "remove"],
            "/exactory" => vec!["status", "login", "signup", "code", "logout"],
            "/zenodo" => vec!["status", "setup", "verify"],
            "/update" => vec!["check", "mode"],
            "/config" => vec!["show", "path"],
            _ => Vec::new(),
        };
        let matches = pool
            .into_iter()
            .filter(|item| item.starts_with(prefix))
            .map(str::to_string)
            .collect();
        (trimmed_start, matches)
    }
}

impl Helper for ReplHelper {}
impl Validator for ReplHelper {}
impl Highlighter for ReplHelper {}

impl Completer for ReplHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let slice = &line[..pos];
        let (start, matches) = self.compute_candidates(slice);
        let pairs = matches
            .into_iter()
            .map(|m| Pair {
                display: m.clone(),
                replacement: m,
            })
            .collect();
        Ok((start, pairs))
    }
}

impl Hinter for ReplHelper {
    type Hint = String;

    fn hint(&self, line: &str, pos: usize, _ctx: &Context<'_>) -> Option<String> {
        if pos < line.len() || !line.starts_with('/') {
            return None;
        }
        let (start, matches) = self.compute_candidates(line);
        let typed = &line[start..];
        let first = matches.first()?;
        first
            .strip_prefix(typed)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }
}

struct InteractiveState {
    paths: CliStoragePaths,
    state_dir: Option<PathBuf>,
    current_exe: Option<PathBuf>,
    plugin_root: Option<PathBuf>,
    effective_update_mode: UpdateMode,
    update_notice: Option<String>,
    declined_update_versions: HashSet<String>,
    bg_update_rx: Option<oneshot::Receiver<BackgroundOutcome>>,
    config: AppConfig,
    active_agent: String,
    provider_override: Option<ProviderId>,
    model_override: Option<String>,
    thinking_override: Option<ThinkingLevel>,
    approval_mode: ApprovalMode,
    active_provider: Option<ProviderId>,
    active_model: Option<String>,
    active_binary: Option<String>,
    active_source: SecretSource,
    active_thinking: ThinkingLevel,
    active_routes: Vec<ModelRoute>,
    discovered_models: Option<(ProviderId, Vec<String>)>,
    session: Option<AgentSession>,
}

impl InteractiveState {
    fn initialize(opts: &ReplLaunchOptions) -> AgentResult<Self> {
        let config = load_app_config(&opts.paths.config_path).unwrap_or_default();
        let resolved = resolve_agent_settings(
            &config,
            opts.agent_override.as_deref(),
            opts.provider_override,
            opts.model_override.as_deref(),
            opts.thinking_override,
            opts.approval_override,
        );
        let update_notice = match (opts.state_dir.as_deref(), opts.current_exe.as_deref()) {
            (Some(state_dir), Some(current_exe)) => {
                let banner_state = acknowledge_running_version(
                    state_dir,
                    current_exe,
                    CLI_VERSION_STR,
                    resolve_current_unix(),
                );
                if banner_state.just_updated {
                    Some(format!("updated to v{CLI_VERSION_STR}"))
                } else {
                    banner_state
                        .pending_restart_version
                        .map(|ver| format!("update ready: v{ver} (active on next run)"))
                }
            }
            _ => None,
        };
        let mut state = Self {
            paths: opts.paths.clone(),
            state_dir: opts.state_dir.clone(),
            current_exe: opts.current_exe.clone(),
            plugin_root: opts.plugin_root.clone(),
            effective_update_mode: opts.effective_update_mode,
            update_notice,
            declined_update_versions: HashSet::new(),
            bg_update_rx: None,
            config,
            active_agent: resolved.agent_name,
            provider_override: opts.provider_override,
            model_override: opts.model_override.clone(),
            thinking_override: opts.thinking_override,
            approval_mode: resolved.approval_mode,
            active_provider: None,
            active_model: None,
            active_binary: None,
            active_source: SecretSource::None,
            active_thinking: resolved.thinking_level,
            active_routes: resolved.routes,
            discovered_models: None,
            session: None,
        };
        state.rebuild_session();
        if let (Some(skill), Some(sess)) = (opts.initial_skill.as_deref(), state.session.as_mut()) {
            sess.activate_skill(skill)?;
        }
        Ok(state)
    }

    fn reload_config(&mut self, reset_overrides: bool) {
        self.config = load_app_config(&self.paths.config_path).unwrap_or_default();
        self.discovered_models = None;
        if reset_overrides {
            self.provider_override = None;
            self.model_override = None;
            self.thinking_override = None;
            let resolved = resolve_agent_settings(
                &self.config,
                Some(&self.active_agent),
                None,
                None,
                None,
                None,
            );
            self.approval_mode = resolved.approval_mode;
        }
        self.rebuild_session();
    }

    fn rebuild_session(&mut self) {
        let prev_history = self
            .session
            .as_ref()
            .map(|s| s.history.clone())
            .unwrap_or_default();
        let prev_skill = self.session.as_ref().and_then(|s| s.active_skill.clone());
        let prev_usage = self
            .session
            .as_ref()
            .map(|s| s.total_usage)
            .unwrap_or_default();

        let resolved = resolve_agent_settings(
            &self.config,
            Some(&self.active_agent),
            self.provider_override,
            self.model_override.as_deref(),
            self.thinking_override,
            Some(self.approval_mode),
        );
        self.active_thinking = resolved.thinking_level;
        self.active_binary = resolved.binary.clone();
        self.active_routes = resolved.routes.clone();

        match build_provider_from_settings(&resolved, &self.paths.secrets_path) {
            Ok((provider, kind, source)) => {
                let model = provider.model_name().to_string();
                let toolbox = WorkspaceToolbox::new(self.paths.cwd.clone())
                    .with_approval_mode(self.approval_mode)
                    .with_approver(Arc::new(prompt_terminal_approval));
                let mut sess = AgentSession::new(provider, toolbox, DEFAULT_MAX_TURNS_COUNT);
                sess.history = prev_history;
                sess.active_skill = prev_skill;
                sess.total_usage = prev_usage;
                self.active_provider = Some(kind);
                self.active_model = Some(model);
                self.active_source = source;
                self.session = Some(sess);
            }
            Err(_) => {
                self.active_provider = None;
                self.active_model = None;
                self.active_source = SecretSource::None;
                self.session = None;
            }
        }
    }

    fn print_banner(&self) {
        let skill = self
            .session
            .as_ref()
            .and_then(|s| s.active_skill.as_deref());
        let banner = BannerState {
            cwd: &self.paths.cwd,
            api_base_url: &self.paths.api_base_url,
            config: &self.config,
            credentials_path: &self.paths.credentials_path,
            secrets_path: &self.paths.secrets_path,
            active_agent: &self.active_agent,
            active_provider: self.active_provider,
            active_model: self.active_model.as_deref(),
            active_source: self.active_source,
            thinking_level: self.active_thinking,
            approval_mode: self.approval_mode,
            update_mode: self.effective_update_mode,
            update_notice: self.update_notice.as_deref(),
            active_routes: &self.active_routes,
            active_skill: skill,
        };
        print!("{}", render_startup_banner(&banner));
    }

    fn format_prompt(&self) -> String {
        let mode_tag = match self.approval_mode {
            ApprovalMode::ReadOnly => "ro",
            ApprovalMode::Ask => "ask",
            ApprovalMode::Auto => "auto",
        };
        let skill_part = self
            .session
            .as_ref()
            .and_then(|s| s.active_skill.as_deref())
            .map(|s| format!(":{s}"))
            .unwrap_or_default();
        format!("exactory[{}{skill_part}|{mode_tag}]> ", self.active_agent)
    }

    fn spawn_background_update_if_eligible(&mut self) {
        if self.plugin_root.is_some() {
            return;
        }
        let (Some(state_dir), Some(current_exe)) =
            (self.state_dir.clone(), self.current_exe.clone())
        else {
            return;
        };
        let env_update_mode = std::env::var(UPDATE_MODE_ENV_NAME).ok();
        let eligible = is_process_auto_update_eligible(
            cfg!(debug_assertions),
            env_update_mode.as_deref(),
            self.effective_update_mode,
        );
        if !eligible {
            return;
        }
        let path_env = std::env::var_os("PATH");
        let effective_mode = self.effective_update_mode;
        let (tx, rx) = oneshot::channel();
        self.bg_update_rx = Some(rx);
        tokio::spawn(async move {
            let endpoints = UpdateEndpoints::production();
            let opts = UpdateRuntimeOptions {
                state_dir: &state_dir,
                current_version: CLI_VERSION_STR,
                current_exe: &current_exe,
                plugin_root: None,
                path_env: path_env.as_deref(),
                effective_mode,
                endpoints: &endpoints,
                now_unix: resolve_current_unix(),
            };
            if let Ok(outcome) = run_background_update(&opts, true, false).await {
                let _ = tx.send(outcome);
            }
        });
    }

    async fn poll_background_update(&mut self) {
        let Some(rx) = self.bg_update_rx.as_mut() else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => {
                self.bg_update_rx = None;
                outcome
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Closed) => {
                self.bg_update_rx = None;
                return;
            }
        };
        match outcome {
            BackgroundOutcome::Installed {
                version,
                shadow_paths,
            } => {
                let notice = match format_shadow_notice(&shadow_paths) {
                    Some(shadow) => {
                        format!("update: installed v{version} (active on next run); {shadow}")
                    }
                    None => format!("update: installed v{version} (active on next run)"),
                };
                println!("  {}", Style::new().green().dim().apply_to(&notice));
                self.update_notice = Some(format!("update ready: v{version} (active on next run)"));
            }
            BackgroundOutcome::Available { version } => {
                if self.effective_update_mode != UpdateMode::Ask
                    || self.declined_update_versions.contains(&version)
                {
                    return;
                }
                if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
                    return;
                }
                let prompt = format!("Update exactory from v{CLI_VERSION_STR} to v{version}?");
                match prompt_update_confirmation(&prompt, false) {
                    Ok(true) => {
                        run_repl_foreground_update(self, false, Some(&version), true).await;
                    }
                    Ok(false) => {
                        self.declined_update_versions.insert(version);
                    }
                    Err(err) => print_err(&err),
                }
            }
            BackgroundOutcome::UpToDate | BackgroundOutcome::Skipped => {}
        }
    }
}

pub async fn run_interactive_repl(opts: ReplLaunchOptions) -> AgentResult<()> {
    let mut state = InteractiveState::initialize(&opts)?;
    state.print_banner();
    state.spawn_background_update_if_eligible();

    let mut editor: Editor<ReplHelper, rustyline::history::DefaultHistory> = Editor::new()
        .map_err(|e| AgentError::Io(format!("failed to initialize terminal editor: {e}")))?;
    editor.set_helper(Some(ReplHelper::build(
        &state.config,
        state.active_provider,
        state.discovered_models.as_ref(),
    )));
    if let Some(ref hp) = opts.history_path {
        let _ = editor.load_history(hp);
    }

    loop {
        state.poll_background_update().await;
        let prompt = state.format_prompt();
        match editor.readline(&prompt) {
            Ok(raw_line) => {
                let line = raw_line.trim();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line);
                if line.starts_with('/') {
                    let should_exit = handle_slash_command(line, &mut state).await;
                    editor.set_helper(Some(ReplHelper::build(
                        &state.config,
                        state.active_provider,
                        state.discovered_models.as_ref(),
                    )));
                    if should_exit {
                        break;
                    }
                    continue;
                }

                if let (Some(kind), Some(model)) =
                    (state.active_provider, state.active_model.as_deref())
                    && kind.is_cli_exec()
                {
                    let binary = state
                        .active_binary
                        .as_deref()
                        .or_else(|| kind.default_binary())
                        .unwrap_or(kind.as_str());
                    if let Ok(args) = build_cli_exec_args(
                        kind,
                        model,
                        Some(state.active_thinking),
                        state.approval_mode,
                        false,
                    ) {
                        let preview = format_command_preview(binary, &args);
                        if state.approval_mode == ApprovalMode::Ask {
                            match prompt_cli_exec_approval(&preview) {
                                ApprovalReply::AllowOnce => {}
                                ApprovalReply::AllowSessionAuto => {
                                    state.approval_mode = ApprovalMode::Auto;
                                    state.rebuild_session();
                                    println!(
                                        "  approval mode switched to {}",
                                        format_approval_badge(state.approval_mode)
                                    );
                                }
                                ApprovalReply::Deny => {
                                    println!("  cancelled.");
                                    continue;
                                }
                            }
                        } else {
                            println!(
                                "  {}",
                                Style::new().dim().apply_to(format!("via: {preview}"))
                            );
                        }
                    }
                }

                let Some(sess) = state.session.as_mut() else {
                    println!(
                        "  No model provider configured. Run /setup to configure API keys or pick codex-cli / claude-cli."
                    );
                    continue;
                };

                match sess.run_user_turn(line).await {
                    Ok(summary) => {
                        state.approval_mode = sess.toolbox.approval_mode;
                        println!("\n{}\n", summary.reply_text);
                        if summary.tool_calls_executed > 0
                            || summary.total_usage.input_tokens > 0
                            || summary.total_usage.output_tokens > 0
                        {
                            println!(
                                "  {}\n",
                                Style::new().dim().apply_to(format!(
                                    "[turns={} tools={} denied={} tokens={}/{}]",
                                    summary.turns_used,
                                    summary.tool_calls_executed,
                                    summary.denied_tool_calls,
                                    summary.total_usage.input_tokens,
                                    summary.total_usage.output_tokens
                                ))
                            );
                        }
                    }
                    Err(err) => {
                        eprintln!("  {} {err}", Style::new().red().bold().apply_to("error:"))
                    }
                }
            }
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => break,
            Err(err) => {
                eprintln!("terminal error: {err}");
                break;
            }
        }
    }

    if let Some(ref hp) = opts.history_path {
        if let Some(parent) = hp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = editor.save_history(hp);
    }
    Ok(())
}

async fn handle_slash_command(line: &str, state: &mut InteractiveState) -> bool {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().map(str::trim).unwrap_or("");

    match cmd {
        "/exit" | "/quit" => return true,
        "/help" => println!("{}", render_help_text()),
        "/setup" => {
            if let Err(err) = run_setup_wizard(&state.paths).await {
                print_err(&err);
            } else {
                state.reload_config(true);
                state.print_banner();
            }
        }
        "/connect" => handle_connect_slash(rest, state).await,
        "/keys" => handle_keys_slash(rest, state),
        "/provider" => handle_provider_slash(rest, state),
        "/model" => handle_model_slash(rest, state).await,
        "/routes" => handle_routes_slash(rest, state).await,
        "/thinking" => handle_thinking_slash(rest, state),
        "/agent" => handle_agent_slash(rest, state).await,
        "/mode" => handle_mode_slash(rest, state),
        "/auto" => {
            let next = if state.approval_mode == ApprovalMode::Auto {
                ApprovalMode::Ask
            } else {
                ApprovalMode::Auto
            };
            state.approval_mode = next;
            state.rebuild_session();
            println!("  approval mode: {}", format_approval_badge(next));
        }
        "/exactory" => handle_exactory_slash(rest, state).await,
        "/update" => handle_update_slash(rest, state).await,
        "/zenodo" => handle_zenodo_slash(rest, state).await,
        "/config" => {
            if rest == "path" {
                println!("  config:      {}", state.paths.config_path.display());
                println!("  secrets:     {}", state.paths.secrets_path.display());
                println!("  credentials: {}", state.paths.credentials_path.display());
            } else if let Ok(rendered) = serde_json::to_string_pretty(&state.config) {
                println!("{rendered}");
            }
        }
        "/skills" => {
            for skill in list_embedded_skills() {
                println!(
                    "  {:<25} {:>7} B  {}",
                    skill.name,
                    skill.content.len(),
                    Style::new()
                        .dim()
                        .apply_to(extract_skill_description(skill))
                );
            }
        }
        "/skill" => {
            if rest.is_empty() {
                println!("  Usage: /skill <name>");
            } else if let Some(sess) = state.session.as_mut() {
                match sess.activate_skill(rest) {
                    Ok(bytes) => println!("  Activated skill '{rest}' ({bytes} bytes embedded)."),
                    Err(err) => print_err(&err),
                }
            } else {
                println!("  Configure a model provider first (/setup).");
            }
        }
        "/status" => {
            state.print_banner();
            if let Some(ref sess) = state.session {
                println!(
                    "  messages={}  tokens_in={}  tokens_out={}\n",
                    sess.history.len(),
                    sess.total_usage.input_tokens,
                    sess.total_usage.output_tokens,
                );
            }
        }
        "/gates" => {
            if rest.is_empty() {
                println!("  Usage: /gates <shell command>");
            } else {
                let decision = evaluate_pre_tool_gate(
                    &state.paths.cwd,
                    &ToolAction::RunCommand {
                        command: rest.to_string(),
                    },
                );
                match decision {
                    GateDecision::Allow => {
                        println!("  {}", Style::new().green().bold().apply_to("ALLOW"));
                    }
                    GateDecision::Deny { rule, reason } => {
                        println!(
                            "  {} [{rule}]: {reason}",
                            Style::new().red().bold().apply_to("DENY")
                        );
                    }
                }
            }
        }
        "/clear" => {
            if let Some(sess) = state.session.as_mut() {
                sess.clear_history();
                println!("  Conversation history cleared.");
            }
        }
        other => println!("  Unknown command '{other}'. Type /help."),
    }
    false
}

async fn handle_connect_slash(rest: &str, state: &InteractiveState) {
    let timeout = Duration::from_secs(DEFAULT_PROBE_TIMEOUT_SECS);
    let reports = if rest.is_empty() || rest == "--quick" || rest == "quick" {
        ProbeTarget::all_targets()
            .into_iter()
            .map(|t| {
                inspect_quick_status(
                    t,
                    &state.config,
                    &state.paths.credentials_path,
                    &state.paths.secrets_path,
                    &state.paths.api_base_url,
                )
            })
            .collect()
    } else if rest == "all" || rest == "--all" {
        let mut out = Vec::new();
        for target in ProbeTarget::all_targets() {
            let quick = inspect_quick_status(
                target,
                &state.config,
                &state.paths.credentials_path,
                &state.paths.secrets_path,
                &state.paths.api_base_url,
            );
            if quick.status == ProbeStatus::Configured {
                println!("  probing {}...", target.as_str());
                out.push(
                    run_live_probe(
                        target,
                        &state.config,
                        Some(&state.active_agent),
                        &state.paths.credentials_path,
                        &state.paths.secrets_path,
                        &state.paths.api_base_url,
                        timeout,
                    )
                    .await,
                );
            } else {
                out.push(quick);
            }
        }
        out
    } else if rest == "zenodo" {
        let mut out = Vec::new();
        for env in [ZenodoEnvironment::Sandbox, ZenodoEnvironment::Production] {
            let t = ProbeTarget::Zenodo(env);
            println!("  probing {}...", t.as_str());
            out.push(
                run_live_probe(
                    t,
                    &state.config,
                    Some(&state.active_agent),
                    &state.paths.credentials_path,
                    &state.paths.secrets_path,
                    &state.paths.api_base_url,
                    timeout,
                )
                .await,
            );
        }
        out
    } else {
        match ProbeTarget::parse_label(rest) {
            Ok(target) => {
                println!("  probing {}...", target.as_str());
                vec![
                    run_live_probe(
                        target,
                        &state.config,
                        Some(&state.active_agent),
                        &state.paths.credentials_path,
                        &state.paths.secrets_path,
                        &state.paths.api_base_url,
                        timeout,
                    )
                    .await,
                ]
            }
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    };
    println!("\n{}", render_probe_table(&reports));
    if rest.is_empty() {
        println!(
            "  {}\n",
            Style::new()
                .dim()
                .apply_to("Run `/connect <target>` (e.g. `/connect codex-cli`) or `/connect all` for live checks.")
        );
    }
}

fn handle_keys_slash(rest: &str, state: &mut InteractiveState) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("list") => {
            match list_secret_statuses(
                &state.paths.secrets_path,
                &state.paths.credentials_path,
                |k| std::env::var(k).ok(),
            ) {
                Ok(statuses) => println!(
                    "\n{}",
                    render_secrets_table(
                        &statuses,
                        &state.paths.secrets_path,
                        &state.paths.credentials_path,
                    )
                ),
                Err(err) => print_err(&err),
            }
        }
        Some("set") => {
            let key_arg = parts.next();
            if parts.next().is_some() {
                println!(
                    "  Do not pass secret values inline. Run `/keys set <KEY>` to enter it masked."
                );
                return;
            }
            match run_secret_set_interactive(&state.paths, key_arg) {
                Ok(Some(saved)) => {
                    state.rebuild_session();
                    println!("  ok: saved {saved} (mode 0600).");
                }
                Ok(None) => println!("  cancelled."),
                Err(err) => print_err(&err),
            }
        }
        Some("remove" | "rm" | "delete") => {
            let Some(key_arg) = parts.next() else {
                println!("  Usage: /keys remove <KEY>");
                return;
            };
            match remove_named_secret(&state.paths, key_arg) {
                Ok((key, true)) => {
                    state.rebuild_session();
                    println!("  ok: removed {key}.");
                }
                Ok((key, false)) => println!("  {key} was not stored locally."),
                Err(err) => print_err(&err),
            }
        }
        _ => println!("  Usage: /keys [list | set [KEY] | remove <KEY>]"),
    }
}

fn handle_provider_slash(rest: &str, state: &mut InteractiveState) {
    let chosen = if rest.is_empty() {
        match pick_backend_interactive(&state.paths, state.active_provider) {
            Ok(Some(k)) => k,
            Ok(None) => return,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    } else {
        match ProviderId::parse_label(rest) {
            Ok(k) => k,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    };
    state.provider_override = Some(chosen);
    state.model_override = None;
    state.rebuild_session();
    match &state.active_model {
        Some(model) => println!(
            "  active: {} · {} (thinking: {}) [{}]",
            chosen.as_str(),
            model,
            state.active_thinking.as_str(),
            chosen.transport().as_str()
        ),
        None => println!(
            "  selected {} [{}], not ready yet. Run `/keys set {}` or `/setup`.",
            chosen.as_str(),
            chosen.transport().as_str(),
            chosen.as_str()
        ),
    }
}

async fn handle_model_slash(rest: &str, state: &mut InteractiveState) {
    let Some(kind) = state.active_provider.or(state.provider_override) else {
        let chosen = match pick_backend_interactive(&state.paths, None) {
            Ok(Some(k)) => k,
            Ok(None) => return,
            Err(err) => {
                print_err(&err);
                return;
            }
        };
        state.provider_override = Some(chosen);
        state.rebuild_session();
        apply_model_picker(chosen, state).await;
        return;
    };
    if rest.is_empty() {
        apply_model_picker(kind, state).await;
        return;
    }
    state.model_override = Some(rest.to_string());
    state.rebuild_session();
    println!(
        "  active: {} · {rest} [{}]",
        kind.as_str(),
        kind.transport().as_str()
    );
}

async fn apply_model_picker(kind: ProviderId, state: &mut InteractiveState) {
    let catalog = fetch_provider_models(
        &state.config,
        Some(&state.active_agent),
        kind,
        &state.paths.secrets_path,
        DEFAULT_MODEL_LIST_TIMEOUT,
    )
    .await;
    if catalog.source == ModelCatalogSource::Live {
        state.discovered_models = Some((kind, catalog.models.clone()));
    }
    match pick_model_or_route_interactive(
        &state.paths,
        kind,
        &catalog,
        state.active_model.as_deref(),
        state.active_thinking,
    )
    .await
    {
        Ok(ModelPickOutcome::SelectedModel(chosen)) => {
            state.model_override = Some(chosen.clone());
            state.rebuild_session();
            println!(
                "  active: {} · {chosen} [{}]",
                kind.as_str(),
                kind.transport().as_str()
            );
        }
        Ok(ModelPickOutcome::SwitchRoute(route)) => {
            state.provider_override = Some(route.provider);
            state.model_override = Some(route.model.clone());
            state.thinking_override = Some(route.thinking_level);
            state.rebuild_session();
            println!(
                "  active: {} · {} (thinking: {}) [{}]",
                route.provider.as_str(),
                route.model,
                route.thinking_level.as_str(),
                route.transport.as_str()
            );
        }
        Ok(ModelPickOutcome::Back) => {}
        Err(err) => print_err(&err),
    }
}

async fn handle_routes_slash(rest: &str, state: &mut InteractiveState) {
    let target = rest.trim();
    if target == "list" {
        println!(
            "\n{}",
            render_agent_routes_table(
                &state.config,
                &state.active_agent,
                &state.paths.secrets_path
            )
        );
        return;
    }
    let agent = if target.is_empty() {
        state.active_agent.clone()
    } else {
        match validate_agent_name(target) {
            Ok(name) => name,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    };
    match run_agent_config_interactive(&state.paths, Some(&agent)).await {
        Ok(Some(saved)) => {
            state.reload_config(saved == state.active_agent);
        }
        Ok(None) => {}
        Err(err) => print_err(&err),
    }
}

fn handle_thinking_slash(rest: &str, state: &mut InteractiveState) {
    let chosen = if rest.is_empty() {
        match pick_thinking_interactive(state.active_thinking) {
            Ok(Some(level)) => level,
            Ok(None) => return,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    } else {
        match ThinkingLevel::parse_label(rest) {
            Ok(level) => level,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    };
    state.thinking_override = Some(chosen);
    state.rebuild_session();
    println!("  thinking level: {}", chosen.as_str());
}

fn handle_mode_slash(rest: &str, state: &mut InteractiveState) {
    let chosen = if rest.is_empty() {
        match pick_approval_interactive(state.approval_mode) {
            Ok(Some(mode)) => mode,
            Ok(None) => return,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    } else {
        match ApprovalMode::parse_label(rest) {
            Ok(mode) => mode,
            Err(err) => {
                print_err(&err);
                return;
            }
        }
    };
    state.approval_mode = chosen;
    state.rebuild_session();
    println!("  approval mode: {}", format_approval_badge(chosen));
}

async fn handle_agent_slash(rest: &str, state: &mut InteractiveState) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None | Some("list") => {
            println!(
                "\n{}",
                render_agents_table(&state.config, &state.active_agent)
            );
        }
        Some("set" | "edit" | "config") => {
            let target = parts.next();
            match run_agent_config_interactive(&state.paths, target).await {
                Ok(Some(saved_agent)) => {
                    state.active_agent = saved_agent;
                    state.reload_config(true);
                }
                Ok(None) => println!("  cancelled."),
                Err(err) => print_err(&err),
            }
        }
        Some(name) => match validate_agent_name(name) {
            Ok(clean) => {
                state.active_agent = clean.clone();
                state.reload_config(true);
                println!(
                    "  active agent: {clean} ({} / {} · thinking:{} · approval:{})",
                    state
                        .active_provider
                        .map_or("unconfigured", ProviderId::as_str),
                    state.active_model.as_deref().unwrap_or("-"),
                    state.active_thinking.as_str(),
                    state.approval_mode.as_str()
                );
            }
            Err(err) => print_err(&err),
        },
    }
}

async fn handle_exactory_slash(rest: &str, state: &InteractiveState) {
    let mut parts = rest.split_whitespace();
    match parts.next() {
        None => {
            if let Err(err) = run_exactory_auth_menu(&state.paths).await {
                print_err(&err);
            }
        }
        Some("status") => {
            let env_key = std::env::var("EXACTORY_API_KEY").ok();
            match inspect_whoami(env_key.as_deref(), &state.paths.credentials_path) {
                WhoamiStatus::Environment => {
                    println!(
                        "  source: environment ({})",
                        state.paths.api_base_url.as_str()
                    );
                }
                WhoamiStatus::File { path, email, label } => {
                    println!("  source: file ({email}, label: {label}, path: {path})");
                }
                WhoamiStatus::None => {
                    println!("  not signed in. Run `/exactory` to register or log in.")
                }
            }
        }
        Some("signup") => {
            let Some(email) = parts.next() else {
                if let Err(err) = run_exactory_auth_menu(&state.paths).await {
                    print_err(&err);
                }
                return;
            };
            match prompt_masked_secret("Password (12 to 72 characters)", true) {
                Ok(pw) => match run_exactory_password_signup(&state.paths, email, &pw).await {
                    Ok(()) => println!("  ok: confirmation email sent to {email}."),
                    Err(err) => print_err(&err),
                },
                Err(err) => print_err(&err),
            }
        }
        Some("login") => {
            let Some(email) = parts.next() else {
                if let Err(err) = run_exactory_auth_menu(&state.paths).await {
                    print_err(&err);
                }
                return;
            };
            match prompt_masked_secret("Password", false) {
                Ok(pw) => match run_exactory_password_login(&state.paths, email, &pw, None).await {
                    Ok((label, path)) => println!(
                        "  ok: saved API key '{label}' to {} (mode 0600).",
                        shorten_home_path(&path)
                    ),
                    Err(err) => print_err(&err),
                },
                Err(err) => print_err(&err),
            }
        }
        Some("code") => {
            let Some(email) = parts.next() else {
                println!("  Usage: /exactory code <email> [one-time-code]");
                return;
            };
            if let Some(code) = parts.next() {
                match run_exactory_code_exchange(&state.paths, email, code, None).await {
                    Ok((label, path)) => println!(
                        "  ok: saved API key '{label}' to {} (mode 0600).",
                        shorten_home_path(&path)
                    ),
                    Err(err) => print_err(&err),
                }
            } else {
                match run_exactory_code_request(&state.paths, email).await {
                    Ok(()) => println!(
                        "  ok: one-time code sent to {email}. Run `/exactory code {email} <code>`."
                    ),
                    Err(err) => print_err(&err),
                }
            }
        }
        Some("logout") => match remove_credentials(&state.paths.credentials_path) {
            Ok(Some(path)) => println!("  ok: removed {path}."),
            Ok(None) => println!("  no saved credentials file found."),
            Err(err) => print_err(&err),
        },
        _ => println!(
            "  Usage: /exactory [status | signup <email> | login <email> | code <email> [code] | logout]"
        ),
    }
}

async fn handle_update_slash(rest: &str, state: &mut InteractiveState) {
    let tokens: Vec<&str> = rest.split_whitespace().collect();
    if let Some("mode") = tokens.first().copied() {
        match tokens.get(1).copied() {
            None => {
                println!(
                    "  update mode: {}  (choices: auto, ask, off)",
                    format_update_mode_badge(state.effective_update_mode)
                );
                if let Ok(env_val) = std::env::var(UPDATE_MODE_ENV_NAME)
                    && is_valid_env_update_mode(Some(&env_val))
                {
                    println!(
                        "  {}",
                        Style::new().dim().apply_to(format!(
                            "note: {UPDATE_MODE_ENV_NAME}={env_val} overrides config.json on startup"
                        ))
                    );
                }
            }
            Some(raw_mode) if tokens.len() == 2 => match UpdateMode::parse_label(raw_mode) {
                Ok(mode) => {
                    state.config.update_mode = mode;
                    if let Err(err) = save_app_config(&state.paths.config_path, &state.config) {
                        print_err(&err);
                        return;
                    }
                    state.effective_update_mode = mode;
                    if mode == UpdateMode::Off {
                        state.bg_update_rx = None;
                    }
                    println!("  update mode saved: {}", format_update_mode_badge(mode));
                    if let Ok(env_val) = std::env::var(UPDATE_MODE_ENV_NAME)
                        && is_valid_env_update_mode(Some(&env_val))
                    {
                        println!(
                            "  {}",
                            Style::new().dim().apply_to(format!(
                                "note: {UPDATE_MODE_ENV_NAME}={env_val} is set in this shell and overrides config.json in new sessions"
                            ))
                        );
                    }
                }
                Err(err) => print_err(&err),
            },
            _ => println!("  Usage: /update [check | mode [auto|ask|off] | <version>]"),
        }
        return;
    }

    let (check_only, explicit_version) = match tokens.as_slice() {
        [] => (false, None),
        ["check"] => (true, None),
        [version] => (false, Some(*version)),
        _ => {
            println!("  Usage: /update [check | mode [auto|ask|off] | <version>]");
            return;
        }
    };

    run_repl_foreground_update(state, check_only, explicit_version, false).await;
}

async fn run_repl_foreground_update(
    state: &mut InteractiveState,
    check_only: bool,
    explicit_version: Option<&str>,
    assume_yes: bool,
) {
    let (Some(state_dir), Some(current_exe)) =
        (state.state_dir.as_deref(), state.current_exe.as_deref())
    else {
        print_err(&"cannot resolve executable path or state directory for update");
        return;
    };
    let path_env = std::env::var_os("PATH");
    let endpoints = UpdateEndpoints::production();
    let opts = UpdateRuntimeOptions {
        state_dir,
        current_version: CLI_VERSION_STR,
        current_exe,
        plugin_root: state.plugin_root.as_deref(),
        path_env: path_env.as_deref(),
        effective_mode: state.effective_update_mode,
        endpoints: &endpoints,
        now_unix: resolve_current_unix(),
    };
    let req = ForegroundUpdateRequest {
        check_only,
        plugin_bin: false,
        explicit_version,
        assume_yes,
        is_interactive: std::io::stdin().is_terminal() && std::io::stderr().is_terminal(),
        checksum_timeout: Duration::from_secs(PLUGIN_CHECKSUM_TIMEOUT_SECS),
        archive_timeout: Duration::from_secs(PLUGIN_ARCHIVE_TIMEOUT_SECS),
        lock_wait: Duration::from_millis(FOREGROUND_LOCK_WAIT_MS),
        lock_poll: Duration::from_millis(FOREGROUND_LOCK_POLL_MS),
    };
    let result = execute_foreground_update(&opts, &req, |current, target, _| {
        prompt_update_confirmation(
            &format!("Update exactory from v{current} to v{target}?"),
            true,
        )
    })
    .await;
    match result {
        Ok(report) => {
            println!("  {}", report.message);
            if let Some(shadow) = format_shadow_notice(&report.shadow_paths) {
                println!("  {}", Style::new().yellow().apply_to(shadow));
            }
            if matches!(
                report.status,
                UpdateStatus::Installed | UpdateStatus::Skipped
            ) && let Some(ver) = report.target_version
            {
                state.update_notice = Some(format!("update ready: v{ver} (active on next run)"));
            }
        }
        Err(err) => print_err(&err),
    }
}

async fn handle_zenodo_slash(rest: &str, state: &mut InteractiveState) {
    match rest {
        "" | "status" => {
            let sbx_env = std::env::var("ZENODO_SANDBOX_TOKEN").ok();
            let prod_env = std::env::var("ZENODO_TOKEN").ok();
            let sbx_src = resolve_secret_with_source(
                "ZENODO_SANDBOX_TOKEN",
                sbx_env.as_deref(),
                &state.paths.secrets_path,
            )
            .map_or(SecretSource::None, |(_, s)| s);
            let prod_src = resolve_secret_with_source(
                "ZENODO_TOKEN",
                prod_env.as_deref(),
                &state.paths.secrets_path,
            )
            .map_or(SecretSource::None, |(_, s)| s);
            println!(
                "\n{}",
                render_zenodo_summary(&state.config.zenodo, sbx_src, prod_src)
            );
        }
        "setup" | "config" | "token" => {
            if let Err(err) = run_zenodo_setup_interactive(&state.paths) {
                print_err(&err);
            } else {
                state.reload_config(false);
            }
        }
        "verify" | "test" | "connect" => handle_connect_slash("zenodo", state).await,
        _ => println!("  Usage: /zenodo [status | setup | verify]"),
    }
}

fn print_err(err: &impl std::fmt::Display) {
    eprintln!("  {} {err}", Style::new().red().bold().apply_to("error:"));
}

#[cfg(test)]
mod update_repl_tests {
    use super::*;

    #[test]
    fn completes_update_slash_command_and_modes() {
        let helper = ReplHelper::build(&AppConfig::default(), None, None);
        let (_, root_matches) = helper.compute_candidates("/up");
        assert_eq!(root_matches, vec!["/update"]);

        let (_, sub_matches) = helper.compute_candidates("/update ");
        assert_eq!(sub_matches, vec!["check", "mode"]);

        let (_, mode_matches) = helper.compute_candidates("/update mode ");
        assert_eq!(mode_matches, vec!["auto", "ask", "off"]);

        let (_, ask_matches) = helper.compute_candidates("/update mode a");
        assert_eq!(ask_matches, vec!["auto", "ask"]);
    }
}
