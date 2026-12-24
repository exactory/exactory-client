use std::fs;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use exactory_agent::provider::{
    ProviderKind, RouteBuildRequest, build_provider_for_route, build_provider_from_settings,
    probe_model_providers_auth, resolve_requested_provider_for_route,
};
use exactory_agent::repl::{ReplLaunchOptions, run_interactive_repl};
use exactory_agent::review_runner::{probe_review_route_live, run_review_assignment_live};
use exactory_agent::session::AgentSession;
use exactory_agent::tools::WorkspaceToolbox;
use exactory_agent::wizard::CliStoragePaths;
use exactory_core::CLI_VERSION_STR;
use exactory_core::acquisition::{
    CollectCohortOptions, FulltextImportOptions, FulltextOrigin, LiveQueryRequest,
    ResumeCohortOptions, acquire_work, collect_cohort, execute_live_source_query,
    import_fulltext_file_with_options, list_live_query_providers, preview_live_source_query,
    read_collection_status, resume_cohort,
};
use exactory_core::assets::{
    compute_constitution_sha256, extract_skill_description, find_embedded_skill,
    get_constitution_text, list_embedded_skills, list_research_cli_examples,
    lookup_research_cli_example,
};
use exactory_core::check::{
    AddOptions, AddTarget, LookupOptions, LookupSource, RegistryEndpoints, add_citation,
    find_draft_workspace, format_gate_pass, format_lookup_report, lookup_citations,
    verify_citation_gate,
};
use exactory_core::cohort::{
    CohortDefinition, DEFAULT_ARXIV_BASE_URL, DEFAULT_ZENODO_BASE_URL, compute_cohort_window,
    freeze_cohort_from_arxiv, freeze_cohort_from_zenodo,
};
use exactory_core::config::{
    ApiBaseUrl, resolve_app_config_path, resolve_credentials_path, resolve_home_dir,
    resolve_secrets_path, resolve_state_dir,
};
use exactory_core::credentials::{inspect_whoami, load_api_key, remove_credentials};
use exactory_core::derive::check_derivation_steps_file;
use exactory_core::draft::{
    DepositOptions, ZenodoEnvironment, attach_problem_deposit, deposit_draft, init_draft_workspace,
};
use exactory_core::error::{CoreError, CoreResult, EXIT_CODE_ERROR, EXIT_CODE_OK};
use exactory_core::execution::{
    DEFAULT_COLAB_POLL_SECS, DEFAULT_STREAM_LIMIT_BYTES, ProbeOptions, RunExperimentOptions,
    bind_experiment_run_request, parse_run_binding_request, preview_reconcile_experiment_run,
    reconcile_experiment_run, record_cycle_plan, record_execution_admission,
    run_admitted_experiment, run_exploratory_probe, serve_colab_loop,
};
use exactory_core::fs_atomic::ensure_private_dir;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_pre_tool_gate};
use exactory_core::lab::{
    StudyStatePatch, append_decision, check_colab_status, find_study_workspace,
    init_study_workspace, inspect_lab_keys, is_legacy_sqlite_workspace, read_study_state,
    update_study_state,
};
use exactory_core::market::{MarketClient, Method};
use exactory_core::math_preflight::{
    format_origin, format_retry_advice, load_math_receipt_for_verify,
    post_math_problem_with_receipt, run_math_problem_preflight_only, verify_math_receipt,
};
use exactory_core::math_search::native_audit::{
    NativeAuditRequest, audit_native_attacks, format_native_audit_human,
};
use exactory_core::math_search::{
    SearchCommandRequest, StepVerifyKind, TaskAction, add_journal_move_with_problem_before,
    check_attack_unit, check_problem, compute_attack_budget, compute_attack_status,
    execute_search_command, finish_attack, format_search_command_help, init_attack,
    manage_attack_task, mark_strategy_failed, plan_attack, rank_attack, stall_attack,
    validate_search_arguments, verify_attack_step,
};
use exactory_core::openness::{export_openness_packet_with_options, record_problem_openness};
use exactory_core::package::build_deposit_package;
use exactory_core::problem::{
    add_problem_area, assess_problem_post_readiness, carry_problem_objections,
    export_problem_bundle_with_kind, init_problem_workspace, preview_problem_post_external,
    preview_problem_value, record_form_outcome, record_forming_call, record_problem_assessment,
    record_problem_attempt, record_problem_candidate, record_problem_candidate_transfer,
    record_problem_citation_metadata, record_problem_decision, record_problem_post_external,
    record_problem_post_fact, record_problem_posted, record_problem_report,
    record_problem_search_step, record_problem_slate, record_problem_statement,
    record_problem_value, stage_claim_links, validate_pinned_github_proof_url,
    verify_claim_links_against_github_links,
};
use exactory_core::research::{
    check_claims_currency, check_store_records, compute_foundation_report, compute_next_action,
    compute_workspace_status, defer_source, evaluate_research_gate, query_population,
    record_availability, record_bundle_selection, record_checkpoint, record_context,
    record_contribution_analysis, record_cycle, record_cycle_assessment, record_depth_plan,
    record_execution_result, record_gate_auto_pass, record_gate_override, record_grand_challenge,
    record_innovation, record_literature_search, record_local_artifact_with_options,
    record_manuscript, record_manuscript_prediction, record_manuscript_review,
    record_publication_bundle, record_publication_scope, record_rationale, record_reading,
    record_reading_batch, record_research_decision, record_research_lead, record_resource_budget,
    record_scoped_review, record_source_impact, record_standards, record_strategy_dossier,
    record_study_intent, record_study_target, record_work_item, render_output_views,
    require_fulltext, resume_source, select_publication_scope,
};
use exactory_core::review::{
    assess_assignment_state, assess_route_state, build_strategy_packet, compute_budget_usage,
    create_review_assignment, evaluate_review_series, record_imported_output_correction,
    record_imported_review_attempt, record_imported_review_run, record_imported_route_probe,
    record_output_refusal, record_review_adjudication, record_review_context_event,
    record_value_review, register_review_route, request_or_release_review_stop, set_review_budget,
};
use exactory_core::secret::SecretString;
use exactory_core::settings::{
    ApprovalMode, ThinkingLevel, UpdateMode, format_zenodo_creator_names, load_app_config,
    resolve_agent_settings,
};
use exactory_core::store::{ResearchStore, encode_canonical_json, find_research_workspace};
use exactory_core::update::scan_shadow_binaries;
use exactory_core::validation::{
    DEFAULT_JSON_MAX_DEPTH, build_api_path, encode_identifier_path,
    is_supported_math_paper_identifier, normalize_paper_identifier, parse_citations_json,
    parse_strict_json, split_math_statement, validate_evidence_url, validate_lean_source_url,
    validate_lean_theorem_name, validate_math_area, validate_plain_text,
    validate_plain_text_bounds, validate_posted_github_url, validate_utf16_bounds,
    validate_versioned_writeup,
};
use exactory_core::vault::{list_secret_statuses, load_secret_env_first};
use serde_json::{Value, json};

use crate::cli::{
    AddFormalStatementArgs, CheckCommand, CohortCommand, Command, DeclaredProblemStatus,
    DeriveCommand, DraftCommand, LabCommand, LabStateCommand, MathAuditArgs, MathCommand,
    MathJournalCommand, MathTaskCommand, MathVerifyCommand, OnOff, PostChallengeArgs,
    PostLeanCheckArgs, PostProblemArgs, PostProofArgs, ProblemCommand, ProofClaim, ResearchCommand,
    ResearchJsonMutationArgs, ResearchQueryArgs, ReviewCommand, SkillsCommand, SubmitArgs,
    VerifyProblemArgs,
};

use crate::suite::{
    UpdateCommandArgs, dispatch_config, dispatch_connect, dispatch_keys, dispatch_login,
    dispatch_setup, dispatch_signup, dispatch_update, dispatch_zenodo,
};
use crate::{write_stdout, write_stdout_line};

const CHECK_PLACEHOLDER_REQUEST_ID: &str = "__check__";
const MAX_DRY_RUN_DIR_ATTEMPTS_COUNT: u32 = 64;
const MAX_PROBLEM_GITHUB_LINK_ARGS_COUNT: usize = 20;

pub struct RuntimeContext {
    pub base_url: ApiBaseUrl,
    pub cwd: PathBuf,
    pub config_path: PathBuf,
    pub secrets_path: PathBuf,
    pub credentials_path: PathBuf,
    pub state_dir: Option<PathBuf>,
    pub history_path: Option<PathBuf>,
    pub current_exe: Option<PathBuf>,
    pub plugin_root: Option<PathBuf>,
    pub effective_update_mode: UpdateMode,
    pub env_api_key: Option<String>,
}

impl RuntimeContext {
    pub fn build(base_url: ApiBaseUrl, current_exe: Option<PathBuf>) -> CoreResult<Self> {
        let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
        let xdg_config = std::env::var("XDG_CONFIG_HOME").ok();
        let xdg_state = std::env::var("XDG_STATE_HOME").ok();
        let home = resolve_home_dir();
        let config_path = resolve_app_config_path(xdg_config.as_deref(), home.as_deref())?;
        let secrets_path = resolve_secrets_path(xdg_config.as_deref(), home.as_deref())?;
        let credentials_path = resolve_credentials_path(xdg_config.as_deref(), home.as_deref())?;
        let state_dir = resolve_state_dir(xdg_state.as_deref(), home.as_deref()).ok();
        let history_path = state_dir.as_ref().map(|d| d.join("history.txt"));
        let plugin_root = std::env::var_os("EXACTORY_PLUGIN_ROOT")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let env_api_key = std::env::var("EXACTORY_API_KEY").ok();
        Ok(Self {
            base_url,
            cwd,
            config_path,
            secrets_path,
            credentials_path,
            state_dir,
            history_path,
            current_exe,
            plugin_root,
            effective_update_mode: UpdateMode::Auto,
            env_api_key,
        })
    }

    #[must_use]
    pub fn storage_paths(&self) -> CliStoragePaths {
        CliStoragePaths {
            cwd: self.cwd.clone(),
            api_base_url: self.base_url.clone(),
            config_path: self.config_path.clone(),
            secrets_path: self.secrets_path.clone(),
            credentials_path: self.credentials_path.clone(),
        }
    }

    fn build_market_client(&self) -> CoreResult<MarketClient> {
        let key = load_api_key(self.env_api_key.as_deref(), &self.credentials_path);
        MarketClient::build(self.base_url.clone(), key, self.cwd.clone())
    }
}

fn print_json(value: &Value) -> CoreResult<()> {
    let rendered = serde_json::to_string_pretty(value)
        .map_err(|e| CoreError::Json(format!("failed to format JSON output: {e}")))?;
    write_stdout_line(&rendered)
}

fn read_non_sealed_cli_file(
    workspace: Option<&Path>,
    path: &Path,
    label: &str,
) -> CoreResult<Vec<u8>> {
    let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
    let (_resolved, bytes) =
        exactory_core::store::read_non_sealed_regular_file_any(workspace, &cwd, path, label)?;
    Ok(bytes)
}

fn read_text_arg(
    inline: Option<String>,
    file: Option<PathBuf>,
    field_name: &str,
) -> CoreResult<String> {
    match (inline, file) {
        (Some(text), None) => Ok(text),
        (None, Some(path)) => {
            let bytes = read_non_sealed_cli_file(None, &path, field_name)?;
            String::from_utf8(bytes).map_err(|e| {
                CoreError::Validation(format!("{field_name} file is invalid UTF-8: {e}"))
            })
        }
        (None, None) => Err(CoreError::Usage(format!(
            "either --{field_name} or --{field_name}-file is required"
        ))),
        (Some(_), Some(_)) => Err(CoreError::Usage(format!(
            "pass only one of --{field_name} or --{field_name}-file"
        ))),
    }
}

fn read_optional_text_arg(
    inline: Option<String>,
    file: Option<PathBuf>,
    field_name: &str,
) -> CoreResult<Option<String>> {
    match (inline, file) {
        (None, None) => Ok(None),
        other => read_text_arg(other.0, other.1, field_name).map(Some),
    }
}

fn require_vote_value(value: i32) -> CoreResult<i32> {
    if matches!(value, -1..=1) {
        Ok(value)
    } else {
        Err(CoreError::Usage("--value must be 1, -1, or 0".into()))
    }
}

fn build_registry_endpoints(ctx: &RuntimeContext) -> RegistryEndpoints {
    let contact_from_cfg = load_app_config(&ctx.config_path)
        .ok()
        .and_then(|c| c.zenodo.contact_email);
    RegistryEndpoints {
        contact_email: std::env::var("EXACTORY_CONTACT_EMAIL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or(contact_from_cfg),
        crossref_api_key: load_secret_env_first("CROSSREF_API_KEY", &ctx.secrets_path)
            .map(|s| s.expose_secret().to_string()),
        openalex_api_key: load_secret_env_first("OPENALEX_API_KEY", &ctx.secrets_path)
            .map(|s| s.expose_secret().to_string()),
        ..Default::default()
    }
}

fn has_binary_on_path(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| dir.join(binary).is_file())
}

