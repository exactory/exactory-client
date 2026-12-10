#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::time::Duration;

use exactory_core::error::{CoreError, CoreResult};
use exactory_core::fs_atomic::compute_sha256_hex;
use exactory_core::settings::UpdateMode;
use exactory_core::update::{
    BackgroundOutcome, ForegroundUpdateRequest, GitHubReleaseEntry, ReleaseSource, ShadowPosition,
    UpdateEndpoints, UpdateRuntimeOptions, UpdateStatus, acknowledge_running_version,
    acquire_update_lock_with_wait, check_target_update, execute_foreground_update,
    extract_verified_binary_from_targz, format_shadow_notice, install_release_version,
    is_auto_update_eligible, load_update_state, parse_retry_after_secs, parse_sha256sums_entry,
    parse_strict_update_mode, read_plugin_manifest_version, resolve_current_target_triple,
    resolve_effective_update_mode, resolve_update_plan, run_background_update, save_update_state,
    scan_shadow_binaries, select_next_release_version, try_acquire_update_lock,
    validate_release_version,
};
use flate2::Compression;
use flate2::write::GzEncoder;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn build_targz(entries: &[(&str, tar::EntryType, &[u8], Option<&str>)]) -> Result<Vec<u8>, String> {
    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for (entry_path, entry_type, content, link_name) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(*entry_type);
        header.set_size(content.len() as u64);
        header.set_mode(0o755);
        if let Some(target) = link_name {
            header
                .set_link_name(target)
                .map_err(|e| format!("set_link_name failed: {e}"))?;
        }
        header
            .set_path(entry_path)
            .map_err(|e| format!("set_path failed: {e}"))?;
        header.set_cksum();
        builder
            .append(&header, *content)
            .map_err(|e| format!("append failed: {e}"))?;
    }
    let encoder = builder
        .into_inner()
        .map_err(|e| format!("tar finish failed: {e}"))?;
    encoder
        .finish()
        .map_err(|e| format!("gzip finish failed: {e}"))
}

fn build_raw_traversal_targz(raw_name: &[u8], content: &[u8]) -> Result<Vec<u8>, String> {
    let mut tar_buf = Vec::new();
    let mut block = [0u8; 512];
    block[..raw_name.len()].copy_from_slice(raw_name);
    block[100..108].copy_from_slice(b"0000755\0");
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    let size_octal = format!("{:011o}\0", content.len());
    block[124..136].copy_from_slice(size_octal.as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[148..156].copy_from_slice(b"        ");
    block[156] = b'0';
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let checksum: u32 = block.iter().map(|b| u32::from(*b)).sum();
    let checksum_str = format!("{checksum:06o}\0 ");
    block[148..156].copy_from_slice(checksum_str.as_bytes());
    tar_buf.extend_from_slice(&block);
    tar_buf.extend_from_slice(content);
    let pad = (512 - (content.len() % 512)) % 512;
    tar_buf.resize(tar_buf.len() + pad, 0);
    tar_buf.resize(tar_buf.len() + 1024, 0);

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&tar_buf)
        .map_err(|e| format!("gzip write failed: {e}"))?;
    encoder
        .finish()
        .map_err(|e| format!("gzip finish failed: {e}"))
}

#[test]
fn validates_release_version_grammar_and_semver() {
    assert!(validate_release_version("0.95.0-alpha.4").is_ok());
    assert!(validate_release_version("1.2.3").is_ok());
    for bad in [
        "",
        ".0.95.0",
        "-0.95.0",
        "0.95..0",
        "../0.95.0",
        "0.95.0/extra",
        "0.95.0+build",
        "v0.95.0",
        "not-a-version",
    ] {
        let err = validate_release_version(bad);
        assert!(err.is_err(), "expected rejection for {bad:?}");
        if let Err(core_err) = err {
            assert_eq!(core_err.resolve_exit_code(), 2);
        }
    }
}

