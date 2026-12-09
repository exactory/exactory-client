use std::path::Path;

use exactory_core::CLI_VERSION_STR;
use exactory_core::assets::{
    compute_constitution_sha256, extract_skill_description, list_embedded_skills,
};
use exactory_core::credentials::inspect_whoami;
use exactory_core::gates::{GateDecision, ToolAction, evaluate_pre_tool_gate};
use exactory_core::lab::inspect_lab_keys;
use rustyline::DefaultEditor;
use rustyline::error::ReadlineError;

use crate::provider::{ProviderKind, build_provider_from_env};
use crate::session::AgentSession;
use crate::tools::WorkspaceToolbox;
use crate::{AgentError, AgentResult};

const DEFAULT_MAX_TURNS_COUNT: usize = 24;

pub async fn run_interactive_repl(
    cwd: &Path,
    credentials_path: &Path,
    history_path: Option<&Path>,
    provider_kind: Option<ProviderKind>,
    model_override: Option<&str>,
    initial_skill: Option<&str>,
) -> AgentResult<()> {
    let mut session = match build_provider_from_env(provider_kind, model_override) {
        Ok(provider) => Some(AgentSession::new(
            provider,
            WorkspaceToolbox::new(cwd.to_path_buf()),
            DEFAULT_MAX_TURNS_COUNT,
        )),
        Err(_) => None,
    };

    if let (Some(skill_name), Some(sess)) = (initial_skill, session.as_mut()) {
        sess.activate_skill(skill_name)?;
    }

    print_banner(cwd, credentials_path, session.as_ref());

    let mut editor = DefaultEditor::new()
        .map_err(|e| AgentError::Io(format!("failed to initialize terminal editor: {e}")))?;
    if let Some(hp) = history_path {
        let _ = editor.load_history(hp);
    }

    loop {
        let prompt_label = match session.as_ref().and_then(|s| s.active_skill.as_deref()) {
            Some(skill) => format!("exactory[{skill}]> "),
            None => "exactory> ".into(),
        };
        match editor.readline(&prompt_label) {
            Ok(raw_line) => {
                let line = raw_line.trim();
                if line.is_empty() {
                    continue;
                }
                let _ = editor.add_history_entry(line);
                if line.starts_with('/') {
                    if handle_slash_command(line, cwd, credentials_path, &mut session) {
                        break;
                    }
                    continue;
                }

                let Some(sess) = session.as_mut() else {
                    println!(
                        "No model provider configured. Set OPENAI_API_KEY or ANTHROPIC_API_KEY, or restart with --provider claude-cli / codex-cli."
                    );
                    continue;
                };

                match sess.run_user_turn(line).await {
                    Ok(summary) => {
                        println!("\n{}\n", summary.reply_text);
                        if summary.tool_calls_executed > 0 {
                            println!(
                                "[turns={} tools={} denied={} tokens={}/{}]",
                                summary.turns_used,
                                summary.tool_calls_executed,
                                summary.denied_tool_calls,
                                summary.total_usage.input_tokens,
                                summary.total_usage.output_tokens
                            );
                        }
                    }
                    Err(err) => eprintln!("error: {err}"),
                }
            }
            Err(ReadlineError::Interrupted | ReadlineError::Eof) => break,
            Err(err) => {
                eprintln!("terminal error: {err}");
                break;
            }
        }
    }

    if let Some(hp) = history_path {
        if let Some(parent) = hp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = editor.save_history(hp);
    }
    Ok(())
}

fn print_banner(cwd: &Path, credentials_path: &Path, session: Option<&AgentSession>) {
    let sha = compute_constitution_sha256();
    let short_sha = &sha[..12.min(sha.len())];
    let env_key = std::env::var("EXACTORY_API_KEY").ok();
    let who = inspect_whoami(env_key.as_deref(), credentials_path);
    println!("exactory v{CLI_VERSION_STR} (standalone Rust CLI, constitution sha256:{short_sha})");
    println!("workspace: {}", cwd.display());
    match session {
        Some(s) => println!(
            "model: {} / {}  |  exactory auth: {:?}",
            s.provider.provider_name(),
            s.provider.model_name(),
            who
        ),
        None => println!(
            "model: unconfigured (set OPENAI_API_KEY or ANTHROPIC_API_KEY, or pass --provider claude-cli)  |  exactory auth: {:?}",
            who
        ),
    }
    println!("Type /help for commands, /skills for embedded workflows, or /exit to quit.\n");
}

fn handle_slash_command(
    line: &str,
    cwd: &Path,
    credentials_path: &Path,
    session: &mut Option<AgentSession>,
) -> bool {
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().map(str::trim).unwrap_or("");

    match cmd {
        "/exit" | "/quit" => return true,
        "/help" => {
            println!("Slash commands:");
            println!("  /skills           List all 17 embedded Exactory workflow skills");
            println!("  /skill <name>     Activate a workflow skill for this session");
            println!("  /keys             Show credential presence (never prints values)");
            println!("  /status           Show active provider, model, skill, and token totals");
            println!(
                "  /gates <command>  Test a shell command against in-process fail-closed gates"
            );
            println!("  /clear            Clear conversation history");
            println!("  /exit             Quit interactive session");
        }
        "/skills" => {
            for skill in list_embedded_skills() {
                println!(
                    "  {:<25} ({:>6} B)  {}",
                    skill.name,
                    skill.content.len(),
                    extract_skill_description(skill)
                );
            }
        }
        "/skill" => {
            if rest.is_empty() {
                println!("Usage: /skill <name>");
            } else if let Some(sess) = session.as_mut() {
                match sess.activate_skill(rest) {
                    Ok(bytes) => println!("Activated skill '{rest}' ({bytes} bytes embedded)."),
                    Err(e) => eprintln!("error: {e}"),
                }
            } else {
                println!("Configure a model provider first to activate a skill in chat.");
            }
        }
        "/keys" => {
            let ex = std::env::var("EXACTORY_API_KEY").ok();
            let zs = std::env::var("ZENODO_SANDBOX_TOKEN").ok();
            let zp = std::env::var("ZENODO_TOKEN").ok();
            let map = inspect_lab_keys(
                ex.as_deref(),
                zs.as_deref(),
                zp.as_deref(),
                credentials_path,
            );
            if let Ok(rendered) = serde_json::to_string_pretty(&map) {
                println!("{rendered}");
            }
        }
        "/status" => match session.as_ref() {
            Some(s) => println!(
                "provider={} model={} skill={} messages={} tokens={}/{}",
                s.provider.provider_name(),
                s.provider.model_name(),
                s.active_skill.as_deref().unwrap_or("none"),
                s.history.len(),
                s.total_usage.input_tokens,
                s.total_usage.output_tokens,
            ),
            None => println!("provider=unconfigured"),
        },
        "/gates" => {
            if rest.is_empty() {
                println!("Usage: /gates <shell command>");
            } else {
                let decision = evaluate_pre_tool_gate(
                    cwd,
                    &ToolAction::RunCommand {
                        command: rest.to_string(),
                    },
                );
                match decision {
                    GateDecision::Allow => println!("ALLOW"),
                    GateDecision::Deny { rule, reason } => println!("DENY [{rule}]: {reason}"),
                }
            }
        }
        "/clear" => {
            if let Some(sess) = session.as_mut() {
                sess.clear_history();
                println!("Conversation history cleared.");
            }
        }
        other => println!("Unknown command '{other}'. Type /help."),
    }
    false
}
