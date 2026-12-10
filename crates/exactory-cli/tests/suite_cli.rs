#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{body_json, body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn make_isolated_cli(xdg_home: &Path) -> Result<Command, Box<dyn std::error::Error>> {
    let mut cmd = Command::cargo_bin("exactory")?;
    cmd.env("XDG_CONFIG_HOME", xdg_home)
        .env("XDG_STATE_HOME", xdg_home)
        .env("NO_COLOR", "1")
        .env_remove("EXACTORY_API_KEY")
        .env_remove("EXACTORY_API_URL")
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("OPENAI_COMPATIBLE_API_KEY")
        .env_remove("ZENODO_TOKEN")
        .env_remove("ZENODO_SANDBOX_TOKEN");
    Ok(cmd)
}

#[tokio::test]
async fn manages_keys_agents_zenodo_password_auth_and_live_probes()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    let xdg = tempdir()?;
    let ws = tempdir()?;

    // 1. Store OpenAI key via stdin into 0600 vault; ensure raw value is never printed.
    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["keys", "set", "openai", "--stdin"])
        .write_stdin("sk_vault_secret_never_print\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("OPENAI_API_KEY"))
        .stdout(predicate::str::contains("sk_vault_secret_never_print").not());

    let keys_out = make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["keys", "list", "--json"])
        .output()?;
    assert!(keys_out.status.success());
    let keys_stdout = String::from_utf8(keys_out.stdout)?;
    assert!(!keys_stdout.contains("sk_vault_secret_never_print"));
    let keys_json: Value = serde_json::from_str(&keys_stdout)?;
    let openai_row = keys_json
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["key"] == "OPENAI_API_KEY"))
        .ok_or("missing OPENAI_API_KEY row")?;
    assert_eq!(openai_row["set"], true);
    assert_eq!(openai_row["source"], "vault");

    #[cfg(unix)]
    {
        let mode = fs::metadata(xdg.path().join("exactory/secrets.json"))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. Configure provider base URL and per-agent defaults (model, thinking, approval).
    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "provider",
            "set",
            "openai",
            "--base-url",
            &server.uri(),
            "--model",
            "gpt-6-astra",
        ])
        .assert()
        .success();

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "set",
            "research",
            "--provider",
            "openai",
            "--model",
            "gpt-6-astra",
            "--thinking",
            "high",
            "--approval",
            "auto",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"thinking_level\": \"high\""))
        .stdout(predicate::str::contains("\"approval_mode\": \"auto\""));

    // 3. `exactory ask --agent research` pulls API key from vault and transmits reasoning effort.
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header(
            "authorization",
            "Bearer sk_vault_secret_never_print",
        ))
        .and(body_partial_json(
            json!({ "reasoning": { "effort": "high" } }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": [{"type": "message", "content": [{"text": "Vault auth works."}]}],
            "usage": {"input_tokens": 5, "output_tokens": 3}
        })))
        .mount(&server)
        .await;

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["ask", "--agent", "research", "ping"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Vault auth works."));

    // 4. Exactory email + password signup and API key exchange.
    Mock::given(method("POST"))
        .and(path("/api/v1/auth/signup"))
        .and(body_json(json!({
            "email": "alice@exactory.ai",
            "password": "correct-horse-battery-staple"
        })))
        .respond_with(ResponseTemplate::new(202).set_body_json(json!({
            "email": "alice@exactory.ai",
            "status": "confirmation_sent"
        })))
        .mount(&server)
        .await;

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .args(["signup", "--email", "alice@exactory.ai", "--password-stdin"])
        .write_stdin("correct-horse-battery-staple\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("confirmation_sent"));

    Mock::given(method("POST"))
        .and(path("/api/v1/auth/api-keys"))
        .and(body_json(json!({
            "email": "alice@exactory.ai",
            "password": "correct-horse-battery-staple",
            "label": "workstation"
        })))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "apiKey": "exk_issued_via_password",
            "key": {"id": "k1", "label": "workstation"}
        })))
        .mount(&server)
        .await;

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .env("EXACTORY_API_URL", server.uri())
        .args([
            "login",
            "--email",
            "alice@exactory.ai",
            "--password-stdin",
            "--label",
            "workstation",
        ])
        .write_stdin("correct-horse-battery-staple\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("workstation"))
        .stdout(predicate::str::contains("exk_issued_via_password").not());

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .arg("whoami")
        .assert()
        .success()
        .stdout(predicate::str::contains("alice@exactory.ai"))
        .stdout(predicate::str::contains("exk_issued_via_password").not());

    // 5. Zenodo token storage, metadata persistence, and verification probe.
    Mock::given(method("GET"))
        .and(path("/deposit/depositions"))
        .and(query_param("size", "1"))
        .and(header("authorization", "Bearer zn_sbx_secret"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&server)
        .await;

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["zenodo", "token", "set", "sandbox", "--stdin"])
        .write_stdin("zn_sbx_secret\n")
        .assert()
        .success()
        .stdout(predicate::str::contains("zn_sbx_secret").not());

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "zenodo",
            "set",
            "--env",
            "production",
            "--sandbox-url",
            &server.uri(),
            "--creator-name",
            "Shiroshita, Ryosuke",
            "--creator-affiliation",
            "exactory.ai",
            "--license",
            "cc-by-4.0",
            "--community",
            "exactory",
            "--keyword",
            "ai-science,verification",
            "--contact-email",
            "alice@exactory.ai",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("cc-by-4.0"));

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["zenodo", "verify", "--env", "sandbox", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"connected\""));

    // 6. Direct CLI-exec connectivity check for codex-cli using a fake script.
    #[cfg(unix)]
    {
        let fake_codex = ws.path().join("fake-codex");
        fs::write(
            &fake_codex,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"codex-cli 1.2.3\"; exit 0; fi\ncat >/dev/null\necho \"OK\"\n",
        )?;
        fs::set_permissions(&fake_codex, fs::Permissions::from_mode(0o755))?;
        make_isolated_cli(xdg.path())?
            .current_dir(ws.path())
            .args([
                "config",
                "provider",
                "set",
                "codex-cli",
                "--binary",
                &fake_codex.display().to_string(),
                "--thinking",
                "xhigh",
            ])
            .assert()
            .success();

        make_isolated_cli(xdg.path())?
            .current_dir(ws.path())
            .args(["connect", "codex-cli", "--json"])
            .assert()
            .success()
            .stdout(predicate::str::contains("\"cli_exec\""))
            .stdout(predicate::str::contains("\"connected\""))
            .stdout(predicate::str::contains("codex-cli 1.2.3"));
    }

    // 7. Quick dashboard renders and exits cleanly.
    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["connect", "--quick"])
        .assert()
        .success()
        .stdout(predicate::str::contains("TARGET"));

    // 8. Remove stored secret cleanly.
    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["keys", "remove", "openai"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"removed\": true"));

    // 9. Prioritized agent routes: set, add, reject mismatched transport, move, list, remove.
    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "route",
            "set",
            "math",
            "--priority",
            "primary",
            "--transport",
            "api-key",
            "--provider",
            "codex-cli",
            "--model",
            "gpt-6-astra",
        ])
        .assert()
        .code(2);

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "route",
            "set",
            "math",
            "--priority",
            "primary",
            "--transport",
            "harness-exec",
            "--provider",
            "codex-cli",
            "--model",
            "gpt-6-astra",
            "--thinking",
            "xhigh",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"Primary\""));

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "route",
            "add",
            "math",
            "--transport",
            "api-key",
            "--provider",
            "openai",
            "--model",
            "gpt-6.1-sol",
            "--thinking",
            "high",
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"Secondary\""));

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "route",
            "move",
            "math",
            "--from",
            "secondary",
            "--to",
            "primary",
        ])
        .assert()
        .success();

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args(["config", "agent", "route", "list", "math", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"gpt-6.1-sol\""))
        .stdout(predicate::str::contains("\"harness-exec\""));

    make_isolated_cli(xdg.path())?
        .current_dir(ws.path())
        .args([
            "config",
            "agent",
            "route",
            "remove",
            "math",
            "--priority",
            "secondary",
        ])
        .assert()
        .success();

    Ok(())
}