fn push_opt_query(query: &mut Vec<(&'static str, String)>, key: &'static str, val: Option<String>) {
    if let Some(v) = val
        && !v.is_empty()
    {
        query.push((key, v));
    }
}

pub async fn dispatch_command(ctx: &RuntimeContext, command: Option<Command>) -> CoreResult<i32> {
    let Some(cmd) = command else {
        return dispatch_default_invocation(ctx).await;
    };

    match cmd {
        Command::Chat {
            agent,
            provider,
            model,
            thinking,
            approval,
            skill,
        } => {
            let kind = provider
                .as_deref()
                .map(ProviderKind::parse_label)
                .transpose()?;
            let thinking_level = thinking
                .as_deref()
                .map(ThinkingLevel::parse_label)
                .transpose()?;
            let approval_mode = approval
                .as_deref()
                .map(ApprovalMode::parse_label)
                .transpose()?;
            run_interactive_repl(ReplLaunchOptions {
                paths: ctx.storage_paths(),
                history_path: ctx.history_path.clone(),
                state_dir: ctx.state_dir.clone(),
                current_exe: ctx.current_exe.clone(),
                plugin_root: ctx.plugin_root.clone(),
                effective_update_mode: ctx.effective_update_mode,
                agent_override: agent,
                provider_override: kind,
                model_override: model,
                thinking_override: thinking_level,
                approval_override: approval_mode,
                initial_skill: skill,
            })
            .await
            .map_err(|e| CoreError::Validation(e.to_string()))?;
            Ok(EXIT_CODE_OK)
        }
        Command::Ask {
            agent,
            provider,
            model,
            thinking,
            approval,
            skill,
            max_turns,
            prompt,
        } => {
            run_single_prompt(
                ctx,
                SinglePromptRequest {
                    agent_label: agent.as_deref(),
                    provider_label: provider.as_deref(),
                    model: model.as_deref(),
                    thinking_label: thinking.as_deref(),
                    approval_label: approval.as_deref(),
                    skill: skill.as_deref(),
                    max_turns,
                    prompt: &prompt,
                },
            )
            .await
        }
        Command::Setup => dispatch_setup(&ctx.storage_paths()).await,
        Command::Connect {
            target,
            all,
            quick,
            agent,
            timeout,
            json,
        } => {
            dispatch_connect(
                &ctx.storage_paths(),
                target,
                all,
                quick,
                agent,
                timeout,
                json,
            )
            .await
        }
        Command::Config { action } => dispatch_config(&ctx.storage_paths(), action).await,
        Command::Keys { action } => dispatch_keys(&ctx.storage_paths(), action),
        Command::Zenodo { action } => dispatch_zenodo(&ctx.storage_paths(), action).await,
        Command::Skills { action } => dispatch_skills(action),
        Command::GateCheck { command, write } => dispatch_gate_check(&ctx.cwd, command, write),
        Command::Doctor {
            check_auth,
            workspace,
        } => dispatch_doctor(ctx, check_auth, workspace).await,
        Command::Update {
            check,
            version,
            plugin_bin,
            yes,
            json,
            background,
        } => {
            dispatch_update(
                ctx,
                UpdateCommandArgs {
                    check_only: check,
                    version,
                    plugin_bin,
                    assume_yes: yes,
                    as_json: json,
                    background,
                },
            )
            .await
        }
        Command::Check { action } => dispatch_check(ctx, action).await,
        Command::Draft { action } => dispatch_draft(ctx, action).await,
        Command::Cohort { action } => dispatch_cohort(ctx, action).await,
        Command::Derive { action } => dispatch_derive(&ctx.cwd, action),
        Command::Lab { action } => dispatch_lab(ctx, action).await,
        Command::Plugin { action } => crate::run_sync_plugin_command(action),
        Command::Research { workspace, action } => dispatch_research(ctx, workspace, action).await,
        Command::Review { workspace, action } => dispatch_review(ctx, workspace, action).await,
        Command::Math {
            attack_root,
            workspace_root,
            action,
        } => dispatch_math(ctx, attack_root, workspace_root, action).await,
        Command::Problem {
            problem_id: None,
            workspace,
            action: Some(action),
        } => dispatch_problem(ctx, workspace, action).await,
        Command::Problem {
            problem_id: Some(_),
            action: Some(_),
            ..
        } => Err(CoreError::Usage(
            "pass either a remote problem ID or a local problem subcommand, not both".into(),
        )),
        Command::Problem {
            problem_id: None,
            action: None,
            ..
        } => Err(CoreError::Usage(
            "pass a remote problem ID or a local subcommand (run `exactory problem --help`)".into(),
        )),
        other => dispatch_market_command(ctx, other).await,
    }
}

async fn dispatch_default_invocation(ctx: &RuntimeContext) -> CoreResult<i32> {
    if std::io::stdin().is_terminal() {
        run_interactive_repl(ReplLaunchOptions {
            paths: ctx.storage_paths(),
            history_path: ctx.history_path.clone(),
            state_dir: ctx.state_dir.clone(),
            current_exe: ctx.current_exe.clone(),
            plugin_root: ctx.plugin_root.clone(),
            effective_update_mode: ctx.effective_update_mode,
            agent_override: None,
            provider_override: None,
            model_override: None,
            thinking_override: None,
            approval_override: None,
            initial_skill: None,
        })
        .await
        .map_err(|e| CoreError::Validation(e.to_string()))?;
        return Ok(EXIT_CODE_OK);
    }

    let mut piped = String::new();
    std::io::stdin()
        .read_to_string(&mut piped)
        .map_err(|e| CoreError::format_io(Path::new("<stdin>"), e))?;
    let trimmed = piped.trim();
    if trimmed.is_empty() {
        eprintln!(
            "Run `exactory --help` for commands or start `exactory` in an interactive terminal."
        );
        return Ok(EXIT_CODE_OK);
    }
    run_single_prompt(
        ctx,
        SinglePromptRequest {
            agent_label: None,
            provider_label: None,
            model: None,
            thinking_label: None,
            approval_label: None,
            skill: None,
            max_turns: 24,
            prompt: trimmed,
        },
    )
    .await
}

struct SinglePromptRequest<'a> {
    agent_label: Option<&'a str>,
    provider_label: Option<&'a str>,
    model: Option<&'a str>,
    thinking_label: Option<&'a str>,
    approval_label: Option<&'a str>,
    skill: Option<&'a str>,
    max_turns: usize,
    prompt: &'a str,
}

async fn run_single_prompt(ctx: &RuntimeContext, req: SinglePromptRequest<'_>) -> CoreResult<i32> {
    let config = load_app_config(&ctx.config_path)?;
    let kind = req
        .provider_label
        .map(ProviderKind::parse_label)
        .transpose()?;
    let thinking = req
        .thinking_label
        .map(ThinkingLevel::parse_label)
        .transpose()?;
    let approval = req
        .approval_label
        .map(ApprovalMode::parse_label)
        .transpose()?;
    let resolved = resolve_agent_settings(
        &config,
        req.agent_label,
        kind,
        req.model,
        thinking,
        approval,
    );
    let (provider, _, _) = build_provider_from_settings(&resolved, &ctx.secrets_path)
        .map_err(|e| CoreError::AuthMissing(e.to_string()))?;
    let toolbox = WorkspaceToolbox::new(ctx.cwd.clone()).with_approval_mode(resolved.approval_mode);
    let mut session = AgentSession::new(provider, toolbox, req.max_turns);
    if let Some(skill_name) = req.skill {
        session
            .activate_skill(skill_name)
            .map_err(|e| CoreError::Usage(e.to_string()))?;
    }
    let summary = session
        .run_user_turn(req.prompt)
        .await
        .map_err(|e| CoreError::Validation(e.to_string()))?;
    write_stdout_line(&summary.reply_text)?;
    Ok(EXIT_CODE_OK)
}

fn dispatch_skills(action: SkillsCommand) -> CoreResult<i32> {
    match action {
        SkillsCommand::List { json: as_json } => {
            let skills = list_embedded_skills();
            if as_json {
                let items: Vec<Value> = skills
                    .iter()
                    .map(|s| {
                        json!({
                            "name": s.name,
                            "bytes": s.content.len(),
                            "description": extract_skill_description(s),
                        })
                    })
                    .collect();
                print_json(&Value::Array(items))?;
            } else {
                for s in skills {
                    write_stdout_line(&format!(
                        "{:<25} {:>7} B  {}",
                        s.name,
                        s.content.len(),
                        extract_skill_description(s)
                    ))?;
                }
            }
            Ok(EXIT_CODE_OK)
        }
        SkillsCommand::Show { name } => {
            let skill = find_embedded_skill(&name)
                .ok_or_else(|| CoreError::Usage(format!("unknown embedded skill '{name}'")))?;
            write_stdout(skill.content)?;
            Ok(EXIT_CODE_OK)
        }
        SkillsCommand::Constitution { sha256_only } => {
            if sha256_only {
                write_stdout_line(&compute_constitution_sha256())?;
            } else {
                write_stdout(get_constitution_text())?;
            }
            Ok(EXIT_CODE_OK)
        }
    }
}

fn dispatch_gate_check(
    cwd: &Path,
    command: Option<String>,
    write: Option<PathBuf>,
) -> CoreResult<i32> {
    let action = match (command, write) {
        (Some(cmd), None) => ToolAction::RunCommand { command: cmd },
        (None, Some(path)) => ToolAction::WriteFile { path },
        _ => {
            return Err(CoreError::Usage(
                "pass exactly one of --command or --write".into(),
            ));
        }
    };
    let decision = evaluate_pre_tool_gate(cwd, &action);
    let val = serde_json::to_value(&decision).map_err(|e| CoreError::Json(e.to_string()))?;
    print_json(&val)?;
    match decision {
        GateDecision::Allow => Ok(EXIT_CODE_OK),
        GateDecision::Deny { .. } => Ok(EXIT_CODE_ERROR),
    }
}

async fn dispatch_doctor(
    ctx: &RuntimeContext,
    check_auth: bool,
    workspace: Option<PathBuf>,
) -> CoreResult<i32> {
    let ws_dir = workspace.unwrap_or_else(|| ctx.cwd.clone());
    let config = load_app_config(&ctx.config_path).unwrap_or_default();
    let active_defaults = resolve_agent_settings(&config, None, None, None, None, None);
    let zs = load_secret_env_first("ZENODO_SANDBOX_TOKEN", &ctx.secrets_path);
    let zp = load_secret_env_first("ZENODO_TOKEN", &ctx.secrets_path);
    let keys = inspect_lab_keys(
        ctx.env_api_key.as_deref(),
        zs.as_ref().map(SecretString::expose_secret),
        zp.as_ref().map(SecretString::expose_secret),
        &ctx.credentials_path,
    );
    let has_openai = load_secret_env_first("OPENAI_API_KEY", &ctx.secrets_path).is_some();
    let has_anthropic = load_secret_env_first("ANTHROPIC_API_KEY", &ctx.secrets_path).is_some();
    let has_gemini = load_secret_env_first("GEMINI_API_KEY", &ctx.secrets_path).is_some();
    let has_openrouter = load_secret_env_first("OPENROUTER_API_KEY", &ctx.secrets_path).is_some();
    let has_custom = load_secret_env_first("OPENAI_COMPATIBLE_API_KEY", &ctx.secrets_path)
        .is_some()
        || config
            .providers
            .get("custom")
            .and_then(|p| p.base_url.as_ref())
            .is_some();
    let has_claude_cli = has_binary_on_path("claude");
    let has_codex_cli = has_binary_on_path("codex");
    let secret_statuses = list_secret_statuses(&ctx.secrets_path, &ctx.credentials_path, |k| {
        std::env::var(k).ok()
    })
    .unwrap_or_default();
    let legacy_sqlite = is_legacy_sqlite_workspace(&ws_dir);
    let mut model_providers = json!({
        "openai_api_key_set": has_openai,
        "anthropic_api_key_set": has_anthropic,
        "gemini_api_key_set": has_gemini,
        "openrouter_api_key_set": has_openrouter,
        "custom_configured": has_custom,
        "claude_cli_available": has_claude_cli,
        "codex_cli_available": has_codex_cli,
        "auth_checked": check_auth,
        "check_mode": if check_auth { "live_auth_probe" } else { "presence_only" },
    });
    if let Some(map) = model_providers.as_object_mut() {
        if check_auth {
            let checks = probe_model_providers_auth(has_codex_cli, has_claude_cli).await;
            map.insert("auth_checks".into(), checks);
        } else {
            map.insert(
                "note".into(),
                Value::String(
                    "Environment variables, stored vault entries, and CLI binary presence do not verify authentication or quota; rerun with --check-auth for non-secret live checks."
                        .into(),
                ),
            );
        }
    }

    let report = json!({
        "version": CLI_VERSION_STR,
        "runtime": "exactory-rust",
        "constitution_sha256": compute_constitution_sha256(),
        "embedded_skills_count": list_embedded_skills().len(),
        "api_base_url": ctx.base_url.as_str(),
        "config_path": ctx.config_path.display().to_string(),
        "secrets_path": ctx.secrets_path.display().to_string(),
        "active_defaults": active_defaults,
        "whoami": inspect_whoami(ctx.env_api_key.as_deref(), &ctx.credentials_path),
        "credentials": {
            "EXACTORY_API_KEY": keys.get("EXACTORY_API_KEY").is_some_and(|c| c.set),
            "ZENODO_SANDBOX_TOKEN": keys.get("ZENODO_SANDBOX_TOKEN").is_some_and(|c| c.set),
            "ZENODO_TOKEN": keys.get("ZENODO_TOKEN").is_some_and(|c| c.set),
        },
        "credential_sources": secret_statuses,
        "model_providers": model_providers,
        "zenodo": {
            "default_environment": config.zenodo.default_environment,
            "default_creators_count": config.zenodo.default_creators.len(),
            "has_default_license": config.zenodo.default_license.is_some(),
            "has_default_community": config.zenodo.default_community.is_some(),
        },
        "update": {
            "mode": ctx.effective_update_mode.as_str(),
            "executable_path": ctx.current_exe.as_ref().map(|p| p.display().to_string()),
            "shadow_paths": ctx
                .current_exe
                .as_deref()
                .map(|exe| {
                    let path_env = std::env::var_os("PATH");
                    scan_shadow_binaries(exe, path_env.as_deref(), ctx.plugin_root.as_deref())
                })
                .unwrap_or_default(),
        },
        "tools": {
            "git": has_binary_on_path("git"),
            "pdflatex": has_binary_on_path("pdflatex"),
            "latexmk": has_binary_on_path("latexmk"),
        },
        "workspace": {
            "cwd": ws_dir.display().to_string(),
            "has_study_json": ws_dir.join(".exactory/study.json").is_file(),
            "has_draft_json": ws_dir.join(".exactory/draft.json").is_file(),
            "has_store_v2": ws_dir.join(".exactory/store-v2.json").is_file(),
            "is_legacy_v1_sqlite": legacy_sqlite,
        }
    });
    print_json(&report)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_check(ctx: &RuntimeContext, action: CheckCommand) -> CoreResult<i32> {
    let endpoints = build_registry_endpoints(ctx);
    match action {
        CheckCommand::Add {
            doi,
            arxiv_id,
            preprint,
            bib,
            workspace,
            search_pages,
        } => {
            let target = match (doi, arxiv_id) {
                (Some(d), None) => {
                    if preprint {
                        return Err(CoreError::Usage(
                            "--preprint cannot be combined with --doi".into(),
                        ));
                    }
                    AddTarget::Doi(d)
                }
                (None, Some(id)) => AddTarget::Arxiv {
                    id,
                    keep_preprint: preprint,
                },
                _ => {
                    return Err(CoreError::Usage(
                        "pass exactly one of --doi or --arxiv-id".into(),
                    ));
                }
            };
            let resolved_ws = workspace.map(|ws| resolve_path_against(&ctx.cwd, &ws));
            let effective_bib = match (bib, resolved_ws.as_deref()) {
                (Some(path), _) => resolve_path_against(&ctx.cwd, &path),
                (None, Some(ws)) => ws.join("draft/references.bib"),
                (None, None) => resolve_path_against(&ctx.cwd, Path::new("draft/references.bib")),
            };
            let outcome = add_citation(&AddOptions {
                target,
                bib_path: effective_bib.clone(),
                search_pages,
                endpoints,
            })
            .await?;
            write_stdout_line(&format!("{}\n", outcome.bibtex))?;
            write_stdout_line(&format!(
                "Appended '{}' to {}.",
                outcome.key,
                effective_bib.display()
            ))?;
            if let Some(note) = outcome.notice {
                write_stdout_line(&note)?;
            }
            for s in &outcome.searches {
                if !s.complete {
                    write_stdout_line(&format!("Search coverage: {}", json!(s)))?;
                }
            }
            Ok(EXIT_CODE_OK)
        }
        CheckCommand::Lookup {
            bib,
            mut refs_json,
            problem_export,
            main,
            workspace,
            out,
            cache_path,
            search_pages,
        } => {
            let resolved_ws = workspace.map(|ws| resolve_path_against(&ctx.cwd, &ws));
            if let Some(raw_export_dir) = problem_export {
                let export_dir = resolve_path_against(&ctx.cwd, &raw_export_dir);
                if !export_dir.is_dir() {
                    return Err(CoreError::Usage(format!(
                        "problem export directory not found: {}",
                        export_dir.display()
                    )));
                }
                if refs_json.is_none() {
                    refs_json = Some(export_dir.join("citation-refs.json"));
                }
            }
            let effective_out = match out {
                Some(path) => resolve_path_against(&ctx.cwd, &path),
                None => match resolved_ws.as_deref() {
                    Some(ws) => ws.join(".exactory/citation-check.json"),
                    None => {
                        resolve_path_against(&ctx.cwd, Path::new(".exactory/citation-check.json"))
                    }
                },
            };
            let effective_cache = cache_path
                .map(|path| resolve_path_against(&ctx.cwd, &path))
                .or_else(|| {
                    resolved_ws
                        .as_deref()
                        .map(|ws| ws.join(".exactory/citation-cache.json"))
                });
            let source = match (bib, refs_json) {
                (_, Some(rp)) => {
                    if main.is_some() {
                        return Err(CoreError::Usage(
                            "--main cannot be combined with --refs-json or --problem-export".into(),
                        ));
                    }
                    LookupSource::RefsJson {
                        path: resolve_path_against(&ctx.cwd, &rp),
                    }
                }
                (Some(bp), None) => LookupSource::Bib {
                    path: resolve_path_against(&ctx.cwd, &bp),
                    main_rel: main,
                },
                (None, None) => LookupSource::Bib {
                    path: match resolved_ws.as_deref() {
                        Some(ws) => ws.join("draft/references.bib"),
                        None => resolve_path_against(&ctx.cwd, Path::new("draft/references.bib")),
                    },
                    main_rel: main,
                },
            };
            let report = lookup_citations(&LookupOptions {
                source,
                out_path: effective_out.clone(),
                cache_path: effective_cache,
                search_pages,
                endpoints,
            })
            .await?;
            write_stdout_line(&format_lookup_report(&report, &effective_out))?;
            Ok(if report.ok {
                EXIT_CODE_OK
            } else {
                EXIT_CODE_ERROR
            })
        }
        CheckCommand::Gate { workspace } => {
            let root = match workspace {
                Some(p) => resolve_path_against(&ctx.cwd, &p),
                None => find_draft_workspace(&ctx.cwd)?,
            };
            let summary = verify_citation_gate(&root)?;
            write_stdout_line(&format_gate_pass(&summary))?;
            Ok(EXIT_CODE_OK)
        }
    }
}

async fn dispatch_draft(ctx: &RuntimeContext, action: DraftCommand) -> CoreResult<i32> {
    match action {
        DraftCommand::Init {
            dir,
            title,
            category,
            corpus,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on draft init".into(),
                ));
            }
            init_draft_workspace(&dir, &title, &category, &corpus)?;
            let resolved = std::fs::canonicalize(&dir).unwrap_or(dir);
            write_stdout_line(&format!(
                "Created the draft workspace in {}.",
                resolved.display()
            ))?;
            Ok(EXIT_CODE_OK)
        }
        DraftCommand::Deposit(args) => {
            if args.check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on draft deposit".into(),
                ));
            }
            let environment = if args.production {
                ZenodoEnvironment::Production
            } else {
                ZenodoEnvironment::Sandbox
            };
            let token_var = if args.production {
                "ZENODO_TOKEN"
            } else {
                "ZENODO_SANDBOX_TOKEN"
            };
            let app_cfg = load_app_config(&ctx.config_path)?;
            let token_secret = load_secret_env_first(token_var, &ctx.secrets_path).ok_or_else(|| {
                CoreError::Usage(format!(
                    "{token_var} is required for {} Zenodo deposit (set it via `exactory zenodo token set {}` or environment)",
                    environment.as_str(),
                    environment.as_str()
                ))
            })?;
            let zenodo_url_override = match environment {
                ZenodoEnvironment::Production => app_cfg.zenodo.production_api_url.clone(),
                ZenodoEnvironment::Sandbox => app_cfg.zenodo.sandbox_api_url.clone(),
            };
            let creators = if args.creators.is_empty() {
                format_zenodo_creator_names(&app_cfg.zenodo)
            } else {
                args.creators
            };

            if args.production
                && let Err(err) = verify_citation_gate(&ctx.cwd)
            {
                eprintln!("Citation report: {err}");
            }

            let market = ctx.build_market_client()?;
            let outcome = deposit_draft(
                &DepositOptions {
                    workspace: ctx.cwd.clone(),
                    environment,
                    zenodo_api_url_override: zenodo_url_override,
                    should_publish: args.publish,
                    is_new_version: args.new_version,
                    is_publish_confirmed: args.confirm_publish,
                    pdf_path: args.pdf,
                    abstract_file: args.abstract_file,
                    sources_path: args.sources,
                    creators,
                    math_problem_id: args.math_problem,
                    api_base_url: ctx.base_url.as_str().to_string(),
                },
                &token_secret,
                Some(&market),
            )
            .await?;
            for line in outcome.lines {
                write_stdout_line(&line)?;
            }
            print_json(&outcome.json)?;
            Ok(EXIT_CODE_OK)
        }
        DraftCommand::AttachProblem { check } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on draft attach-problem".into(),
                ));
            }
            let token = load_secret_env_first("ZENODO_TOKEN", &ctx.secrets_path)
                .or_else(|| load_secret_env_first("ZENODO_SANDBOX_TOKEN", &ctx.secrets_path));
            let market = ctx.build_market_client()?;
            if let Some(settled) =
                attach_problem_deposit(&ctx.cwd, ctx.base_url.as_str(), token.as_ref(), &market)
                    .await?
            {
                print_json(&settled)?;
            }
            Ok(EXIT_CODE_OK)
        }
        DraftCommand::Package {
            output,
            bundle,
            includes,
            workspace,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on draft package".into(),
                ));
            }
            let ws = resolve_research_root(workspace, &ctx.cwd)?;
            let summary = build_deposit_package(&ws, &output, bundle.as_deref(), &includes)?;
            let val = serde_json::to_value(&summary).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(EXIT_CODE_OK)
        }
    }
}