#[test]
fn selects_next_release_matching_stable_or_prerelease_track() -> CoreResult<()> {
    let releases = vec![
        GitHubReleaseEntry {
            tag_name: "exactory--v0.96.0-alpha.1".into(),
            draft: false,
            prerelease: true,
        },
        GitHubReleaseEntry {
            tag_name: "exactory--v0.95.1".into(),
            draft: true,
            prerelease: false,
        },
        GitHubReleaseEntry {
            tag_name: "exactory--v0.95.0".into(),
            draft: false,
            prerelease: false,
        },
        GitHubReleaseEntry {
            tag_name: "exactory--v0.95.0-alpha.5".into(),
            draft: false,
            prerelease: true,
        },
        GitHubReleaseEntry {
            tag_name: "other--v9.9.9".into(),
            draft: false,
            prerelease: false,
        },
    ];

    let stable = validate_release_version("0.94.2")?;
    assert_eq!(
        select_next_release_version(&stable, &releases).as_deref(),
        Some("0.95.0")
    );

    let pre = validate_release_version("0.95.0-alpha.4")?;
    assert_eq!(
        select_next_release_version(&pre, &releases).as_deref(),
        Some("0.96.0-alpha.1")
    );

    let only_matching_stable = vec![
        GitHubReleaseEntry {
            tag_name: "exactory--v0.95.0".into(),
            draft: false,
            prerelease: false,
        },
        GitHubReleaseEntry {
            tag_name: "exactory--v0.95.0-alpha.4".into(),
            draft: false,
            prerelease: true,
        },
    ];
    assert_eq!(
        select_next_release_version(&pre, &only_matching_stable).as_deref(),
        Some("0.95.0")
    );
    Ok(())
}

#[test]
fn parses_sha256sums_strictly() -> CoreResult<()> {
    let valid_hash = "A".repeat(64);
    let text = format!(
        "# comment\r\n\r\n{valid_hash}  *./exactory-0.95.0-aarch64-apple-darwin.tar.gz\r\n{}  other.tar.gz\n",
        "b".repeat(64)
    );
    let parsed = parse_sha256sums_entry(&text, "exactory-0.95.0-aarch64-apple-darwin.tar.gz")?;
    assert_eq!(parsed, "a".repeat(64));

    let duplicate = format!(
        "{valid_hash}  exactory-0.95.0-aarch64-apple-darwin.tar.gz\n{valid_hash}  ./exactory-0.95.0-aarch64-apple-darwin.tar.gz\n"
    );
    assert!(
        parse_sha256sums_entry(&duplicate, "exactory-0.95.0-aarch64-apple-darwin.tar.gz").is_err()
    );
    assert!(parse_sha256sums_entry(&text, "missing.tar.gz").is_err());
    let short_hash = format!("{}  exactory.tar.gz\n", "a".repeat(63));
    assert!(parse_sha256sums_entry(&short_hash, "exactory.tar.gz").is_err());
    let non_hex = format!("{}  exactory.tar.gz\n", "z".repeat(64));
    assert!(parse_sha256sums_entry(&non_hex, "exactory.tar.gz").is_err());
    Ok(())
}

#[test]
fn extracts_verified_targz_and_rejects_bad_archives() -> Result<(), Box<dyn std::error::Error>> {
    let version = "0.95.0-alpha.5";
    let target = "aarch64-apple-darwin";
    let payload = b"#!/bin/sh\necho new-bin\n";

    let flat = build_targz(&[("exactory", tar::EntryType::Regular, payload, None)])?;
    let flat_sha = compute_sha256_hex(&flat);
    assert_eq!(
        extract_verified_binary_from_targz(&flat, &flat_sha, version, target, 1024)?,
        payload
    );

    let nested_name = format!("exactory-{version}-{target}/exactory");
    let nested = build_targz(&[(&nested_name, tar::EntryType::Regular, payload, None)])?;
    let nested_sha = compute_sha256_hex(&nested);
    assert_eq!(
        extract_verified_binary_from_targz(&nested, &nested_sha, version, target, 1024)?,
        payload
    );

    // Wrong digest rejected before gzip decode.
    assert!(
        extract_verified_binary_from_targz(b"not-gzip", &"0".repeat(64), version, target, 1024)
            .is_err()
    );

    // Path traversal rejected.
    let traversal = build_raw_traversal_targz(b"../exactory", payload)?;
    let traversal_sha = compute_sha256_hex(&traversal);
    assert!(
        extract_verified_binary_from_targz(&traversal, &traversal_sha, version, target, 1024)
            .is_err()
    );

    // Symlink at matching path rejected.
    let link_archive = build_targz(&[("exactory", tar::EntryType::Symlink, b"", Some("/bin/sh"))])?;
    let link_sha = compute_sha256_hex(&link_archive);
    assert!(
        extract_verified_binary_from_targz(&link_archive, &link_sha, version, target, 1024)
            .is_err()
    );

    // Duplicate matching entries rejected.
    let dup = build_targz(&[
        ("exactory", tar::EntryType::Regular, payload, None),
        (&nested_name, tar::EntryType::Regular, payload, None),
    ])?;
    let dup_sha = compute_sha256_hex(&dup);
    assert!(extract_verified_binary_from_targz(&dup, &dup_sha, version, target, 1024).is_err());

    // Oversized binary rejected.
    assert!(extract_verified_binary_from_targz(&flat, &flat_sha, version, target, 4).is_err());
    Ok(())
}

