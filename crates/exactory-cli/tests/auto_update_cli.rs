#![forbid(unsafe_code)]

use std::error::Error;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use assert_cmd::cargo::cargo_bin_cmd;
use exactory_core::CLI_VERSION_STR;
use serde_json::{Value, json};
use tempfile::tempdir;

#[test]
fn config_set_default_persists_update_mode_and_rejects_invalid_values() -> Result<(), Box<dyn Error>>
{
    let dir = tempdir()?;
    let xdg_cfg = dir.path().join("cfg");
    let xdg_state = dir.path().join("state");

    let set_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["config", "set-default", "--update-mode", "prompt"])
        .output()?;
    assert!(set_out.status.success());
    let saved: Value = serde_json::from_slice(&set_out.stdout)?;
    assert_eq!(saved["update_mode"], json!("ask"));

    let show_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["config", "show"])
        .output()?;
    assert!(show_out.status.success());
    let shown: Value = serde_json::from_slice(&show_out.stdout)?;
    assert_eq!(shown["update_mode"], json!("ask"));

    let bad_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["config", "set-default", "--update-mode", "hourly"])
        .output()?;
    assert_eq!(bad_out.status.code(), Some(2));
    assert!(bad_out.stdout.is_empty());

    let bad_env = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_UPDATE_MODE", "bogus")
        .args(["config", "set-default", "--update-mode", "auto"])
        .output()?;
    assert_eq!(bad_env.status.code(), Some(2));
    assert!(bad_env.stdout.is_empty());
    Ok(())
}

#[test]
fn update_command_validates_flags_and_env_with_exit_code_2_and_empty_stdout()
-> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let xdg_cfg = dir.path().join("cfg");
    let xdg_state = dir.path().join("state");

    let missing_plugin_root = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env_remove("EXACTORY_PLUGIN_ROOT")
        .args(["update", "--plugin-bin", "--json"])
        .output()?;
    assert_eq!(missing_plugin_root.status.code(), Some(2));
    assert!(missing_plugin_root.stdout.is_empty());

    let bad_version = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["update", "--version", "../bad", "--json"])
        .output()?;
    assert_eq!(bad_version.status.code(), Some(2));
    assert!(bad_version.stdout.is_empty());

    let bad_env = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_UPDATE_MODE", "bogus")
        .args(["update", "--check", "--json"])
        .output()?;
    assert_eq!(bad_env.status.code(), Some(2));
    assert!(bad_env.stdout.is_empty());

    // Exact plugin-bin version matching current_exe reports JSON shape or up_to_date check.
    let bg_out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["update", "--background"])
        .output()?;
    assert_eq!(bg_out.status.code(), Some(0));
    assert!(bg_out.stdout.is_empty());
    assert!(bg_out.stderr.is_empty());
    Ok(())
}

#[cfg(unix)]
#[test]
fn update_check_json_contract_reports_exact_keys_and_shadow_objects() -> Result<(), Box<dyn Error>>
{
    let dir = tempdir()?;
    let xdg_cfg = dir.path().join("cfg");
    let xdg_state = dir.path().join("state");
    let plugin_root = dir.path().join("plugin");
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        format!(r#"{{"name":"exactory","version":"{CLI_VERSION_STR}"}}"#),
    )?;
    let shadow_dir = dir.path().join("shadow");
    fs::create_dir_all(&shadow_dir)?;
    let shadow_bin = shadow_dir.join("exactory");
    fs::write(&shadow_bin, b"#!/bin/sh\n")?;
    fs::set_permissions(&shadow_bin, fs::Permissions::from_mode(0o755))?;

    let out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_PLUGIN_ROOT", &plugin_root)
        .env("EXACTORY_UPDATE_MODE", "ask")
        .env("PATH", &shadow_dir)
        .args(["update", "--plugin-bin", "--check", "--json"])
        .output()?;
    assert_eq!(out.status.code(), Some(0));
    let payload: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(payload["status"], json!("available"));
    assert_eq!(payload["current_version"], json!(CLI_VERSION_STR));
    assert_eq!(payload["target_version"], json!(CLI_VERSION_STR));
    assert_eq!(payload["update_mode"], json!("ask"));
    assert!(payload["target_path"].is_string());
    assert!(payload["message"].is_string());
    let shadows = payload["shadow_paths"]
        .as_array()
        .ok_or("shadow_paths must be an array")?;
    assert_eq!(shadows.len(), 1);
    assert_eq!(shadows[0]["position"], json!("after"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn doctor_reports_update_object_and_preserves_valid_json() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let xdg_cfg = dir.path().join("cfg");
    let xdg_state = dir.path().join("state");
    let before_dir = dir.path().join("before");
    fs::create_dir_all(&before_dir)?;
    let before_bin = before_dir.join("exactory");
    fs::write(&before_bin, b"#!/bin/sh\n")?;
    fs::set_permissions(&before_bin, fs::Permissions::from_mode(0o755))?;

    let bin_path = assert_cmd::cargo::cargo_bin!("exactory");
    let bin_dir = bin_path.parent().ok_or("cargo_bin missing parent")?;
    let joined_path = std::env::join_paths([before_dir.as_path(), bin_dir])?;

    let out = cargo_bin_cmd!("exactory")
        .current_dir(dir.path())
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_UPDATE_MODE", "off")
        .env("PATH", joined_path)
        .arg("doctor")
        .output()?;
    assert!(out.status.success());
    assert!(out.stderr.is_empty());
    let report: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(report["update"]["mode"], json!("off"));
    assert_eq!(
        report["update"]["executable_path"],
        json!(fs::canonicalize(bin_path)?.display().to_string())
    );
    let shadows = report["update"]["shadow_paths"]
        .as_array()
        .ok_or("update.shadow_paths must be an array")?;
    assert_eq!(shadows.len(), 1);
    assert_eq!(shadows[0]["position"], json!("before"));
    assert_eq!(
        shadows[0]["path"],
        json!(fs::canonicalize(&before_bin)?.display().to_string())
    );
    Ok(())
}

#[test]
fn synchronous_plugin_hook_never_creates_update_lock_or_state() -> Result<(), Box<dyn Error>> {
    let dir = tempdir()?;
    let xdg_state = dir.path().join("state");
    let xdg_cfg = dir.path().join("cfg");
    let plugin_root = dir.path().join("plugin");
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"9.9.9"}"#,
    )?;

    let input = format!(r#"{{"cwd":"{}"}}"#, dir.path().display());
    let out = cargo_bin_cmd!("exactory")
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("EXACTORY_PLUGIN_ROOT", &plugin_root)
        .env("EXACTORY_UPDATE_MODE", "auto")
        .args([
            "plugin",
            "hook",
            "--host",
            "antigravity",
            "--event",
            "session-start",
            "--plugin-root",
            &plugin_root.display().to_string(),
            "session-start",
        ])
        .write_stdin(input)
        .output()?;
    assert!(out.status.success());
    assert!(!xdg_state.join("exactory/update.lock").exists());
    assert!(!xdg_state.join("exactory/update-state.json").exists());
    Ok(())
}