fn resolve_path_against(base: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn resolve_research_root(explicit: Option<PathBuf>, cwd: &Path) -> CoreResult<PathBuf> {
    match explicit {
        Some(path) => Ok(resolve_path_against(cwd, &path)),
        None => find_research_workspace(cwd),
    }
}

fn read_json_payload_file_in_workspace(workspace: Option<&Path>, path: &Path) -> CoreResult<Value> {
    let bytes = read_non_sealed_cli_file(workspace, path, "JSON payload")?;
    let raw = String::from_utf8(bytes)
        .map_err(|e| CoreError::Validation(format!("JSON file is invalid UTF-8: {e}")))?;
    parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH)
}

fn read_json_payload_file(path: &Path) -> CoreResult<Value> {
    read_json_payload_file_in_workspace(None, path)
}

fn resolve_expected_revision(
    workspace: &Path,
    explicit: Option<u64>,
    create: bool,
) -> CoreResult<u64> {
    if let Some(rev) = explicit {
        return Ok(rev);
    }
    let store = ResearchStore::open(workspace, create)?;
    Ok(store.load_snapshot()?.revision)
}

struct DryRunTempDir {
    path: PathBuf,
}

impl DryRunTempDir {
    fn create(anchor: &Path) -> CoreResult<Self> {
        let raw_base = std::env::temp_dir();
        let base = fs::canonicalize(&raw_base).unwrap_or(raw_base);
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        for attempt in 0..MAX_DRY_RUN_DIR_ATTEMPTS_COUNT {
            let candidate = base.join(format!("exactory-check-{pid}-{nanos}-{attempt}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    ensure_private_dir(&candidate)?;
                    return Ok(Self { path: candidate });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(CoreError::format_io(anchor, err)),
            }
        }
        Err(CoreError::format_io(
            anchor,
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not create unique dry-run workspace directory",
            ),
        ))
    }
}

impl Drop for DryRunTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn mirror_readonly_tree(src: &Path, dst: &Path) -> CoreResult<()> {
    fs::create_dir_all(dst).map_err(|e| CoreError::format_io(dst, e))?;
    let entries = fs::read_dir(src).map_err(|e| CoreError::format_io(src, e))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| CoreError::format_io(src, e))?;
        let src_path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| CoreError::format_io(&src_path, e))?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            mirror_readonly_tree(&src_path, &dst_path)?;
        } else if file_type.is_file() && fs::hard_link(&src_path, &dst_path).is_err() {
            fs::copy(&src_path, &dst_path).map_err(|e| CoreError::format_io(&dst_path, e))?;
        }
    }
    Ok(())
}

fn run_with_dry_run_workspace(
    workspace: &Path,
    operation: &str,
    action_fn: impl FnOnce(&Path) -> CoreResult<Value>,
) -> CoreResult<Value> {
    if is_legacy_sqlite_workspace(workspace) {
        return Err(CoreError::Validation(format!(
            "legacy_v1_sqlite: '{}' contains a legacy SQLite research store",
            workspace.display()
        )));
    }
    let tmp = DryRunTempDir::create(workspace)?;
    let src_store = workspace.join(".exactory/store-v2.json");
    if src_store.is_file() {
        let dst_meta = tmp.path.join(".exactory");
        ensure_private_dir(&dst_meta)?;
        let dst_store = dst_meta.join("store-v2.json");
        fs::copy(&src_store, &dst_store).map_err(|e| CoreError::format_io(&dst_store, e))?;
    }
    for rel_dir in [
        ".exactory/artifacts",
        "context",
        "research/sources/objects",
        "research/sources/sealed",
    ] {
        let src_dir = workspace.join(rel_dir);
        if src_dir.is_dir() {
            mirror_readonly_tree(&src_dir, &tmp.path.join(rel_dir))?;
        }
    }
    let preview = action_fn(&tmp.path)?;
    Ok(json!({
        "valid": true,
        "check_only": true,
        "operation": operation,
        "preview": preview,
    }))
}

fn resolve_mutation_request_id(request_id: Option<&str>, is_check: bool) -> CoreResult<&str> {
    if let Some(id) = request_id {
        Ok(id)
    } else if is_check {
        Ok(CHECK_PLACEHOLDER_REQUEST_ID)
    } else {
        Err(CoreError::Usage("--request-id is required".into()))
    }
}

fn read_optional_payload_object(
    file: Option<&Path>,
    label: &str,
) -> CoreResult<serde_json::Map<String, Value>> {
    let Some(path) = file else {
        return Ok(serde_json::Map::new());
    };
    let payload = read_json_payload_file(path)?;
    payload
        .as_object()
        .cloned()
        .ok_or_else(|| CoreError::Validation(format!("{label} must be a JSON object")))
}

fn resolve_flag_or_file_str(
    cli_value: Option<String>,
    file_obj: &serde_json::Map<String, Value>,
    field: &str,
) -> CoreResult<Option<String>> {
    if cli_value.is_some() {
        return Ok(cli_value);
    }
    match file_obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(CoreError::Validation(format!(
            "field '{field}' must be a string"
        ))),
    }
}

fn execute_json_mutation(
    workspace: &Path,
    operation: &str,
    args: ResearchJsonMutationArgs,
    mutate_fn: impl FnOnce(&Path, Value, u64, &str) -> CoreResult<Value>,
) -> CoreResult<i32> {
    let payload = read_json_payload_file_in_workspace(Some(workspace), &args.file)?;
    let rev = resolve_expected_revision(workspace, args.expected_revision, false)?;
    let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
    let out = if args.check {
        run_with_dry_run_workspace(workspace, operation, |dry_ws| {
            mutate_fn(dry_ws, payload, rev, req_id)
        })?
    } else {
        mutate_fn(workspace, payload, rev, req_id)?
    };
    print_json(&out)?;
    Ok(EXIT_CODE_OK)
}

fn resolve_arxiv_base_and_pace() -> (String, u64) {
    let base = std::env::var("EXACTORY_ARXIV_BASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ARXIV_BASE_URL.to_string());
    let default_pace = if base.contains("127.0.0.1") || base.contains("localhost") {
        0
    } else {
        3000
    };
    let pace_ms = std::env::var("EXACTORY_ARXIV_PACE_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(default_pace);
    (base, pace_ms)
}

async fn dispatch_cohort(ctx: &RuntimeContext, action: CohortCommand) -> CoreResult<i32> {
    match action {
        CohortCommand::Freeze {
            arxiv_id,
            zenodo_id,
            published,
            corpus,
            category,
        } => {
            let count = usize::from(arxiv_id.is_some())
                + usize::from(zenodo_id.is_some())
                + usize::from(published.is_some());
            if count != 1 {
                return Err(CoreError::Validation(
                    "pass exactly one of --published, --arxiv-id, or --zenodo-id".into(),
                ));
            }
            let def = if let Some(pub_date) = published {
                let corp = corpus.ok_or_else(|| {
                    CoreError::Validation("--corpus is required with --published".into())
                })?;
                let cat = category.ok_or_else(|| {
                    CoreError::Validation("--category is required with --published".into())
                })?;
                let (window_start, window_end) = compute_cohort_window(&pub_date)?;
                CohortDefinition {
                    corpus: corp,
                    primary_category: cat,
                    window_start,
                    window_end,
                }
            } else if let Some(aid) = arxiv_id {
                freeze_cohort_from_arxiv(
                    DEFAULT_ARXIV_BASE_URL,
                    &aid,
                    corpus.as_deref(),
                    category.as_deref(),
                )
                .await?
            } else if let Some(zid) = zenodo_id {
                let corp = corpus.ok_or_else(|| {
                    CoreError::Validation("--corpus is required with --zenodo-id".into())
                })?;
                let cat = category.ok_or_else(|| {
                    CoreError::Validation("--category is required with --zenodo-id".into())
                })?;
                freeze_cohort_from_zenodo(DEFAULT_ZENODO_BASE_URL, &zid, &corp, &cat).await?
            } else {
                return Err(CoreError::Validation("missing freeze target".into()));
            };
            let val = serde_json::to_value(&def).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(EXIT_CODE_OK)
        }
        CohortCommand::Collect(args) => {
            let ws = match args.workspace {
                Some(path) => path,
                None => find_research_workspace(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone()),
            };
            let (arxiv_base_url, pace_ms) = resolve_arxiv_base_and_pace();
            let outcome = match (args.definition, args.resume) {
                (Some(def_path), None) => {
                    if args.recheck {
                        return Err(CoreError::Usage(
                            "--recheck can only be used with --resume".into(),
                        ));
                    }
                    let def_val = read_json_payload_file(&def_path)?;
                    let definition: CohortDefinition =
                        serde_json::from_value(def_val).map_err(|e| {
                            CoreError::Validation(format!("invalid cohort definition JSON: {e}"))
                        })?;
                    let expected_revision =
                        resolve_expected_revision(&ws, args.expected_revision, true)?;
                    collect_cohort(
                        &ws,
                        &CollectCohortOptions {
                            definition,
                            request_id: args.request_id,
                            expected_revision,
                            max_requests: args.max_requests,
                            page_size: args.page_size,
                            arxiv_base_url,
                            pace_ms,
                        },
                    )
                    .await?
                }
                (None, Some(collection_id)) => {
                    let expected_revision =
                        resolve_expected_revision(&ws, args.expected_revision, false)?;
                    resume_cohort(
                        &ws,
                        &ResumeCohortOptions {
                            collection_id,
                            request_id: args.request_id,
                            expected_revision,
                            max_requests: args.max_requests,
                            recheck: args.recheck,
                            arxiv_base_url,
                            pace_ms,
                        },
                    )
                    .await?
                }
                _ => {
                    return Err(CoreError::Usage(
                        "pass exactly one of --definition or --resume".into(),
                    ));
                }
            };
            print_json(&outcome)?;
            Ok(EXIT_CODE_OK)
        }
        CohortCommand::Status {
            workspace,
            collection_id,
        } => {
            let ws = resolve_research_root(workspace, &ctx.cwd)?;
            let status = read_collection_status(&ws, collection_id.as_deref())?;
            print_json(&status)?;
            Ok(EXIT_CODE_OK)
        }
    }
}

fn dispatch_derive(cwd: &Path, action: DeriveCommand) -> CoreResult<i32> {
    match action {
        DeriveCommand::Check {
            steps_file,
            samples,
            tolerance,
        } => {
            let report = check_derivation_steps_file(&steps_file, cwd, samples, tolerance)?;
            let val = serde_json::to_value(&report).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(if report.invalid == 0 {
                EXIT_CODE_OK
            } else {
                EXIT_CODE_ERROR
            })
        }
    }
}

async fn dispatch_lab(ctx: &RuntimeContext, action: LabCommand) -> CoreResult<i32> {
    match action {
        LabCommand::Init {
            dir,
            slug,
            preparation_policy,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on lab init".into(),
                ));
            }
            let state = init_study_workspace(&dir, &slug, preparation_policy.as_deref())?;
            let resolved = std::fs::canonicalize(&dir).unwrap_or(dir);
            write_stdout_line(&format!(
                "Initialized study '{}' in {}.",
                state.slug,
                resolved.display()
            ))?;
            write_stdout_line(&format!(
                "Constitution SHA-256: {} (policy: {})",
                state.runtime.constitution_sha256, state.preparation_policy
            ))?;
            Ok(EXIT_CODE_OK)
        }
        LabCommand::Keys => {
            let zs = load_secret_env_first("ZENODO_SANDBOX_TOKEN", &ctx.secrets_path);
            let zp = load_secret_env_first("ZENODO_TOKEN", &ctx.secrets_path);
            let keys = inspect_lab_keys(
                ctx.env_api_key.as_deref(),
                zs.as_ref().map(SecretString::expose_secret),
                zp.as_ref().map(SecretString::expose_secret),
                &ctx.credentials_path,
            );
            let val = serde_json::to_value(&keys).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(EXIT_CODE_OK)
        }
        LabCommand::State { action: sub } => {
            let ws = find_study_workspace(&ctx.cwd)?;
            match sub {
                LabStateCommand::Show => {
                    let state = read_study_state(&ws)?;
                    print_json(&state)?;
                    Ok(EXIT_CODE_OK)
                }
                LabStateCommand::Set {
                    stage,
                    status,
                    autopilot,
                    waiting,
                    loop_target,
                    loop_budget,
                    loop_notes,
                    check,
                } => {
                    let patch = StudyStatePatch {
                        stage,
                        status,
                        autopilot: autopilot.map(|v| matches!(v, OnOff::On)),
                        waiting: waiting.map(|w| if w == "none" { None } else { Some(w) }),
                        loop_target,
                        loop_budget,
                        loop_notes,
                    };
                    let out = update_study_state(&ws, &patch, check)?;
                    print_json(&out)?;
                    Ok(EXIT_CODE_OK)
                }
            }
        }
        LabCommand::Decide {
            decision,
            why,
            stage,
            evidence,
            check,
        } => {
            let ws = find_study_workspace(&ctx.cwd)?;
            let out = append_decision(&ws, &decision, &why, stage.as_deref(), &evidence, check)?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        LabCommand::ColabStatus { max_age } => {
            let dir_opt = std::env::var("EXACTORY_LAB_COLAB_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from);
            let status = check_colab_status(dir_opt.as_deref(), max_age)?;
            let val = serde_json::to_value(&status).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(if status.runner_alive {
                EXIT_CODE_OK
            } else {
                EXIT_CODE_ERROR
            })
        }
        LabCommand::Run(args) => {
            if args.check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on lab run".into(),
                ));
            }
            let ws = resolve_research_root(args.workspace, &ctx.cwd)?;
            let request_id = args.request_id.unwrap_or_else(|| {
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                format!("run-{}-{nanos}", args.admission)
            });
            let summary = run_admitted_experiment(
                &ws,
                &RunExperimentOptions {
                    script: args.script,
                    backend: args.backend,
                    timeout_seconds: args.timeout,
                    seed: args.seed,
                    admission_id: args.admission,
                    expected_revision: args.expected_revision,
                    request_id,
                    stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                },
            )
            .await?;
            print_json(&summary)?;
            Ok(
                if summary.get("ok").and_then(Value::as_bool) == Some(true) {
                    EXIT_CODE_OK
                } else {
                    EXIT_CODE_ERROR
                },
            )
        }
        LabCommand::Probe(args) => {
            if args.check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on lab probe".into(),
                ));
            }
            let ws = resolve_research_root(args.workspace, &ctx.cwd)?;
            let resolved_script = resolve_path_against(&ctx.cwd, &args.script);
            let resolved_inputs = args
                .inputs
                .iter()
                .map(|p| resolve_path_against(&ctx.cwd, p))
                .collect();
            let receipt = run_exploratory_probe(
                &ws,
                &ProbeOptions {
                    id: args.id,
                    question: args.question,
                    script: resolved_script,
                    inputs: resolved_inputs,
                    output_dir: args.output_dir,
                    timeout_seconds: args.timeout,
                    observation: args.observation,
                    cycle_id: args.cycle_id,
                    program_path: args.program_path,
                    read_outputs: args.read_outputs,
                    stream_limit_bytes: DEFAULT_STREAM_LIMIT_BYTES,
                },
            )
            .await?;
            print_json(&receipt)?;
            Ok(EXIT_CODE_OK)
        }
        LabCommand::ColabServe {
            once,
            poll,
            dir,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on lab colab-serve".into(),
                ));
            }
            let sync_root = match dir {
                Some(path) => path,
                None => std::env::var("EXACTORY_LAB_COLAB_DIR")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .ok_or_else(|| {
                        CoreError::Usage("EXACTORY_LAB_COLAB_DIR is not set (or pass --dir)".into())
                    })?,
            };
            let poll_secs = match poll {
                Some(secs) => secs,
                None => std::env::var("EXACTORY_LAB_COLAB_POLL")
                    .ok()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .unwrap_or(DEFAULT_COLAB_POLL_SECS),
            };
            let scan = serve_colab_loop(&sync_root, poll_secs, once).await?;
            let val = serde_json::to_value(&scan).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(EXIT_CODE_OK)
        }
    }
}