#[test]
fn checks_update_mode_precedence_and_eligibility_matrix() -> CoreResult<()> {
    let (mode, warn) = resolve_effective_update_mode(UpdateMode::Auto, Some("prompt"));
    assert_eq!(mode, UpdateMode::Ask);
    assert!(warn.is_none());

    let (mode, warn) = resolve_effective_update_mode(UpdateMode::Off, Some("invalid-mode"));
    assert_eq!(mode, UpdateMode::Off);
    assert!(warn.is_some());

    assert!(parse_strict_update_mode(UpdateMode::Auto, Some("invalid-mode")).is_err());
    assert_eq!(
        parse_strict_update_mode(UpdateMode::Auto, Some("confirm"))?,
        UpdateMode::Ask
    );

    let bin = OsString::from("/custom/exactory");
    assert!(is_auto_update_eligible(
        false,
        None,
        None,
        None,
        UpdateMode::Auto
    ));
    assert!(is_auto_update_eligible(
        false,
        None,
        None,
        None,
        UpdateMode::Ask
    ));
    assert!(!is_auto_update_eligible(
        false,
        None,
        None,
        None,
        UpdateMode::Off
    ));
    assert!(!is_auto_update_eligible(
        true,
        None,
        None,
        None,
        UpdateMode::Auto
    ));
    assert!(!is_auto_update_eligible(
        false,
        Some(bin.as_os_str()),
        None,
        None,
        UpdateMode::Auto
    ));
    assert!(!is_auto_update_eligible(
        false,
        None,
        Some("true"),
        None,
        UpdateMode::Auto
    ));
    assert!(is_auto_update_eligible(
        false,
        None,
        Some("true"),
        Some("auto"),
        UpdateMode::Auto
    ));
    Ok(())
}

#[test]
fn resolves_standalone_and_plugin_update_plans() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let plugin_root = dir.path().join("plugin");
    fs::create_dir_all(plugin_root.join(".claude-plugin"))?;
    fs::create_dir_all(plugin_root.join("bin"))?;
    fs::write(
        plugin_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"exactory","version":"0.95.0-alpha.4"}"#,
    )?;
    let canonical_plugin_root = fs::canonicalize(&plugin_root)?;
    let plugin_native = canonical_plugin_root.join("bin/exactory-native");
    let global_bin = dir.path().join("exactory");
    fs::write(&global_bin, b"bin")?;
    let canonical_global = fs::canonicalize(&global_bin)?;

    assert_eq!(
        read_plugin_manifest_version(&plugin_root)?,
        "0.95.0-alpha.4"
    );

    // Standalone default tracks latest release.
    let standalone = resolve_update_plan(&canonical_global, None, false, None)?;
    assert_eq!(standalone.target_path, canonical_global);
    assert_eq!(standalone.source, ReleaseSource::Track);
    assert!(!standalone.skip_current_version_check);

    // --plugin-bin without EXACTORY_PLUGIN_ROOT fails with exit code 2.
    let err = resolve_update_plan(&canonical_global, None, true, None);
    assert!(matches!(err, Err(CoreError::Usage(_))));

    // --plugin-bin without --version targets plugin manifest and does not skip when target != current_exe.
    let plugin_plan = resolve_update_plan(&canonical_global, Some(&plugin_root), true, None)?;
    assert_eq!(plugin_plan.target_path, plugin_native);
    assert_eq!(
        plugin_plan.source,
        ReleaseSource::ExactVersion("0.95.0-alpha.4".into())
    );
    assert!(plugin_plan.skip_current_version_check);
    assert!(plugin_plan.is_plugin_managed_default);

    // Running directly from bin/exactory-native without --version follows plugin manifest.
    fs::write(&plugin_native, b"native")?;
    let native_plan = resolve_update_plan(&plugin_native, Some(&plugin_root), false, None)?;
    assert_eq!(native_plan.target_path, plugin_native);
    assert_eq!(
        native_plan.source,
        ReleaseSource::ExactVersion("0.95.0-alpha.4".into())
    );
    assert!(native_plan.is_plugin_managed_default);
    assert!(!native_plan.skip_current_version_check);

    // Explicit --version overrides plugin manifest default.
    let pinned = resolve_update_plan(
        &plugin_native,
        Some(&plugin_root),
        false,
        Some("0.95.0-alpha.9"),
    )?;
    assert_eq!(
        pinned.source,
        ReleaseSource::ExactVersion("0.95.0-alpha.9".into())
    );
    assert!(!pinned.is_plugin_managed_default);
    Ok(())
}

#[test]
fn isolates_per_target_state_and_prunes_caps() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let bin_a = dir.path().join("bin-a/exactory");
    let bin_b = dir.path().join("bin-b/exactory");

    let mut state = load_update_state(&state_dir);
    for idx in 0..20_i64 {
        let p = dir.path().join(format!("extra-{idx}/exactory"));
        state.record_target_installed(&p, "0.95.0-alpha.5", 100 + idx);
    }
    state.record_target_installed(&bin_a, "0.95.0-alpha.5", 500);
    for idx in 0..40_i64 {
        let root = dir.path().join(format!("plugin-{idx}"));
        state.record_plugin_target_failure(&root, "0.95.0-alpha.5", 2000 + idx, 1000);
    }
    save_update_state(&state_dir, &state, 1000)?;

    let reloaded = load_update_state(&state_dir);
    assert!(reloaded.installed_targets.len() <= 16);
    assert!(reloaded.failed_targets.len() <= 32);

    // Path A sees pending restart when running 0.95.0-alpha.4; path B is unaffected.
    let banner_a_old = acknowledge_running_version(&state_dir, &bin_a, "0.95.0-alpha.4", 600);
    assert!(!banner_a_old.just_updated);
    assert_eq!(
        banner_a_old.pending_restart_version.as_deref(),
        Some("0.95.0-alpha.5")
    );
    let banner_b_old = acknowledge_running_version(&state_dir, &bin_b, "0.95.0-alpha.4", 600);
    assert!(!banner_b_old.just_updated);
    assert!(banner_b_old.pending_restart_version.is_none());

    // First launch of path A on 0.95.0-alpha.5 reports just_updated once, then clears.
    let banner_a_first = acknowledge_running_version(&state_dir, &bin_a, "0.95.0-alpha.5", 601);
    assert!(banner_a_first.just_updated);
    let banner_a_second = acknowledge_running_version(&state_dir, &bin_a, "0.95.0-alpha.5", 602);
    assert!(!banner_a_second.just_updated);

    // Explicit downgrade updates last_installed_version on path A cleanly.
    let mut after = load_update_state(&state_dir);
    after.record_target_installed(&bin_a, "0.95.0-alpha.3", 700);
    save_update_state(&state_dir, &after, 700)?;
    let downgraded = load_update_state(&state_dir);
    let key_a = bin_a.display().to_string();
    assert_eq!(
        downgraded
            .installed_targets
            .get(&key_a)
            .and_then(|r| r.last_installed_version.as_deref()),
        Some("0.95.0-alpha.3")
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn scans_shadow_binaries_with_before_after_and_skips_symlink_and_wrapper()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let before_dir = dir.path().join("before");
    let target_dir = dir.path().join("target");
    let alias_dir = dir.path().join("alias");
    let after_dir = dir.path().join("after");
    let plugin_root = dir.path().join("plugin");
    for d in [&before_dir, &target_dir, &alias_dir, &after_dir] {
        fs::create_dir_all(d)?;
    }
    fs::create_dir_all(plugin_root.join("bin"))?;

    let write_exec = |p: &Path| -> Result<(), Box<dyn std::error::Error>> {
        fs::write(p, b"#!/bin/sh\n")?;
        fs::set_permissions(p, fs::Permissions::from_mode(0o755))?;
        Ok(())
    };
    let before_bin = before_dir.join("exactory");
    let target_bin = target_dir.join("exactory");
    let after_bin = after_dir.join("exactory");
    let wrapper_bin = plugin_root.join("bin/exactory");
    write_exec(&before_bin)?;
    write_exec(&target_bin)?;
    write_exec(&after_bin)?;
    write_exec(&wrapper_bin)?;
    symlink(&target_bin, alias_dir.join("exactory"))?;

    let joined = std::env::join_paths([
        &before_dir,
        &alias_dir,
        &target_dir,
        &after_dir,
        &plugin_root.join("bin"),
    ])?;
    let target_canon = fs::canonicalize(&target_bin)?;
    let shadows = scan_shadow_binaries(&target_canon, Some(joined.as_os_str()), Some(&plugin_root));
    assert_eq!(shadows.len(), 2);
    assert_eq!(shadows[0].position, ShadowPosition::Before);
    assert_eq!(
        shadows[0].path,
        fs::canonicalize(&before_bin)?.display().to_string()
    );
    assert_eq!(shadows[1].position, ShadowPosition::After);
    assert_eq!(
        shadows[1].path,
        fs::canonicalize(&after_bin)?.display().to_string()
    );
    let notice = format_shadow_notice(&shadows);
    assert!(
        notice
            .as_deref()
            .is_some_and(|n| n.contains("earlier on PATH"))
    );
    Ok(())
}