async fn dispatch_research(
    ctx: &RuntimeContext,
    workspace: Option<PathBuf>,
    action: ResearchCommand,
) -> CoreResult<i32> {
    if let ResearchCommand::Init { dir, check } = action {
        let root = dir
            .or(workspace)
            .map(|p| resolve_path_against(&ctx.cwd, &p))
            .unwrap_or_else(|| ctx.cwd.clone());
        if check {
            if is_legacy_sqlite_workspace(&root) {
                return Err(CoreError::Validation(format!(
                    "legacy_v1_sqlite: '{}' contains a legacy SQLite research store",
                    root.display()
                )));
            }
            let existing_revision = if root.join(".exactory/store-v2.json").is_file() {
                Some(ResearchStore::open(&root, false)?.load_snapshot()?.revision)
            } else {
                None
            };
            print_json(&json!({
                "valid": true,
                "check_only": true,
                "operation": "research init",
                "workspace": root.display().to_string(),
                "store_exists": existing_revision.is_some(),
                "revision": existing_revision.unwrap_or(0),
            }))?;
            return Ok(EXIT_CODE_OK);
        }
        let store = ResearchStore::open(&root, true)?;
        let snap = store.load_snapshot()?;
        print_json(&json!({
            "workspace": root.display().to_string(),
            "revision": snap.revision,
            "runtime": snap.runtime,
        }))?;
        return Ok(EXIT_CODE_OK);
    }

    if let ResearchCommand::Query(args) = &action
        && args.list_providers
    {
        print_json(&list_live_query_providers())?;
        return Ok(EXIT_CODE_OK);
    }

    if let ResearchCommand::Example { operation, list } = action {
        if list {
            print_json(&json!({ "operations": list_research_cli_examples()? }))?;
            return Ok(EXIT_CODE_OK);
        }
        let op = operation.ok_or_else(|| {
            CoreError::Usage(
                "pass an operation name or --list (for example `exactory research example problem-statement`)"
                    .into(),
            )
        })?;
        let example = lookup_research_cli_example(&op)?.ok_or_else(|| {
            CoreError::Usage(format!(
                "unknown research example operation '{op}' (run `exactory research example --list`)"
            ))
        })?;
        print_json(&example)?;
        return Ok(EXIT_CODE_OK);
    }

    let ws = resolve_research_root(workspace, &ctx.cwd)?;
    match action {
        ResearchCommand::Init { .. } | ResearchCommand::Example { .. } => Ok(EXIT_CODE_OK),
        ResearchCommand::Status { summary } => {
            let full = compute_workspace_status(&ws)?;
            if summary {
                print_json(&json!({
                    "revision": full.get("revision").cloned().unwrap_or(Value::Null),
                    "total_records": full.get("total_records").cloned().unwrap_or(Value::Null),
                    "has_active_bundle": full.get("active_bundle").is_some_and(|v| !v.is_null()),
                }))?;
            } else {
                print_json(&full)?;
            }
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Next { summary } => {
            let full = compute_next_action(&ws)?;
            if summary {
                print_json(&json!({
                    "action": full.get("action").cloned().unwrap_or(Value::Null),
                    "reason": full.get("reason").cloned().unwrap_or(Value::Null),
                }))?;
            } else {
                print_json(&full)?;
            }
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Foundation { profile } => {
            let report = compute_foundation_report(&ws, &profile)?;
            print_json(&report)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Gate { action: gate_name } => {
            let report = evaluate_research_gate(&ws, &gate_name)?;
            print_json(&report)?;
            Ok(
                if report.get("ready").and_then(Value::as_bool) == Some(true) {
                    EXIT_CODE_OK
                } else {
                    EXIT_CODE_ERROR
                },
            )
        }
        ResearchCommand::RecordCheck => {
            let report = check_store_records(&ws)?;
            print_json(&report)?;
            Ok(
                if report.get("ready").and_then(Value::as_bool) == Some(true) {
                    EXIT_CODE_OK
                } else {
                    EXIT_CODE_ERROR
                },
            )
        }
        ResearchCommand::PopulationQuery {
            mut terms,
            extra_terms,
            limit,
            cursor,
        } => {
            terms.extend(extra_terms);
            print_json(&query_population(&ws, &terms, limit, cursor)?)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Acquire {
            provider,
            identifier,
            request_id,
            expected_revision,
        } => {
            let rev = resolve_expected_revision(&ws, expected_revision, true)?;
            let endpoints = build_registry_endpoints(ctx);
            let out =
                acquire_work(&ws, &provider, &identifier, &request_id, rev, &endpoints).await?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Query(boxed_args) => {
            let ResearchQueryArgs {
                provider,
                list_providers,
                endpoint,
                q,
                title,
                author,
                r#abstract,
                sponsor,
                identifier,
                tool,
                msc,
                limit,
                cursor,
                id,
                question,
                request_id,
                expected_revision,
                check,
            } = *boxed_args;
            if list_providers {
                print_json(&list_live_query_providers())?;
                return Ok(EXIT_CODE_OK);
            }
            let provider = provider.ok_or_else(|| {
                CoreError::Usage("--provider is required unless --list-providers is set".into())
            })?;
            let endpoint = endpoint.unwrap_or_else(|| {
                exactory_core::sources::default_live_query_endpoint(&provider).to_string()
            });
            let rev = match expected_revision {
                Some(rev) => rev,
                None => match ResearchStore::open(&ws, false) {
                    Ok(store) => store.load_snapshot()?.revision,
                    Err(err)
                        if matches!(
                            &err,
                            CoreError::Validation(msg) if msg.starts_with("store_missing:")
                        ) && !ws.join(".exactory/store-v2.json").is_file() =>
                    {
                        0
                    }
                    Err(err) => return Err(err),
                },
            };
            let request_id = request_id.unwrap_or_else(|| {
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                format!("query-{provider}-{nanos}")
            });
            let search_id = id.unwrap_or_else(|| request_id.clone());
            let question = question.unwrap_or_else(|| {
                let mut filters = Vec::new();
                for (label, value) in [
                    ("q", q.as_deref()),
                    ("title", title.as_deref()),
                    ("author", author.as_deref()),
                    ("abstract", r#abstract.as_deref()),
                    ("sponsor", sponsor.as_deref()),
                    ("identifier", identifier.as_deref()),
                    ("tool", tool.as_deref()),
                    ("msc", msc.as_deref()),
                ] {
                    if let Some(trimmed) = value.map(str::trim).filter(|s| !s.is_empty()) {
                        filters.push(format!("{label}={trimmed}"));
                    }
                }
                if filters.is_empty() {
                    format!("Live {provider} {endpoint} query")
                } else {
                    format!("Live {provider} {endpoint} query: {}", filters.join(", "))
                }
            });
            let req = LiveQueryRequest {
                provider,
                endpoint,
                q,
                title,
                author,
                r#abstract,
                sponsor,
                identifier,
                tool,
                msc,
                limit,
                cursor,
                search_id,
                question,
                base_url_override: None,
                pace_ms_override: None,
            };
            if check {
                print_json(&preview_live_source_query(&ws, &req, rev)?)?;
                return Ok(EXIT_CODE_OK);
            }
            let out = execute_live_source_query(&ws, req, rev, &request_id).await?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::ImportFulltext(args) => {
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let origin = FulltextOrigin {
                saved_by: args.saved_by,
                obtained_from: args.obtained_from,
                obtained_at: args.obtained_at,
                statement: args.statement,
            };
            let resolved_file = resolve_path_against(&ctx.cwd, &args.file);
            let out = import_fulltext_file_with_options(
                &ws,
                &args.identifier,
                &resolved_file,
                &origin,
                req_id,
                rev,
                FulltextImportOptions {
                    check_only: args.check,
                    ocr: args.ocr,
                    visual_inspection_required: args.visual_inspection_required,
                },
            )?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Search(args) => {
            execute_json_mutation(&ws, "research search", args, record_literature_search)
        }
        ResearchCommand::Read(args) => {
            execute_json_mutation(&ws, "research read", args, record_reading)
        }
        ResearchCommand::ReadBatch(args) => {
            execute_json_mutation(&ws, "research read-batch", args, record_reading_batch)
        }
        ResearchCommand::RequireFulltext(args) => {
            execute_json_mutation(&ws, "research require-fulltext", args, require_fulltext)
        }
        ResearchCommand::Availability(args) => {
            execute_json_mutation(&ws, "research availability", args, record_availability)
        }
        ResearchCommand::DeferSource(args) => {
            execute_json_mutation(&ws, "research defer-source", args, defer_source)
        }
        ResearchCommand::ResumeSource(args) => {
            execute_json_mutation(&ws, "research resume-source", args, resume_source)
        }
        ResearchCommand::Artifact {
            id,
            file,
            media_type,
            request_id,
            expected_revision,
            check,
        } => {
            let rev = resolve_expected_revision(&ws, expected_revision, false)?;
            let req_id = resolve_mutation_request_id(request_id.as_deref(), check)?;
            let resolved_file = resolve_path_against(&ctx.cwd, &file);
            print_json(&record_local_artifact_with_options(
                &ws,
                &id,
                &resolved_file,
                &media_type,
                rev,
                req_id,
                check,
            )?)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::Intent(args) => {
            execute_json_mutation(&ws, "research intent", args, record_study_intent)
        }
        ResearchCommand::Target(args) => {
            execute_json_mutation(&ws, "research target", args, record_study_target)
        }
        ResearchCommand::GrandChallenge(args) => execute_json_mutation(
            &ws,
            "research grand-challenge",
            args,
            record_grand_challenge,
        ),
        ResearchCommand::Standards(args) => {
            execute_json_mutation(&ws, "research standards", args, record_standards)
        }
        ResearchCommand::Rationale(args) => {
            execute_json_mutation(&ws, "research rationale", args, record_rationale)
        }
        ResearchCommand::Innovation(args) => {
            execute_json_mutation(&ws, "research innovation", args, record_innovation)
        }
        ResearchCommand::Context(args) => {
            execute_json_mutation(&ws, "research context", args, record_context)
        }
        ResearchCommand::Depth(args) => {
            execute_json_mutation(&ws, "research depth", args, record_depth_plan)
        }
        ResearchCommand::Strategy(args) => {
            execute_json_mutation(&ws, "research strategy", args, record_strategy_dossier)
        }
        ResearchCommand::WorkItem(args) => {
            execute_json_mutation(&ws, "research work-item", args, record_work_item)
        }
        ResearchCommand::ResearchLead(args) => {
            execute_json_mutation(&ws, "research research-lead", args, record_research_lead)
        }
        ResearchCommand::ResearchDecision(args) => execute_json_mutation(
            &ws,
            "research research-decision",
            args,
            record_research_decision,
        ),
        ResearchCommand::SourceImpact(args) => {
            execute_json_mutation(&ws, "research source-impact", args, record_source_impact)
        }
        ResearchCommand::Result(args) => {
            execute_json_mutation(&ws, "research result", args, record_execution_result)
        }
        ResearchCommand::Assess(args) => {
            execute_json_mutation(&ws, "research assess", args, record_cycle_assessment)
        }
        ResearchCommand::Manuscript(args) => {
            execute_json_mutation(&ws, "research manuscript", args, record_manuscript)
        }
        ResearchCommand::ManuscriptReview(args) => {
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let payload = read_json_payload_file(&args.file)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let out = record_manuscript_review(&ws, payload, rev, req_id, args.check)?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::ManuscriptPrediction(args) => execute_json_mutation(
            &ws,
            "research manuscript-prediction",
            args,
            record_manuscript_prediction,
        ),
        ResearchCommand::ContributionAnalysis(args) => execute_json_mutation(
            &ws,
            "research contribution-analysis",
            args,
            record_contribution_analysis,
        ),
        ResearchCommand::PublicationScope(args) => execute_json_mutation(
            &ws,
            "research publication-scope",
            args,
            record_publication_scope,
        ),
        ResearchCommand::SelectPublicationScope(args) => execute_json_mutation(
            &ws,
            "research select-publication-scope",
            args,
            select_publication_scope,
        ),
        ResearchCommand::ScopedReview(args) => {
            execute_json_mutation(&ws, "research scoped-review", args, record_scoped_review)
        }
        ResearchCommand::Budget(args) => {
            execute_json_mutation(&ws, "research budget", args, record_resource_budget)
        }
        ResearchCommand::GateOverride(args) => {
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let payload = read_json_payload_file(&args.file)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let out = record_gate_override(&ws, payload, rev, req_id, args.check)?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::GateAutoPass(args) => {
            execute_json_mutation(&ws, "research gate-auto-pass", args, record_gate_auto_pass)
        }
        ResearchCommand::Cycle(args) => {
            execute_json_mutation(&ws, "research cycle", args, record_cycle)
        }
        ResearchCommand::CyclePlan(args) => {
            execute_json_mutation(&ws, "research cycle-plan", args, record_cycle_plan)
        }
        ResearchCommand::Admit(args) => {
            execute_json_mutation(&ws, "research admit", args, record_execution_admission)
        }
        ResearchCommand::BindRun(args) => {
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let payload = read_json_payload_file(&args.file)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let binding = parse_run_binding_request(payload)?;
            let out = bind_experiment_run_request(&ws, &binding, rev, req_id, args.check)?;
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ResearchCommand::ReconcileRun(args) => {
            if args.check {
                let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
                let payload = read_json_payload_file(&args.file)?;
                let req_id = resolve_mutation_request_id(args.request_id.as_deref(), true)?;
                let out = preview_reconcile_experiment_run(&ws, payload, rev, req_id)?;
                print_json(&out)?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "research reconcile-run",
                    args,
                    reconcile_experiment_run,
                )
            }
        }
        ResearchCommand::Checkpoint(args) => {
            execute_json_mutation(&ws, "research checkpoint", args, record_checkpoint)
        }
        ResearchCommand::Bundle(args) => {
            execute_json_mutation(&ws, "research bundle", args, record_publication_bundle)
        }
        ResearchCommand::SelectBundle(args) => {
            execute_json_mutation(&ws, "research select-bundle", args, record_bundle_selection)
        }
        ResearchCommand::CheckClaims { file } => {
            let payload = read_json_payload_file(&file)?;
            let report = check_claims_currency(&ws, &payload)?;
            print_json(&report)?;
            Ok(
                if report.get("all_current").and_then(Value::as_bool) == Some(true) {
                    EXIT_CODE_OK
                } else {
                    EXIT_CODE_ERROR
                },
            )
        }
        ResearchCommand::Export => {
            print_json(&render_output_views(&ws)?)?;
            Ok(EXIT_CODE_OK)
        }
    }
}

fn resolve_live_review_route_provider(
    workspace: &Path,
    route_id: &str,
    requested_provider: Option<&str>,
    requested_model: Option<&str>,
    vault_path: Option<&Path>,
) -> CoreResult<Box<dyn exactory_agent::provider::ModelProvider>> {
    let snap = ResearchStore::open(workspace, false)?.load_snapshot()?;
    let route = snap
        .get_record("review_route", route_id)
        .ok_or_else(|| CoreError::Validation(format!("unknown review_route '{route_id}'")))?;
    let adapter = route
        .get("adapter")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            CoreError::Validation(format!("review_route '{route_id}' is missing 'adapter'"))
        })?;
    let route_model = route.get("model").and_then(Value::as_str);
    let route_endpoint = route.get("endpoint").and_then(Value::as_str);
    let configuration = match route.get("configuration") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => Some(map),
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "review_route '{route_id}' field 'configuration' must be a JSON object"
            )));
        }
    };
    let thinking_level = match configuration.and_then(|cfg| cfg.get("thinking_level")) {
        None | Some(Value::Null) => ThinkingLevel::Off,
        Some(Value::String(raw)) => ThinkingLevel::parse_label(raw)?,
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "review_route '{route_id}' field 'configuration.thinking_level' must be a string"
            )));
        }
    };
    let binary_path = match configuration.and_then(|cfg| cfg.get("binary_path")) {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(CoreError::Validation(format!(
                    "review_route '{route_id}' field 'configuration.binary_path' must not be empty"
                )));
            }
            Some(Path::new(trimmed))
        }
        Some(_) => {
            return Err(CoreError::Validation(format!(
                "review_route '{route_id}' field 'configuration.binary_path' must be a string"
            )));
        }
    };
    let kind = requested_provider
        .map(|raw| resolve_requested_provider_for_route(adapter, raw))
        .transpose()
        .map_err(|err| match err {
            exactory_agent::AgentError::InvalidResponse(msg) => CoreError::Validation(msg),
            other => CoreError::Usage(other.to_string()),
        })?;
    build_provider_for_route(RouteBuildRequest {
        adapter_id: adapter,
        route_model,
        route_endpoint,
        thinking_level,
        binary_path,
        vault_path,
        requested_kind: kind,
        model_override: requested_model,
    })
    .map_err(|err| match err {
        exactory_agent::AgentError::InvalidResponse(msg) => CoreError::Validation(msg),
        other => CoreError::AuthMissing(other.to_string()),
    })
}

async fn dispatch_review(
    ctx: &RuntimeContext,
    workspace: Option<PathBuf>,
    action: ReviewCommand,
) -> CoreResult<i32> {
    let ws = resolve_research_root(workspace, &ctx.cwd)?;
    match action {
        ReviewCommand::Budget {
            file,
            max_calls,
            unlimited,
            reason,
            request_id,
            expected_revision,
            check,
        } => {
            if file.is_none() && max_calls.is_none() && !unlimited && reason.is_none() {
                let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
                print_json(&compute_budget_usage(&snap))?;
                return Ok(EXIT_CODE_OK);
            }
            let file_obj = read_optional_payload_object(file.as_deref(), "review budget payload")?;
            let file_max_calls = match file_obj.get("max_calls") {
                None | Some(Value::Null) => None,
                Some(val) => Some(val.as_u64().ok_or_else(|| {
                    CoreError::Validation(
                        "field 'max_calls' must be a non-negative integer or null".into(),
                    )
                })?),
            };
            let file_unlimited = match file_obj.get("unlimited") {
                None | Some(Value::Null) => false,
                Some(val) => val.as_bool().ok_or_else(|| {
                    CoreError::Validation("field 'unlimited' must be a boolean".into())
                })?,
            };
            let effective_reason = resolve_flag_or_file_str(reason, &file_obj, "reason")?
                .ok_or_else(|| {
                    CoreError::Usage("--reason is required when updating review budget".into())
                })?;
            let req_id =
                resolve_mutation_request_id(request_id.as_deref(), check).map_err(|_| {
                    CoreError::Usage("--request-id is required when updating review budget".into())
                })?;
            let rev = resolve_expected_revision(&ws, expected_revision, false)?;
            let limit = if unlimited {
                None
            } else if max_calls.is_some() {
                max_calls
            } else if file_unlimited {
                None
            } else {
                file_max_calls
            };
            let out = if check {
                run_with_dry_run_workspace(&ws, "review budget", |dry_ws| {
                    set_review_budget(dry_ws, limit, &effective_reason, rev, req_id)
                })?
            } else {
                set_review_budget(&ws, limit, &effective_reason, rev, req_id)?
            };
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::Route {
            mutation,
            thinking_level,
            binary_path,
        } => {
            let binary_path_str = binary_path
                .map(|path| {
                    path.into_os_string().into_string().map_err(|_| {
                        CoreError::Validation("binary-path must be valid UTF-8".into())
                    })
                })
                .transpose()?;
            execute_json_mutation(
                &ws,
                "review route",
                mutation,
                |target_ws, mut payload, rev, req_id| {
                    if (thinking_level.is_some() || binary_path_str.is_some())
                        && let Some(root_obj) = payload.as_object_mut()
                        && let Some(config_obj) = root_obj
                            .entry("configuration")
                            .or_insert_with(|| Value::Object(serde_json::Map::new()))
                            .as_object_mut()
                    {
                        if let Some(level) = thinking_level {
                            config_obj.insert("thinking_level".into(), Value::String(level));
                        }
                        if let Some(path) = binary_path_str {
                            config_obj.insert("binary_path".into(), Value::String(path));
                        }
                    }
                    register_review_route(target_ws, payload, rev, req_id)
                },
            )
        }
        ReviewCommand::Probe(args) => {
            if args.check && args.execute {
                return Err(CoreError::Validation(
                    "check_unsupported: --check cannot be combined with --execute on review probe"
                        .into(),
                ));
            }
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let out = if args.execute {
                let file_obj =
                    read_optional_payload_object(args.file.as_deref(), "review probe payload")?;
                let route_id = resolve_flag_or_file_str(args.route_id, &file_obj, "route_id")?
                    .ok_or_else(|| {
                        CoreError::Usage("--route-id is required with --execute".into())
                    })?;
                let probe_id = resolve_flag_or_file_str(args.id, &file_obj, "id")?
                    .ok_or_else(|| CoreError::Usage("--id is required with --execute".into()))?;
                let requested_provider =
                    resolve_flag_or_file_str(args.provider, &file_obj, "provider")?;
                let requested_model = resolve_flag_or_file_str(args.model, &file_obj, "model")?;
                let provider = resolve_live_review_route_provider(
                    &ws,
                    &route_id,
                    requested_provider.as_deref(),
                    requested_model.as_deref(),
                    Some(&ctx.secrets_path),
                )?;
                probe_review_route_live(&ws, provider.as_ref(), &route_id, &probe_id, rev, req_id)
                    .await
                    .map_err(|e| CoreError::Validation(e.to_string()))?
            } else {
                let file = args
                    .file
                    .ok_or_else(|| CoreError::Usage("pass --file <PATH> or --execute".into()))?;
                let payload = read_json_payload_file(&file)?;
                if args.check {
                    run_with_dry_run_workspace(&ws, "review probe", |dry_ws| {
                        record_imported_route_probe(dry_ws, payload, rev, req_id)
                    })?
                } else {
                    record_imported_route_probe(&ws, payload, rev, req_id)?
                }
            };
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::RouteAssess { route_id } => {
            let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
            print_json(&assess_route_state(&snap, &route_id)?)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::StrategyPacket {
            dossier_id,
            role,
            reviewer_id,
            context_file,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on review strategy-packet".into(),
                ));
            }
            let context = match context_file {
                Some(path) => read_json_payload_file(&path)?,
                None => json!({}),
            };
            let pkt =
                build_strategy_packet(&ws, dossier_id.as_deref(), &role, &reviewer_id, context)?;
            print_json(&pkt)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::Assignment(args) => {
            execute_json_mutation(&ws, "review assignment", args, create_review_assignment)
        }
        ReviewCommand::Run(args) => {
            if args.check && args.execute {
                return Err(CoreError::Validation(
                    "check_unsupported: --check cannot be combined with --execute on review run"
                        .into(),
                ));
            }
            let rev = resolve_expected_revision(&ws, args.expected_revision, false)?;
            let req_id = resolve_mutation_request_id(args.request_id.as_deref(), args.check)?;
            let out = if args.execute {
                let file_obj =
                    read_optional_payload_object(args.file.as_deref(), "review run payload")?;
                let asg_id =
                    resolve_flag_or_file_str(args.assignment_id, &file_obj, "assignment_id")?
                        .ok_or_else(|| {
                            CoreError::Usage("--assignment-id is required with --execute".into())
                        })?;
                let inv_id = resolve_flag_or_file_str(args.id, &file_obj, "id")?
                    .ok_or_else(|| CoreError::Usage("--id is required with --execute".into()))?;
                let requested_provider =
                    resolve_flag_or_file_str(args.provider, &file_obj, "provider")?;
                let requested_model = resolve_flag_or_file_str(args.model, &file_obj, "model")?;
                let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
                let asg = snap
                    .get_record("review_assignment", &asg_id)
                    .ok_or_else(|| {
                        CoreError::Validation(format!("unknown review_assignment '{asg_id}'"))
                    })?;
                let route_id = asg
                    .get("route_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| {
                        CoreError::Validation(format!(
                            "review_assignment '{asg_id}' is missing 'route_id'"
                        ))
                    })?;
                let provider = resolve_live_review_route_provider(
                    &ws,
                    route_id,
                    requested_provider.as_deref(),
                    requested_model.as_deref(),
                    Some(&ctx.secrets_path),
                )?;
                run_review_assignment_live(&ws, provider.as_ref(), &asg_id, &inv_id, rev, req_id)
                    .await
                    .map_err(|e| CoreError::Validation(e.to_string()))?
            } else {
                let file = args
                    .file
                    .ok_or_else(|| CoreError::Usage("pass --file <PATH> or --execute".into()))?;
                let payload = read_json_payload_file(&file)?;
                if args.check {
                    run_with_dry_run_workspace(&ws, "review run", |dry_ws| {
                        record_imported_review_run(dry_ws, payload, rev, req_id)
                    })?
                } else {
                    record_imported_review_run(&ws, payload, rev, req_id)?
                }
            };
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::Attempt(args) => {
            execute_json_mutation(&ws, "review attempt", args, record_imported_review_attempt)
        }
        ReviewCommand::Refusal(args) => {
            execute_json_mutation(&ws, "review refusal", args, record_output_refusal)
        }
        ReviewCommand::OutputCorrection(args) => execute_json_mutation(
            &ws,
            "review output-correction",
            args,
            record_imported_output_correction,
        ),
        ReviewCommand::Context(args) => {
            execute_json_mutation(&ws, "review context", args, record_review_context_event)
        }
        ReviewCommand::ValueReview(args) => {
            execute_json_mutation(&ws, "review value-review", args, record_value_review)
        }
        ReviewCommand::Adjudication(args) => {
            execute_json_mutation(&ws, "review adjudication", args, record_review_adjudication)
        }
        ReviewCommand::State { assignment_id } => {
            let snap = ResearchStore::open(&ws, false)?.load_snapshot()?;
            print_json(&assess_assignment_state(&snap, &assignment_id)?)?;
            Ok(EXIT_CODE_OK)
        }
        ReviewCommand::Stop {
            file,
            request_id,
            expected_revision,
            check,
        } => execute_json_mutation(
            &ws,
            "review stop",
            ResearchJsonMutationArgs {
                file,
                request_id,
                expected_revision,
                check,
            },
            request_or_release_review_stop,
        ),
        ReviewCommand::Series {
            assignment_id,
            check,
        } => {
            if check {
                return Err(CoreError::Validation(
                    "check_unsupported: --check is not supported on review series".into(),
                ));
            }
            let (code, doc) = evaluate_review_series(&ws, &assignment_id)?;
            print_json(&doc)?;
            Ok(code)
        }
    }
}

async fn dispatch_problem(
    ctx: &RuntimeContext,
    workspace: Option<PathBuf>,
    action: ProblemCommand,
) -> CoreResult<i32> {
    if let ProblemCommand::Init {
        dir,
        file,
        request_id,
        expected_revision,
        check,
    } = action
    {
        let payload = read_json_payload_file(&file)?;
        let root = dir
            .or(workspace)
            .map(|p| resolve_path_against(&ctx.cwd, &p))
            .unwrap_or_else(|| ctx.cwd.clone());
        let req_id = resolve_mutation_request_id(request_id.as_deref(), check)?;
        if check {
            let out = run_with_dry_run_workspace(&root, "problem init", |dry_ws| {
                let rev = if let Some(explicit) = expected_revision {
                    explicit
                } else if dry_ws.join(".exactory/store-v2.json").is_file() {
                    ResearchStore::open(dry_ws, false)?
                        .load_snapshot()?
                        .revision
                } else {
                    0
                };
                init_problem_workspace(dry_ws, payload, rev, req_id)
            })?;
            print_json(&out)?;
            return Ok(EXIT_CODE_OK);
        }
        // Do not eagerly create .exactory/store-v2.json before init_problem_workspace validates payload (P2-5).
        let rev = if let Some(explicit) = expected_revision {
            explicit
        } else if root.join(".exactory/store-v2.json").is_file() {
            ResearchStore::open(&root, false)?.load_snapshot()?.revision
        } else {
            0
        };
        print_json(&init_problem_workspace(&root, payload, rev, req_id)?)?;
        return Ok(EXIT_CODE_OK);
    }

    if let ProblemCommand::StageClaimLinks {
        export_dir,
        links_file,
        out,
        verify_remote_raw,
    } = action
    {
        let receipt = stage_claim_links(
            &export_dir,
            &links_file,
            out.as_deref(),
            verify_remote_raw,
            None,
        )
        .await?;
        print_json(&receipt)?;
        return Ok(EXIT_CODE_OK);
    }

    if let ProblemCommand::Admission { dir } = action {
        let ws = resolve_research_root(dir.or(workspace), &ctx.cwd)?;
        print_json(&exactory_core::problem::project_problem_admission(&ws)?)?;
        return Ok(EXIT_CODE_OK);
    }

    if let ProblemCommand::CashoutExport { dir, json: compact } = action {
        let ws = resolve_research_root(dir.or(workspace), &ctx.cwd)?;
        let bundle = exactory_core::problem_lean_cashout::export_problem_cashout_bundle(&ws)?;
        if compact {
            write_stdout_line(
                &exactory_core::lean_cashout::encode_lean_cashout_bundle_canonical(&bundle)?,
            )?;
        } else {
            let val = serde_json::to_value(&bundle).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
        }
        return Ok(EXIT_CODE_OK);
    }

    let ws = resolve_research_root(workspace, &ctx.cwd)?;
    match action {
        ProblemCommand::Init { .. }
        | ProblemCommand::StageClaimLinks { .. }
        | ProblemCommand::Admission { .. }
        | ProblemCommand::CashoutExport { .. } => Ok(EXIT_CODE_OK),
        ProblemCommand::Cashout(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(
                    &exactory_core::problem_lean_cashout::preview_problem_lean_cashout(
                        &ws, &payload,
                    )?,
                )?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "problem cashout",
                    args,
                    exactory_core::problem_lean_cashout::record_problem_lean_cashout,
                )
            }
        }
        ProblemCommand::LeanFirstAudit(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(
                    &exactory_core::problem_lean_cashout::preview_problem_lean_first_audit(
                        &ws, &payload,
                    )?,
                )?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "problem lean-first-audit",
                    args,
                    exactory_core::problem_lean_cashout::record_problem_lean_first_audit,
                )
            }
        }
        ProblemCommand::Lineage(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(&exactory_core::problem::preview_problem_lineage(
                    &ws, &payload,
                )?)?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "problem lineage",
                    args,
                    exactory_core::problem::record_problem_lineage,
                )
            }
        }
        ProblemCommand::ClaimCorrection(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(&exactory_core::problem::preview_problem_claim_correction(
                    &ws, &payload,
                )?)?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "problem claim-correction",
                    args,
                    exactory_core::problem::record_problem_claim_correction,
                )
            }
        }
        ProblemCommand::Area(args) => {
            execute_json_mutation(&ws, "problem area", args, add_problem_area)
        }
        ProblemCommand::Forming(args) => {
            execute_json_mutation(&ws, "problem forming", args, record_forming_call)
        }
        ProblemCommand::FormOutcome(args) => {
            execute_json_mutation(&ws, "problem form-outcome", args, record_form_outcome)
        }
        ProblemCommand::Candidate(args) => {
            execute_json_mutation(&ws, "problem candidate", args, record_problem_candidate)
        }
        ProblemCommand::CandidateTransfer(args) => execute_json_mutation(
            &ws,
            "problem candidate-transfer",
            args,
            record_problem_candidate_transfer,
        ),
        ProblemCommand::Slate(args) => {
            execute_json_mutation(&ws, "problem slate", args, record_problem_slate)
        }
        ProblemCommand::ObjectionsCarry(args) => execute_json_mutation(
            &ws,
            "problem objections-carry",
            args,
            carry_problem_objections,
        ),
        ProblemCommand::Statement(args) => {
            execute_json_mutation(&ws, "problem statement", args, record_problem_statement)
        }
        ProblemCommand::Attempt(args) => {
            execute_json_mutation(&ws, "problem attempt", args, record_problem_attempt)
        }
        ProblemCommand::Openness {
            assignment_id,
            file,
            request_id,
            expected_revision,
            check,
        } => {
            let file_obj = read_optional_payload_object(file.as_deref(), "problem openness file")?;
            let assignment_id = resolve_flag_or_file_str(assignment_id, &file_obj, "assignment_id")?
                .ok_or_else(|| {
                    CoreError::Usage(
                        "problem openness requires --assignment-id or --file with a non-empty 'assignment_id'"
                            .into(),
                    )
                })?;
            let rev = resolve_expected_revision(&ws, expected_revision, false)?;
            let req_id = resolve_mutation_request_id(request_id.as_deref(), check)?;
            let out = if check {
                run_with_dry_run_workspace(&ws, "problem openness", |dry_ws| {
                    record_problem_openness(dry_ws, &assignment_id, rev, req_id)
                })?
            } else {
                record_problem_openness(&ws, &assignment_id, rev, req_id)?
            };
            print_json(&out)?;
            Ok(EXIT_CODE_OK)
        }
        ProblemCommand::OpennessExport {
            spec,
            destination,
            accept_gaps,
            preview,
        } => {
            let (spec_val, accept_gaps) = match spec {
                Some(path) => (read_json_payload_file(&path)?, accept_gaps),
                None => (
                    json!({
                        "minimum": {
                            "schema_version": 3,
                            "domain_profiles": ["mathematics"],
                            "searches": []
                        }
                    }),
                    true,
                ),
            };
            print_json(&export_openness_packet_with_options(
                &ws,
                spec_val,
                destination.as_deref(),
                accept_gaps,
                preview,
            )?)?;
            Ok(EXIT_CODE_OK)
        }
        ProblemCommand::Value(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(&preview_problem_value(&ws, &payload)?)?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(&ws, "problem value", args, record_problem_value)
            }
        }
        ProblemCommand::Assessment(args) => {
            execute_json_mutation(&ws, "problem assessment", args, record_problem_assessment)
        }
        ProblemCommand::Decision(args) => {
            execute_json_mutation(&ws, "problem decision", args, record_problem_decision)
        }
        ProblemCommand::Posted(args) => {
            execute_json_mutation(&ws, "problem posted", args, record_problem_posted)
        }
        ProblemCommand::PostExternal(args) => {
            if args.check {
                let payload = read_json_payload_file(&args.file)?;
                print_json(&preview_problem_post_external(&ws, &payload)?)?;
                Ok(EXIT_CODE_OK)
            } else {
                execute_json_mutation(
                    &ws,
                    "problem post-external",
                    args,
                    record_problem_post_external,
                )
            }
        }
        ProblemCommand::PostFact(args) => {
            execute_json_mutation(&ws, "problem post-fact", args, record_problem_post_fact)
        }
        ProblemCommand::Report(args) => {
            execute_json_mutation(&ws, "problem report", args, record_problem_report)
        }
        ProblemCommand::SearchStep(args) => {
            execute_json_mutation(&ws, "problem search-step", args, record_problem_search_step)
        }
        ProblemCommand::CitationMetadata(args) => execute_json_mutation(
            &ws,
            "problem citation-metadata",
            args,
            record_problem_citation_metadata,
        ),
        ProblemCommand::Readiness => {
            let report = assess_problem_post_readiness(&ws)?;
            print_json(&report)?;
            Ok(
                if report.get("ready").and_then(Value::as_bool) == Some(true) {
                    EXIT_CODE_OK
                } else {
                    EXIT_CODE_ERROR
                },
            )
        }
        ProblemCommand::Export { destination, kind } => {
            print_json(&export_problem_bundle_with_kind(
                &ws,
                destination.as_deref(),
                &kind,
            )?)?;
            Ok(EXIT_CODE_OK)
        }
    }
}