#[test]
fn parses_retry_after_and_clamps_to_six_hours() {
    let mut headers = HeaderMap::new();
    headers.insert("retry-after", HeaderValue::from_static("120"));
    assert_eq!(parse_retry_after_secs(&headers, 1_000), Some(120));

    headers.insert("retry-after", HeaderValue::from_static("999999"));
    assert_eq!(parse_retry_after_secs(&headers, 1_000), Some(6 * 3600));
}

#[tokio::test]
async fn update_lock_rejects_nonblocking_and_times_out_when_held()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let held = try_acquire_update_lock(&state_dir)?;
    assert!(held.is_some());
    assert!(try_acquire_update_lock(&state_dir)?.is_none());

    let waited = acquire_update_lock_with_wait(
        &state_dir,
        Duration::from_millis(80),
        Duration::from_millis(20),
    )
    .await;
    assert!(waited.is_err());
    drop(held);
    assert!(try_acquire_update_lock(&state_dir)?.is_some());
    Ok(())
}

#[tokio::test]
async fn enforces_etag_url_matching_and_304_not_modified() -> Result<(), Box<dyn std::error::Error>>
{
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"pre-etag\"")
                .set_body_json(json!([
                    {"tag_name": "exactory--v0.95.0-alpha.5", "draft": false, "prerelease": true}
                ])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .and(header("if-none-match", "\"pre-etag\""))
        .respond_with(ResponseTemplate::new(304))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases/latest"))
        .and(header_exists("if-none-match"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases/latest"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"stable-etag\"")
                .set_body_json(json!({
                    "tag_name": "exactory--v0.96.0",
                    "draft": false,
                    "prerelease": false
                })),
        )
        .mount(&server)
        .await;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into()],
        false,
    )?;
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let exe_path = dir.path().join("exactory");
    fs::write(&exe_path, b"old")?;
    let plan = resolve_update_plan(&exe_path, None, false, None)?;

    let opts_pre = UpdateRuntimeOptions {
        state_dir: &state_dir,
        current_version: "0.95.0-alpha.4",
        current_exe: &exe_path,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Ask,
        endpoints: &endpoints,
        now_unix: 1_000,
    };
    assert_eq!(
        check_target_update(&opts_pre, &plan).await?.as_deref(),
        Some("0.95.0-alpha.5")
    );
    assert_eq!(
        check_target_update(&opts_pre, &plan).await?.as_deref(),
        Some("0.95.0-alpha.5")
    );

    // Switching to stable endpoint omits the prerelease ETag.
    let opts_stable = UpdateRuntimeOptions {
        current_version: "0.95.0",
        now_unix: 2_000,
        ..opts_pre
    };
    assert_eq!(
        check_target_update(&opts_stable, &plan).await?.as_deref(),
        Some("0.96.0")
    );
    Ok(())
}

#[tokio::test]
async fn rejects_disallowed_redirect_and_strips_query_from_last_error()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases/latest"))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            "https://evil.example.com/release?token=secret123",
        ))
        .mount(&server)
        .await;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into()],
        false,
    )?;
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let exe_path = dir.path().join("exactory");
    fs::write(&exe_path, b"old")?;
    let opts = UpdateRuntimeOptions {
        state_dir: &state_dir,
        current_version: "0.95.0",
        current_exe: &exe_path,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Auto,
        endpoints: &endpoints,
        now_unix: 1_000,
    };
    let outcome = run_background_update(&opts, true, true).await?;
    assert!(matches!(outcome, BackgroundOutcome::Skipped));
    let state = load_update_state(&state_dir);
    let err_msg = state.last_error.as_deref().unwrap_or("");
    assert!(!err_msg.is_empty());
    assert!(!err_msg.contains("secret123"));

    // HTTPS requirement rejects http:// endpoint.
    let https_only = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into()],
        true,
    );
    assert!(https_only.is_err());
    Ok(())
}