fn refuse_math_check(check: bool, subcommand: &str) -> CoreResult<()> {
    if check {
        Err(CoreError::Validation(format!(
            "check_unsupported: --check is not supported on math {subcommand}"
        )))
    } else {
        Ok(())
    }
}

fn resolve_math_roots(
    cwd: &Path,
    workspace_root: Option<&Path>,
    attack_root: &Path,
) -> (Option<PathBuf>, PathBuf) {
    let workspace = workspace_root.map(|ws| resolve_path_against(cwd, ws));
    let root = resolve_path_against(workspace.as_deref().unwrap_or(cwd), attack_root);
    (workspace, root)
}

fn collect_audit_pairs(values: &[String]) -> Vec<(String, String)> {
    // Clap enforces exactly two values per occurrence before flattening them.
    let (pairs, _) = values.as_chunks::<2>();
    pairs.iter().cloned().map(Into::into).collect()
}

fn expand_audit_temp_path(path: PathBuf) -> PathBuf {
    // macOS spells the system temp directory /var/folders/... in TMPDIR.
    // Expand only that fixed prefix lexically. Canonicalizing a caller's path
    // would hide symlinks from the descriptor-relative reader.
    if cfg!(target_os = "macos")
        && let Some(text) = path.to_str()
        && text.starts_with("/var/folders/")
    {
        return PathBuf::from(format!("/private{text}"));
    }
    path
}

pub(crate) fn dispatch_math_audit(
    attack_root: &Path,
    workspace_root: Option<&Path>,
    args: MathAuditArgs,
) -> CoreResult<i32> {
    let request = NativeAuditRequest {
        slugs: args.slugs,
        markdown_files: args.markdown_files,
        source_pairs: collect_audit_pairs(&args.source),
        expected_digests: collect_audit_pairs(&args.expect),
    };
    let cwd = std::env::current_dir().map_err(|e| CoreError::format_io(Path::new("."), e))?;
    let (workspace, root) = resolve_math_roots(&cwd, workspace_root, attack_root);
    let workspace = expand_audit_temp_path(workspace.unwrap_or(cwd));
    let root = expand_audit_temp_path(root);
    // The core validates every slug and expected digest as Usage before opening the workspace.
    let report = audit_native_attacks(&workspace, &root, &request)?;
    let passed = report.ok && report.complete;
    if args.human {
        write_stdout(&format_native_audit_human(&report))?;
    } else {
        let value = serde_json::to_value(report).map_err(|e| CoreError::Json(e.to_string()))?;
        if args.json {
            write_stdout_line(&encode_canonical_json(&value)?)?;
        } else {
            print_json(&value)?;
        }
    }
    Ok(if passed {
        EXIT_CODE_OK
    } else {
        EXIT_CODE_ERROR
    })
}

async fn dispatch_math(
    ctx: &RuntimeContext,
    attack_root: PathBuf,
    workspace_root: Option<PathBuf>,
    action: MathCommand,
) -> CoreResult<i32> {
    let (resolved_workspace, root) =
        resolve_math_roots(&ctx.cwd, workspace_root.as_deref(), &attack_root);
    match action {
        MathCommand::Init {
            slug,
            parent,
            check,
        } => {
            refuse_math_check(check, "init")?;
            print_json(&init_attack(&root, &slug, parent.as_deref())?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::CheckProblem { slug } => {
            print_json(&check_problem(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Plan { slug, check } => {
            refuse_math_check(check, "plan")?;
            print_json(&plan_attack(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Rank { slug, check } => {
            refuse_math_check(check, "rank")?;
            print_json(&rank_attack(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Budget { slug } => {
            print_json(&compute_attack_budget(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Stall { slug, check } => {
            refuse_math_check(check, "stall")?;
            print_json(&stall_attack(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Finish { slug, check } => {
            refuse_math_check(check, "finish")?;
            print_json(&finish_attack(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Status { slug } => {
            print_json(&compute_attack_status(&root, &slug)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Audit { args } => {
            dispatch_math_audit(&attack_root, workspace_root.as_deref(), args)
        }
        MathCommand::CashoutExport {
            slug,
            json: compact,
        } => {
            let bundle = exactory_core::math_search::cashout_export::export_math_cashout_bundle(
                &root, &slug,
            )?;
            if compact {
                write_stdout_line(
                    &exactory_core::lean_cashout::encode_lean_cashout_bundle_canonical(&bundle)?,
                )?;
            } else {
                let val =
                    serde_json::to_value(&bundle).map_err(|e| CoreError::Json(e.to_string()))?;
                print_json(&val)?;
            }
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Fail {
            slug,
            strategy,
            check,
        } => {
            refuse_math_check(check, "fail")?;
            print_json(&mark_strategy_failed(&root, &slug, &strategy)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::CheckUnit { slug, unit, check } => {
            refuse_math_check(check, "check-unit")?;
            print_json(&check_attack_unit(&root, &slug, unit)?)?;
            Ok(EXIT_CODE_OK)
        }
        MathCommand::Journal { action: sub } => match sub {
            MathJournalCommand::Add {
                slug,
                move_json,
                problem_before,
                check,
            } => {
                refuse_math_check(check, "journal add")?;
                let parsed = parse_strict_json(&move_json, DEFAULT_JSON_MAX_DEPTH)?;
                let before = problem_before.map(|path| resolve_path_against(&ctx.cwd, &path));
                print_json(&add_journal_move_with_problem_before(
                    &root,
                    &slug,
                    parsed,
                    before.as_deref(),
                )?)?;
                Ok(EXIT_CODE_OK)
            }
        },
        MathCommand::Task { action: sub } => match sub {
            MathTaskCommand::Add { slug, text, check } => {
                refuse_math_check(check, "task add")?;
                print_json(&manage_attack_task(
                    &root,
                    &slug,
                    TaskAction::Add(text.join(" ")),
                )?)?;
                Ok(EXIT_CODE_OK)
            }
            MathTaskCommand::Done { slug, id, check } => {
                refuse_math_check(check, "task done")?;
                print_json(&manage_attack_task(&root, &slug, TaskAction::Done(id))?)?;
                Ok(EXIT_CODE_OK)
            }
            MathTaskCommand::List { slug } => {
                print_json(&manage_attack_task(&root, &slug, TaskAction::List)?)?;
                Ok(EXIT_CODE_OK)
            }
        },
        MathCommand::Verify { action: sub } => {
            if let MathVerifyCommand::LeanDeclaration {
                slug,
                step_dir,
                module,
                declaration,
                check,
            } = sub
            {
                refuse_math_check(check, "verify lean-declaration")?;
                let res = exactory_core::math_search::lean_declaration::verify_lean_declaration(
                    &root,
                    &slug,
                    &step_dir,
                    &module,
                    &declaration,
                )
                .await?;
                print_json(&res)?;
                return Ok(EXIT_CODE_OK);
            }
            let (slug, step_dir, kind, label, check) = match sub {
                MathVerifyCommand::Lean {
                    slug,
                    step_dir,
                    check,
                } => (slug, step_dir, StepVerifyKind::Lean, "verify lean", check),
                MathVerifyCommand::Certificate {
                    slug,
                    step_dir,
                    check,
                } => (
                    slug,
                    step_dir,
                    StepVerifyKind::Certificate,
                    "verify certificate",
                    check,
                ),
                MathVerifyCommand::LeanDeclaration { .. } => {
                    return Err(CoreError::Validation(
                        "unexpected lean-declaration dispatch branch".into(),
                    ));
                }
            };
            refuse_math_check(check, label)?;
            let res = verify_attack_step(&root, &slug, &step_dir, kind).await?;
            print_json(&res)?;
            Ok(
                if res.get("status").and_then(Value::as_str) == Some("fail") {
                    EXIT_CODE_ERROR
                } else {
                    EXIT_CODE_OK
                },
            )
        }
        MathCommand::Search {
            command,
            target,
            spec,
            expected_revision,
            request_id,
            json: compact,
            check,
        } => {
            validate_search_arguments(
                &command,
                target.as_deref(),
                spec.is_some(),
                check,
                expected_revision,
                request_id.as_deref(),
            )?;
            if command == "help" {
                print_json(&format_search_command_help(target.as_deref())?)?;
                return Ok(EXIT_CODE_OK);
            }
            let spec_val = match spec {
                Some(path) => read_json_payload_file(&resolve_path_against(&ctx.cwd, &path))?,
                None => json!({}),
            };
            let out = execute_search_command(
                &root,
                &SearchCommandRequest {
                    command: &command,
                    target: target.as_deref(),
                    spec: spec_val,
                    workspace_root: resolved_workspace.as_deref(),
                    expected_revision,
                    request_id: request_id.as_deref(),
                    is_check: check,
                },
            )?;
            if compact {
                write_stdout_line(&encode_canonical_json(&out)?)?;
            } else {
                print_json(&out)?;
            }
            Ok(EXIT_CODE_OK)
        }
        MathCommand::SkillDir => crate::run_math_skill_dir(),
    }
}

async fn dispatch_market_command(ctx: &RuntimeContext, cmd: Command) -> CoreResult<i32> {
    let client = ctx.build_market_client()?;
    match cmd {
        Command::Signup {
            email,
            password_stdin,
        } => dispatch_signup(&ctx.storage_paths(), email, password_stdin).await,
        Command::Login {
            email,
            code,
            password,
            password_stdin,
            label,
        } => {
            dispatch_login(
                &ctx.storage_paths(),
                email,
                code,
                password,
                password_stdin,
                label,
            )
            .await
        }
        Command::Logout => {
            let removed = remove_credentials(&ctx.credentials_path)?;
            eprintln!(
                "Revoke issued keys at {}/keys if no longer needed.",
                ctx.base_url.as_str()
            );
            print_json(&json!({ "removed": removed }))?;
            Ok(EXIT_CODE_OK)
        }
        Command::Whoami => {
            let status = inspect_whoami(ctx.env_api_key.as_deref(), &ctx.credentials_path);
            let val = serde_json::to_value(&status).map_err(|e| CoreError::Json(e.to_string()))?;
            print_json(&val)?;
            Ok(EXIT_CODE_OK)
        }
        Command::OpenSignup => {
            let url = format!("{}/signup", ctx.base_url.as_str());
            let opened = open::that_detached(&url).is_ok();
            print_json(&json!({ "url": url, "opened": opened }))?;
            Ok(EXIT_CODE_OK)
        }
        Command::Submit(args) => dispatch_submit(ctx, &client, *args).await,
        Command::Status { verification_id } => {
            let p = build_api_path(&["verifications", &verification_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Tasks(args) => {
            let mut query = vec![("limit", args.limit.to_string())];
            push_opt_query(&mut query, "cursor", args.cursor);
            push_opt_query(&mut query, "q", args.query);
            push_opt_query(&mut query, "sort", args.sort.map(|s| s.as_str().into()));
            push_opt_query(&mut query, "source", args.source);
            push_opt_query(&mut query, "category", args.category);
            push_opt_query(&mut query, "publishedFrom", args.published_from);
            push_opt_query(&mut query, "publishedTo", args.published_to);
            let resp = client
                .send_request(Method::GET, "/api/v1/tasks", &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Task { identifier } => {
            let norm = normalize_paper_identifier(&identifier);
            let p = format!("/api/v1/tasks/{}", encode_identifier_path(&norm)?);
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Paper { identifier } => {
            let norm = normalize_paper_identifier(&identifier);
            let p = format!("/api/v1/papers/{}", encode_identifier_path(&norm)?);
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Verify { identifier, file } => {
            let raw = String::from_utf8(read_non_sealed_cli_file(None, &file, "verdict file")?)
                .map_err(|e| {
                    CoreError::Validation(format!("verdict file is invalid UTF-8: {e}"))
                })?;
            let verdict = parse_strict_json(&raw, DEFAULT_JSON_MAX_DEPTH)?;
            let pred = verdict
                .get("prediction")
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    CoreError::Validation("verdict file must include a 'prediction' object".into())
                })?;
            if !pred.contains_key("percentile") {
                return Err(CoreError::Validation(
                    "verdict prediction must include 'percentile'".into(),
                ));
            }
            let norm = normalize_paper_identifier(&identifier);
            let task_path = format!("/api/v1/tasks/{}", encode_identifier_path(&norm)?);
            let task_resp = client
                .send_request(Method::GET, &task_path, &[], None, true)
                .await?;
            let viewer_id = task_resp
                .body
                .get("viewerVerdictId")
                .and_then(Value::as_str)
                .map(str::to_lowercase);
            let supersedes_id = verdict
                .get("supersedesVerdictId")
                .and_then(Value::as_str)
                .map(str::to_lowercase);
            if viewer_id != supersedes_id {
                return Err(CoreError::Validation(
                    "verdict supersedesVerdictId does not match task viewerVerdictId".into(),
                ));
            }
            let vid = task_resp
                .body
                .get("verificationId")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CoreError::Validation("task response missing verificationId".into())
                })?;
            let post_path = build_api_path(&["verifications", vid, "verdicts"])?;
            let resp = client
                .send_request(Method::POST, &post_path, &[], Some(&verdict), true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Reconcile { intent_id, .. } => Err(CoreError::Validation(format!(
            "cannot reconcile v1 SQLite intent '{intent_id}' in exactory-rust; finish active v1 workspaces with Python exactory-client exactory--v0.94.2"
        ))),
        Command::Vote { verdict_id, value } => {
            dispatch_vote(&client, "verdicts", &verdict_id, value).await
        }
        Command::Challenges(args) => {
            let mut query = vec![("limit", args.limit.to_string())];
            push_opt_query(&mut query, "status", args.status.map(|s| s.as_str().into()));
            push_opt_query(&mut query, "field", args.field);
            push_opt_query(&mut query, "parentId", args.parent_id);
            push_opt_query(
                &mut query,
                "paperDoi",
                args.paper_doi.map(|d| normalize_paper_identifier(&d)),
            );
            push_opt_query(&mut query, "sort", args.sort.map(|s| s.as_str().into()));
            push_opt_query(&mut query, "cursor", args.cursor);
            let resp = client
                .send_request(Method::GET, "/api/v1/grand-challenges", &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Challenge { challenge_id } => {
            let p = build_api_path(&["grand-challenges", &challenge_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::PostChallenge(args) => dispatch_post_challenge(&client, *args).await,
        Command::VoteChallenge {
            challenge_id,
            value,
        } => dispatch_vote(&client, "grand-challenges", &challenge_id, value).await,
        Command::SolveChallenge {
            challenge_id,
            note,
            reopen,
        } => {
            let body = if reopen {
                json!({ "status": "open" })
            } else if let Some(n) = note {
                let checked = validate_utf16_bounds("note", &n, 10, 5000, false)?;
                json!({ "status": "solved", "resolutionNote": checked })
            } else {
                return Err(CoreError::Usage("pass either --note or --reopen".into()));
            };
            let p = build_api_path(&["grand-challenges", &challenge_id])?;
            let resp = client
                .send_request(Method::PATCH, &p, &[], Some(&body), true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::ReportChallenge { challenge_id, note } => {
            dispatch_report(&client, "grand_challenge", &challenge_id, note).await
        }
        Command::Me => {
            let resp = client
                .send_request(Method::GET, "/api/v1/me", &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Problems(args) => {
            let mut query = vec![("limit", args.limit.to_string())];
            push_opt_query(&mut query, "cursor", args.cursor);
            if let Some(q) = args.query
                && !q.is_empty()
            {
                validate_plain_text("query", &q)?;
                query.push(("q", q));
            }
            push_opt_query(&mut query, "status", args.status.map(|s| s.as_str().into()));
            push_opt_query(&mut query, "area", args.area);
            push_opt_query(&mut query, "sort", args.sort.map(|s| s.as_str().into()));
            for (flag, name) in [
                (args.has_formal_statement, "hasFormalStatement"),
                (args.has_proof, "hasProof"),
                (args.has_passing_lean_check, "hasPassingLeanCheck"),
                (args.posted_by_orcid_holder, "postedByOrcidHolder"),
                (args.upvoted_by_orcid_holder, "upvotedByOrcidHolder"),
            ] {
                if flag {
                    query.push((name, "true".into()));
                }
            }
            let resp = client
                .send_request(Method::GET, "/api/v1/math-problems", &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Problem {
            problem_id: Some(problem_id),
            action: None,
            ..
        } => {
            let p = build_api_path(&["math-problems", &problem_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::ProblemHistory {
            problem_id,
            cursor,
            limit,
        } => {
            let mut query = vec![("limit", limit.to_string())];
            push_opt_query(&mut query, "cursor", cursor);
            let p = build_api_path(&["math-problems", &problem_id, "status-events"])?;
            let resp = client
                .send_request(Method::GET, &p, &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::PostProblem(args) => dispatch_post_problem(&client, *args).await,
        Command::VerifyProblem(args) => dispatch_verify_problem(&client, args).await,
        Command::VoteProblem { problem_id, value } => {
            dispatch_vote(&client, "math-problems", &problem_id, value).await
        }
        Command::ReportMath {
            subject_kind,
            subject_id,
            note,
        } => dispatch_report(&client, subject_kind.as_str(), &subject_id, note).await,
        Command::AddFormalStatement(args) => dispatch_add_formal_statement(&client, *args).await,
        Command::DeclareStatus {
            problem_id,
            status,
            resolving_proof,
            note,
            note_file,
        } => {
            match (status, &resolving_proof) {
                (DeclaredProblemStatus::Open, Some(_)) => {
                    return Err(CoreError::Usage(
                        "--resolving-proof is not allowed when --status is open".into(),
                    ));
                }
                (DeclaredProblemStatus::Proved | DeclaredProblemStatus::Disproved, None) => {
                    return Err(CoreError::Usage(
                        "--resolving-proof is required when declaring proved or disproved".into(),
                    ));
                }
                _ => {}
            }
            let note_raw = read_text_arg(note, note_file, "note")?;
            let note_clean = validate_plain_text_bounds("note", &note_raw, 1, 5000, true)?;
            let mut body = json!({ "status": status.as_str(), "note": note_clean });
            if let (Some(pid), Some(obj)) = (resolving_proof, body.as_object_mut()) {
                obj.insert("resolvingProofId".into(), Value::String(pid));
            }
            let p = build_api_path(&["math-problems", &problem_id])?;
            let resp = client
                .send_request(Method::PATCH, &p, &[], Some(&body), true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::LinkProblemPaper {
            problem_id,
            identifier,
        } => {
            let resp = client
                .post_problem_link(&problem_id, "papers", &json!({ "identifier": identifier }))
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::LinkProblemGithub {
            problem_id,
            url,
            label,
            proof,
        } => {
            let checked_url = if proof {
                validate_pinned_github_proof_url(&url)?
            } else {
                validate_posted_github_url("url", &url)?
            };
            let checked_label = validate_plain_text_bounds("label", &label, 1, 100, true)?;
            let resp = client
                .post_problem_link(
                    &problem_id,
                    "github-links",
                    &json!({ "url": checked_url, "label": checked_label }),
                )
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::PostProof(args) => dispatch_post_proof(&client, *args).await,
        Command::Proofs {
            problem_id,
            cursor,
            limit,
        } => {
            let mut query = Vec::new();
            if let Some(l) = limit {
                query.push(("limit", l.to_string()));
            }
            push_opt_query(&mut query, "cursor", cursor);
            let p = build_api_path(&["math-problems", &problem_id, "proofs"])?;
            let resp = client
                .send_request(Method::GET, &p, &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Proof { proof_id } => {
            let p = build_api_path(&["math-proofs", &proof_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::PostLeanCheck(args) => dispatch_post_lean_check(&client, *args).await,
        Command::LeanChecks {
            proof_id,
            cursor,
            limit,
        } => {
            let mut query = Vec::new();
            if let Some(l) = limit {
                query.push(("limit", l.to_string()));
            }
            push_opt_query(&mut query, "cursor", cursor);
            let p = build_api_path(&["math-proofs", &proof_id, "lean-checks"])?;
            let resp = client
                .send_request(Method::GET, &p, &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::LeanCheck { check_id } => {
            let p = build_api_path(&["math-lean-checks", &check_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::PostDiscussion {
            problem_id,
            body,
            body_file,
            reply_to,
        } => {
            let raw = read_text_arg(body, body_file, "body")?;
            let clean = validate_plain_text_bounds("body", &raw, 1, 10_000, true)?;
            let mut payload = json!({ "body": clean });
            if let (Some(rt), Some(obj)) = (reply_to, payload.as_object_mut()) {
                obj.insert("replyToPostId".into(), Value::String(rt));
            }
            let p = build_api_path(&["math-problems", &problem_id, "posts"])?;
            let resp = client
                .send_request(Method::POST, &p, &[], Some(&payload), true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Discussion {
            problem_id,
            by_orcid_holders,
            cursor,
            limit,
        } => {
            let mut query = Vec::new();
            if by_orcid_holders {
                query.push(("byOrcidHolders", "true".into()));
            }
            if let Some(l) = limit {
                query.push(("limit", l.to_string()));
            }
            push_opt_query(&mut query, "cursor", cursor);
            let p = build_api_path(&["math-problems", &problem_id, "posts"])?;
            let resp = client
                .send_request(Method::GET, &p, &query, None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::DiscussionPost { post_id } => {
            let p = build_api_path(&["math-posts", &post_id])?;
            let resp = client
                .send_request(Method::GET, &p, &[], None, true)
                .await?;
            print_json(&resp.body)?;
            Ok(EXIT_CODE_OK)
        }
        Command::Chat { .. }
        | Command::Ask { .. }
        | Command::Setup
        | Command::Connect { .. }
        | Command::Config { .. }
        | Command::Keys { .. }
        | Command::Zenodo { .. }
        | Command::Skills { .. }
        | Command::GateCheck { .. }
        | Command::Doctor { .. }
        | Command::Update { .. }
        | Command::Check { .. }
        | Command::Draft { .. }
        | Command::Cohort { .. }
        | Command::Derive { .. }
        | Command::Lab { .. }
        | Command::Plugin { .. }
        | Command::Research { .. }
        | Command::Review { .. }
        | Command::Math { .. }
        | Command::Problem { .. } => Ok(EXIT_CODE_OK),
    }
}

async fn dispatch_submit(
    ctx: &RuntimeContext,
    client: &MarketClient,
    args: SubmitArgs,
) -> CoreResult<i32> {
    let id_count = usize::from(args.arxiv_id.is_some())
        + usize::from(args.doi.is_some())
        + usize::from(args.url.is_some());
    if id_count != 1 {
        return Err(CoreError::Usage(
            "pass exactly one of --arxiv-id, --doi, or --url".into(),
        ));
    }
    if args.challenges.len() > 3 || args.math_problems.len() > 3 {
        return Err(CoreError::Usage(
            "at most 3 --challenge and 3 --math-problem values are allowed".into(),
        ));
    }
    if let Ok(draft_root) = find_draft_workspace(&ctx.cwd)
        && let Err(err) = verify_citation_gate(&draft_root)
    {
        eprintln!("Citation report: {err}");
    }

    let mut payload = serde_json::Map::new();
    if let Some(a) = args.arxiv_id {
        payload.insert("arxivId".into(), Value::String(a));
    } else if let Some(d) = args.doi {
        payload.insert("doi".into(), Value::String(d));
    } else if let Some(u) = args.url {
        payload.insert("url".into(), Value::String(u));
    }
    if !args.challenges.is_empty() {
        payload.insert("grandChallengeIds".into(), json!(args.challenges));
    }
    if !args.math_problems.is_empty() {
        payload.insert("mathProblemIds".into(), json!(args.math_problems));
    }

    let resp = client
        .send_request(
            Method::POST,
            "/api/v1/verifications",
            &[],
            Some(&Value::Object(payload)),
            true,
        )
        .await?;
    if resp.status == 200 {
        eprintln!("Note: duplicate open verification returned (HTTP 200).");
    }
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_vote(
    client: &MarketClient,
    collection: &str,
    id: &str,
    value: i32,
) -> CoreResult<i32> {
    let checked = require_vote_value(value)?;
    let p = build_api_path(&[collection, id, "vote"])?;
    let resp = if checked == 0 {
        client
            .send_request(Method::DELETE, &p, &[], None, true)
            .await?
    } else {
        client
            .send_request(
                Method::PUT,
                &p,
                &[],
                Some(&json!({ "value": checked })),
                true,
            )
            .await?
    };
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_report(
    client: &MarketClient,
    subject_kind: &str,
    subject_id: &str,
    note: Option<String>,
) -> CoreResult<i32> {
    let mut payload = json!({ "subjectKind": subject_kind, "subjectId": subject_id });
    if let (Some(n), Some(obj)) = (note, payload.as_object_mut()) {
        let checked = validate_plain_text_bounds("note", &n, 1, 1000, true)?;
        obj.insert("note".into(), Value::String(checked));
    }
    let resp = client
        .send_request(Method::POST, "/api/v1/reports", &[], Some(&payload), true)
        .await?;
    if resp.status == 200 {
        eprintln!("Note: existing report returned (HTTP 200).");
    }
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_post_challenge(
    client: &MarketClient,
    args: PostChallengeArgs,
) -> CoreResult<i32> {
    if args.paper_dois.len() > 20 {
        return Err(CoreError::Usage(
            "at most 20 --paper-doi entries are allowed".into(),
        ));
    }
    let title = validate_utf16_bounds("title", &args.title, 8, 200, true)?;
    let field = validate_utf16_bounds("field", &args.field, 2, 100, true)?;
    let ps = validate_utf16_bounds(
        "problemStatement",
        &read_text_arg(
            args.problem_statement,
            args.problem_statement_file,
            "problem-statement",
        )?,
        200,
        20_000,
        true,
    )?;
    let cs = validate_utf16_bounds(
        "currentState",
        &read_text_arg(args.current_state, args.current_state_file, "current-state")?,
        100,
        10_000,
        true,
    )?;
    let rc = validate_utf16_bounds(
        "resolutionCriteria",
        &read_text_arg(
            args.resolution_criteria,
            args.resolution_criteria_file,
            "resolution-criteria",
        )?,
        50,
        5000,
        true,
    )?;
    let citations_raw = String::from_utf8(read_non_sealed_cli_file(
        None,
        &args.citations_file,
        "citations file",
    )?)
    .map_err(|e| CoreError::Validation(format!("citations file is invalid UTF-8: {e}")))?;
    let citations = parse_citations_json(&citations_raw)?;

    let mut payload = json!({
        "title": title,
        "field": field,
        "problemStatement": ps,
        "currentState": cs,
        "resolutionCriteria": rc,
        "citations": citations,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(pid) = args.parent_id {
            obj.insert("parentId".into(), Value::String(pid));
        }
        if !args.paper_dois.is_empty() {
            let normalized: Vec<String> = args
                .paper_dois
                .iter()
                .map(|d| normalize_paper_identifier(d))
                .collect();
            obj.insert("paperDois".into(), json!(normalized));
        }
    }
    let resp = client
        .send_request(
            Method::POST,
            "/api/v1/grand-challenges",
            &[],
            Some(&payload),
            true,
        )
        .await?;
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_post_problem(client: &MarketClient, args: PostProblemArgs) -> CoreResult<i32> {
    if args.papers.len() > 10 {
        return Err(CoreError::Usage(
            "at most 10 --paper values are allowed".into(),
        ));
    }
    if let Some(bad) = args
        .papers
        .iter()
        .find(|paper| !is_supported_math_paper_identifier(paper))
    {
        return Err(CoreError::Usage(format!(
            "--paper '{bad}' is not supported: the server links only arxiv identifiers (for example 2401.12345v1, arxiv:2401.12345, https://arxiv.org/abs/2401.12345) and zenodo DOIs or record URLs (10.5281/zenodo.N, https://zenodo.org/records/N). Put journal DOIs in --citations-file. No request was sent."
        )));
    }
    if !args.github_links.len().is_multiple_of(2)
        || !args.proof_github_links.len().is_multiple_of(2)
        || args
            .github_links
            .len()
            .saturating_add(args.proof_github_links.len())
            > MAX_PROBLEM_GITHUB_LINK_ARGS_COUNT
    {
        return Err(CoreError::Usage(
            "at most 10 combined --github-link and --proof-github-link URL LABEL pairs are allowed"
                .into(),
        ));
    }

    let title = validate_plain_text_bounds("title", &args.title, 8, 200, true)?;
    let area = validate_math_area(&args.area)?;
    let stmt_raw = read_text_arg(args.statement, args.statement_file, "statement")?;
    let (statement, statement_details) = split_math_statement(&stmt_raw)?;
    let motivation = validate_plain_text_bounds(
        "motivation",
        &read_text_arg(args.motivation, args.motivation_file, "motivation")?,
        100,
        10_000,
        true,
    )?;
    let current_state = validate_plain_text_bounds(
        "currentState",
        &read_text_arg(args.current_state, args.current_state_file, "current-state")?,
        100,
        10_000,
        true,
    )?;
    let resolution_criteria = validate_plain_text_bounds(
        "resolutionCriteria",
        &read_text_arg(
            args.resolution_criteria,
            args.resolution_criteria_file,
            "resolution-criteria",
        )?,
        50,
        5000,
        true,
    )?;
    let changes_opt = match read_optional_text_arg(
        args.changes_if_resolved,
        args.changes_if_resolved_file,
        "changes-if-resolved",
    )? {
        Some(raw) => Some(validate_plain_text_bounds(
            "changesIfResolved",
            &raw,
            100,
            5000,
            true,
        )?),
        None => None,
    };
    let citations_raw = String::from_utf8(read_non_sealed_cli_file(
        None,
        &args.citations_file,
        "citations file",
    )?)
    .map_err(|e| CoreError::Validation(format!("citations file is invalid UTF-8: {e}")))?;
    let citations = parse_citations_json(&citations_raw)?;

    let mut github_links = Vec::new();
    for pair in args.github_links.as_chunks::<2>().0 {
        let url = validate_posted_github_url("github-link url", &pair[0])?;
        let label = validate_plain_text_bounds("github-link label", &pair[1], 1, 100, true)?;
        github_links.push(json!({ "url": url, "label": label }));
    }
    for pair in args.proof_github_links.as_chunks::<2>().0 {
        let url = validate_pinned_github_proof_url(&pair[0])?;
        let label = validate_plain_text_bounds("proof-github-link label", &pair[1], 1, 100, true)?;
        github_links.push(json!({ "url": url, "label": label }));
    }
    if let Some(claim_links_path) = &args.claim_links {
        verify_claim_links_against_github_links(claim_links_path, &github_links)?;
    }

    let mut payload = json!({
        "title": title,
        "area": area,
        "statement": statement,
        "motivation": motivation,
        "currentState": current_state,
        "resolutionCriteria": resolution_criteria,
        "citations": citations,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(details) = statement_details {
            obj.insert("statementDetails".into(), Value::String(details));
        }
        if let Some(changes) = changes_opt {
            obj.insert("changesIfResolved".into(), Value::String(changes));
        }
        if !args.papers.is_empty() {
            obj.insert("paperIdentifiers".into(), json!(args.papers));
        }
        if !github_links.is_empty() {
            obj.insert("githubLinks".into(), Value::Array(github_links));
        }
    }

    if args.preflight_only {
        print_json(&run_math_problem_preflight_only(client, &payload).await?)?;
        return Ok(EXIT_CODE_OK);
    }
    let outcome =
        post_math_problem_with_receipt(client, &payload, args.receipt_file.as_deref()).await?;
    print_json(&outcome.creation_response)?;
    if !outcome.css_warnings.is_empty() {
        eprintln!("{}", outcome.css_warnings.join("\n"));
    }
    if let Some(msg) = outcome.error_message {
        eprintln!("{msg}");
    }
    Ok(outcome.exit_code)
}

async fn dispatch_verify_problem(
    client: &MarketClient,
    args: VerifyProblemArgs,
) -> CoreResult<i32> {
    let origin = format_origin(client.base_url().as_str())?;
    let (path, mut receipt) = load_math_receipt_for_verify(
        &args.receipt_file,
        &origin,
        &args.problem_id,
        args.bind_public_id,
    )?;
    let outcome = verify_math_receipt(client, &path, &mut receipt).await?;
    if !outcome.css_warnings.is_empty() {
        eprintln!("{}", outcome.css_warnings.join("\n"));
    }
    if !outcome.errors.is_empty() {
        return Err(CoreError::Validation(format!(
            "{}\n{}",
            outcome.errors.join("\n"),
            format_retry_advice(&outcome.public_id, &outcome.receipt_path, false)
        )));
    }
    print_json(&json!({
        "id": outcome.public_id,
        "verification": outcome.verification,
    }))?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_add_formal_statement(
    client: &MarketClient,
    args: AddFormalStatementArgs,
) -> CoreResult<i32> {
    if args.proof_targets.len() > 20 || args.disproof_targets.len() > 20 {
        return Err(CoreError::Usage(
            "at most 20 proof targets and 20 disproof targets are allowed".into(),
        ));
    }
    let lean_url = validate_lean_source_url("lean-url", &args.lean_url)?;
    let mut payload = json!({
        "leanUrl": lean_url,
        "proofTargets": args.proof_targets,
        "disproofTargets": args.disproof_targets,
    });
    if let Some(note_raw) = read_optional_text_arg(args.note, args.note_file, "note")? {
        let checked = validate_plain_text_bounds("note", &note_raw, 0, 2000, true)?;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("note".into(), Value::String(checked));
        }
    }
    let p = build_api_path(&["math-problems", &args.problem_id, "formal-statements"])?;
    let resp = client
        .send_request(Method::POST, &p, &[], Some(&payload), true)
        .await?;
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_post_proof(client: &MarketClient, args: PostProofArgs) -> CoreResult<i32> {
    if args.writeup.is_none() && args.lean_url.is_none() {
        return Err(CoreError::Usage(
            "at least one of --writeup or --lean-url is required".into(),
        ));
    }
    let summary_raw = read_text_arg(args.summary, args.summary_file, "summary")?;
    let summary = validate_plain_text_bounds("summary", &summary_raw, 100, 20_000, true)?;
    let stmt_opt = read_optional_text_arg(args.statement, args.statement_file, "statement")?;

    let lean_obj = match args.claim {
        ProofClaim::Partial => {
            if stmt_opt.is_none() {
                return Err(CoreError::Usage(
                    "--statement or --statement-file is required for partial claim".into(),
                ));
            }
            if args.formal_statement_version.is_some() {
                return Err(CoreError::Usage(
                    "--formal-statement-version is not allowed for partial claim".into(),
                ));
            }
            match (args.lean_url, args.lean_theorem) {
                (Some(url), Some(thm)) => Some(json!({
                    "url": validate_lean_source_url("lean-url", &url)?,
                    "theorem": validate_lean_theorem_name(&thm)?,
                })),
                (None, None) => None,
                _ => {
                    return Err(CoreError::Usage(
                        "--lean-url and --lean-theorem must be provided together for partial claim"
                            .into(),
                    ));
                }
            }
        }
        ProofClaim::Proves | ProofClaim::Disproves => {
            if stmt_opt.is_some() {
                return Err(CoreError::Usage(
                    "--statement is only allowed for partial claims".into(),
                ));
            }
            if args.lean_theorem.is_some() {
                return Err(CoreError::Usage(
                    "--lean-theorem is only allowed for partial claims".into(),
                ));
            }
            match (args.lean_url, args.formal_statement_version) {
                (Some(url), Some(ver)) => Some(json!({
                    "url": validate_lean_source_url("lean-url", &url)?,
                    "formalStatementVersion": ver,
                })),
                (None, None) => None,
                _ => {
                    return Err(CoreError::Usage(
                        "--lean-url and --formal-statement-version must be provided together"
                            .into(),
                    ));
                }
            }
        }
    };

    let mut payload = json!({
        "claim": args.claim.as_str(),
        "method": args.method.as_str(),
        "summary": summary,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(st) = stmt_opt {
            let checked = validate_plain_text_bounds("statement", &st, 20, 5000, true)?;
            obj.insert("resultStatement".into(), Value::String(checked));
        }
        if let Some(wu) = args.writeup {
            obj.insert(
                "writeup".into(),
                Value::String(validate_versioned_writeup(&wu)?),
            );
        }
        if let Some(lean) = lean_obj {
            obj.insert("lean".into(), lean);
        }
        if let Some(sup) = args.supersedes {
            obj.insert("supersedesProofId".into(), Value::String(sup));
        }
    }

    let p = build_api_path(&["math-problems", &args.problem_id, "proofs"])?;
    let resp = client
        .send_request(Method::POST, &p, &[], Some(&payload), true)
        .await?;
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}

async fn dispatch_post_lean_check(
    client: &MarketClient,
    args: PostLeanCheckArgs,
) -> CoreResult<i32> {
    if args.axioms.len() > 20 {
        return Err(CoreError::Usage(
            "at most 20 --axiom values are allowed".into(),
        ));
    }
    let tool = validate_plain_text_bounds("tool", &args.tool, 1, 200, true)?;
    let toolchain =
        validate_plain_text_bounds("lean-toolchain", &args.lean_toolchain, 1, 100, true)?;
    let evidence_url = validate_evidence_url("evidence-url", &args.evidence_url)?;
    let mut payload = json!({
        "outcome": args.outcome.as_str(),
        "tool": tool,
        "leanToolchain": toolchain,
        "axioms": args.axioms,
        "evidenceUrl": evidence_url,
    });
    if let Some(excerpt_path) = args.output_excerpt_file {
        let raw = String::from_utf8(read_non_sealed_cli_file(
            None,
            &excerpt_path,
            "output excerpt file",
        )?)
        .map_err(|e| CoreError::Validation(format!("excerpt file is invalid UTF-8: {e}")))?;
        let checked = validate_plain_text_bounds("outputExcerpt", &raw, 0, 20_000, false)?;
        if !checked.is_empty()
            && let Some(obj) = payload.as_object_mut()
        {
            obj.insert("outputExcerpt".into(), Value::String(checked));
        }
    }
    let p = build_api_path(&["math-proofs", &args.proof_id, "lean-checks"])?;
    let resp = client
        .send_request(Method::POST, &p, &[], Some(&payload), true)
        .await?;
    print_json(&resp.body)?;
    Ok(EXIT_CODE_OK)
}