#[tokio::test]
async fn background_update_swaps_binary_in_auto_and_checks_only_in_ask()
-> Result<(), Box<dyn std::error::Error>> {
    let target = resolve_current_target_triple()?;
    let version = "0.95.0-alpha.5";
    let archive_name = format!("exactory-{version}-{target}.tar.gz");
    let new_binary = b"#!/bin/sh\necho 0.95.0-alpha.5\n";
    let archive_bytes = build_targz(&[("exactory", tar::EntryType::Regular, new_binary, None)])?;
    let sha = compute_sha256_hex(&archive_bytes);
    let sums = format!("{sha}  {archive_name}\n");

    let api_server = MockServer::start().await;
    let cdn_server = MockServer::start().await;

    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"tag_name": format!("exactory--v{version}"), "draft": false, "prerelease": true}
        ])))
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/download/exactory--v{version}/SHA256SUMS")))
        .respond_with(ResponseTemplate::new(200).set_body_string(sums))
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/download/exactory--v{version}/{archive_name}"
        )))
        .respond_with(ResponseTemplate::new(302).insert_header(
            "location",
            format!("{}/assets/{archive_name}?sig=ok", cdn_server.uri()),
        ))
        .mount(&api_server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/assets/{archive_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive_bytes))
        .mount(&cdn_server)
        .await;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &api_server.uri(),
        &format!("{}/download", api_server.uri()),
        vec!["127.0.0.1".into()],
        false,
    )?;

    let dir = tempdir()?;
    let state_ask = dir.path().join("state-ask");
    let exe_ask = dir.path().join("exactory-ask");
    fs::write(&exe_ask, b"old-ask")?;
    let exe_ask_canon = fs::canonicalize(&exe_ask)?;
    let opts_ask = UpdateRuntimeOptions {
        state_dir: &state_ask,
        current_version: "0.95.0-alpha.4",
        current_exe: &exe_ask_canon,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Ask,
        endpoints: &endpoints,
        now_unix: 10_000,
    };
    let res_ask = run_background_update(&opts_ask, true, false).await?;
    assert!(
        matches!(res_ask, BackgroundOutcome::Available { ref version } if version == "0.95.0-alpha.5")
    );
    assert_eq!(fs::read(&exe_ask_canon)?, b"old-ask");
    assert_eq!(
        load_update_state(&state_ask)
            .latest_available_version
            .as_deref(),
        Some(version)
    );

    let state_auto = dir.path().join("state-auto");
    let exe_auto = dir.path().join("exactory-auto");
    fs::write(&exe_auto, b"old-auto")?;
    let exe_auto_canon = fs::canonicalize(&exe_auto)?;
    let opts_auto = UpdateRuntimeOptions {
        state_dir: &state_auto,
        current_version: "0.95.0-alpha.4",
        current_exe: &exe_auto_canon,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Auto,
        endpoints: &endpoints,
        now_unix: 10_000,
    };
    let res_auto = run_background_update(&opts_auto, true, false).await?;
    assert!(
        matches!(res_auto, BackgroundOutcome::Installed { ref version, .. } if version == "0.95.0-alpha.5")
    );
    assert_eq!(fs::read(&exe_auto_canon)?, new_binary);
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&exe_auto_canon)?.permissions().mode() & 0o777,
        0o755
    );

    // Explicit install_release_version also works for a fresh plugin-native destination.
    let fresh_target = dir.path().join("exactory-native");
    let _shadows = install_release_version(
        &opts_auto,
        &fresh_target,
        version,
        Duration::from_secs(10),
        Duration::from_secs(10),
    )
    .await?;
    assert_eq!(fs::read(&fresh_target)?, new_binary);
    Ok(())
}

#[tokio::test]
async fn foreground_update_handles_up_to_date_ask_declined_skipped_and_installed()
-> Result<(), Box<dyn std::error::Error>> {
    let target = resolve_current_target_triple()?;
    let version = "0.95.0-alpha.5";
    let archive_name = format!("exactory-{version}-{target}.tar.gz");
    let new_binary = b"#!/bin/sh\necho 0.95.0-alpha.5\n";
    let archive_bytes = build_targz(&[("exactory", tar::EntryType::Regular, new_binary, None)])?;
    let sha = compute_sha256_hex(&archive_bytes);
    let sums = format!("{sha}  {archive_name}\n");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"tag_name": format!("exactory--v{version}"), "draft": false, "prerelease": true}
        ])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/download/exactory--v{version}/SHA256SUMS")))
        .respond_with(ResponseTemplate::new(200).set_body_string(sums))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/download/exactory--v{version}/{archive_name}"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(archive_bytes))
        .mount(&server)
        .await;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &format!("{}/download", server.uri()),
        vec!["127.0.0.1".into()],
        false,
    )?;
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let exe_path = dir.path().join("exactory");
    fs::write(&exe_path, b"old")?;
    let exe_canon = fs::canonicalize(&exe_path)?;

    let make_req = |assume_yes: bool, is_interactive: bool| ForegroundUpdateRequest {
        check_only: false,
        plugin_bin: false,
        explicit_version: None,
        assume_yes,
        is_interactive,
        checksum_timeout: Duration::from_secs(10),
        archive_timeout: Duration::from_secs(10),
        lock_wait: Duration::from_secs(1),
        lock_poll: Duration::from_millis(50),
    };

    // Up to date serializes explicit null target_version.
    let opts_current = UpdateRuntimeOptions {
        state_dir: &state_dir,
        current_version: version,
        current_exe: &exe_canon,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Auto,
        endpoints: &endpoints,
        now_unix: 1_000,
    };
    let up = execute_foreground_update(&opts_current, &make_req(false, false), |_, _, _| Ok(true))
        .await?;
    assert_eq!(up.status, UpdateStatus::UpToDate);
    let up_json = serde_json::to_value(&up)?;
    assert!(
        up_json
            .as_object()
            .is_some_and(|m| m.get("target_version") == Some(&json!(null)))
    );

    // Ask mode non-interactive returns Available without replacing.
    let opts_ask = UpdateRuntimeOptions {
        current_version: "0.95.0-alpha.4",
        effective_mode: UpdateMode::Ask,
        ..opts_current
    };
    let avail =
        execute_foreground_update(&opts_ask, &make_req(false, false), |_, _, _| Ok(true)).await?;
    assert_eq!(avail.status, UpdateStatus::Available);
    assert_eq!(avail.target_version.as_deref(), Some(version));
    assert_eq!(fs::read(&exe_canon)?, b"old");

    // Ask mode interactive declined returns Declined.
    let declined =
        execute_foreground_update(&opts_ask, &make_req(false, true), |_, _, _| Ok(false)).await?;
    assert_eq!(declined.status, UpdateStatus::Declined);
    assert_eq!(fs::read(&exe_canon)?, b"old");

    // Ask mode with --yes installs atomically.
    let installed =
        execute_foreground_update(&opts_ask, &make_req(true, false), |_, _, _| Ok(false)).await?;
    assert_eq!(installed.status, UpdateStatus::Installed);
    assert_eq!(fs::read(&exe_canon)?, new_binary);

    // Repeating track foreground update while still reporting 0.95.0-alpha.4 returns Skipped.
    let skipped =
        execute_foreground_update(&opts_ask, &make_req(true, false), |_, _, _| Ok(true)).await?;
    assert_eq!(skipped.status, UpdateStatus::Skipped);
    assert_eq!(skipped.target_version.as_deref(), Some(version));

    // Off mode explicit update still installs when binary is not yet staged for a separate copy.
    let exe_off = dir.path().join("exactory-off");
    fs::write(&exe_off, b"old-off")?;
    let exe_off_canon = fs::canonicalize(&exe_off)?;
    let opts_off = UpdateRuntimeOptions {
        current_exe: &exe_off_canon,
        effective_mode: UpdateMode::Off,
        ..opts_ask
    };
    let installed_off =
        execute_foreground_update(&opts_off, &make_req(false, false), |_, _, _| Ok(false)).await?;
    assert_eq!(installed_off.status, UpdateStatus::Installed);
    assert_eq!(fs::read(&exe_off_canon)?, new_binary);
    Ok(())
}

#[tokio::test]
async fn caches_unfiltered_track_latest_for_older_copy_on_304_and_isolates_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"v5\"")
                .set_body_json(json!([
                    {"tag_name": "exactory--v0.95.0-alpha.5", "draft": false, "prerelease": true}
                ])),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .and(header("if-none-match", "\"v5\""))
        .respond_with(ResponseTemplate::new(304))
        .mount(&server)
        .await;

    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into()],
        false,
    )?;
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let exe = dir.path().join("exactory");
    fs::write(&exe, b"bin")?;
    let plan = resolve_update_plan(&exe, None, false, None)?;

    let opts_new = UpdateRuntimeOptions {
        state_dir: &state_dir,
        current_version: "0.95.0-alpha.5",
        current_exe: &exe,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Ask,
        endpoints: &endpoints,
        now_unix: 1_000,
    };
    assert_eq!(check_target_update(&opts_new, &plan).await?, None);

    let opts_old = UpdateRuntimeOptions {
        current_version: "0.95.0-alpha.4",
        now_unix: 2_000,
        ..opts_new
    };
    assert_eq!(
        check_target_update(&opts_old, &plan).await?.as_deref(),
        Some("0.95.0-alpha.5")
    );

    let state = load_update_state(&state_dir);
    assert_eq!(state.find_cached_track_update(&endpoints, "0.95.0"), None);
    let stable_url = endpoints.resolve_track_metadata_url("0.95.0")?;
    assert!(!state.is_track_cooldown_active(&stable_url, 2_001));
    Ok(())
}

#[test]
fn rejects_invalid_env_mode_in_ci_non_default_https_port_and_skips_sibling_plugin_wrapper()
-> Result<(), Box<dyn std::error::Error>> {
    assert!(!is_auto_update_eligible(
        false,
        None,
        Some("true"),
        Some("bogus"),
        UpdateMode::Auto
    ));

    assert!(
        UpdateEndpoints::with_custom_bases(
            "https://api.github.com:8443",
            "https://github.com/exactory/exactory-client/releases/download",
            vec!["api.github.com".into(), "github.com".into()],
            true,
        )
        .is_err()
    );

    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let mut state = load_update_state(&state_dir);
    state
        .failed_targets
        .insert("/plugin::0.95.0-alpha.1".into(), 500);
    state
        .failed_targets
        .insert("/plugin::0.95.0-alpha.2".into(), 1_500);
    save_update_state(&state_dir, &state, 1_000)?;
    let reloaded = load_update_state(&state_dir);
    assert_eq!(reloaded.failed_targets.len(), 1);
    assert!(
        reloaded
            .failed_targets
            .contains_key("/plugin::0.95.0-alpha.2")
    );

    #[cfg(unix)]
    {
        let target_dir = dir.path().join("local-bin");
        let wrapper_dir = dir.path().join("some-plugin/bin");
        fs::create_dir_all(&target_dir)?;
        fs::create_dir_all(&wrapper_dir)?;
        let target_bin = target_dir.join("exactory");
        let wrapper_bin = wrapper_dir.join("exactory");
        fs::write(&target_bin, b"#!/bin/sh\n")?;
        fs::write(&wrapper_bin, b"#!/bin/sh\n")?;
        fs::write(wrapper_dir.join("_resolve_exactory.sh"), b"# helper\n")?;
        fs::set_permissions(&target_bin, fs::Permissions::from_mode(0o755))?;
        fs::set_permissions(&wrapper_bin, fs::Permissions::from_mode(0o755))?;
        let joined = std::env::join_paths([&target_dir, &wrapper_dir])?;
        let shadows = scan_shadow_binaries(&target_bin, Some(joined.as_os_str()), None);
        assert!(shadows.is_empty());
    }
    Ok(())
}

#[test]
fn rejects_targz_exceeding_total_decompressed_stream_cap() -> Result<(), Box<dyn std::error::Error>>
{
    let filler = vec![0u8; 17 * 1024 * 1024];
    let archive = build_targz(&[
        ("padding.bin", tar::EntryType::Regular, &filler, None),
        ("exactory", tar::EntryType::Regular, b"#!/bin/sh\n", None),
    ])?;
    let sha = compute_sha256_hex(&archive);
    let err = extract_verified_binary_from_targz(
        &archive,
        &sha,
        "0.95.0-alpha.6",
        "aarch64-apple-darwin",
        1024,
    );
    assert!(err.is_err());
    Ok(())
}

#[tokio::test]
async fn background_auto_update_does_not_downgrade_strictly_newer_staged_binary()
-> Result<(), Box<dyn std::error::Error>> {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/exactory/exactory-client/releases"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"tag_name": "exactory--v0.95.0-alpha.5", "draft": false, "prerelease": true}
        ])))
        .mount(&server)
        .await;
    let endpoints = UpdateEndpoints::with_custom_bases(
        &server.uri(),
        &server.uri(),
        vec!["127.0.0.1".into()],
        false,
    )?;
    let dir = tempdir()?;
    let state_dir = dir.path().join("state");
    let exe = dir.path().join("exactory");
    fs::write(&exe, b"newer-staged")?;
    let mut state = load_update_state(&state_dir);
    state.record_target_installed(&exe, "0.95.0-alpha.9", 500);
    save_update_state(&state_dir, &state, 500)?;

    let opts = UpdateRuntimeOptions {
        state_dir: &state_dir,
        current_version: "0.95.0-alpha.4",
        current_exe: &exe,
        plugin_root: None,
        path_env: None,
        effective_mode: UpdateMode::Auto,
        endpoints: &endpoints,
        now_unix: 10_000,
    };
    let outcome = run_background_update(&opts, true, true).await?;
    assert_eq!(outcome, BackgroundOutcome::Skipped);
    assert_eq!(fs::read(&exe)?, b"newer-staged");
    Ok(())
}
