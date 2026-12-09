use exactory_core::cohort::{
    compute_cohort_window, freeze_cohort_from_arxiv, freeze_cohort_from_zenodo,
};
use exactory_core::derive::{
    DEFAULT_RELATIVE_TOLERANCE, DEFAULT_SAMPLE_COUNT, check_derivation_steps_file,
};
use exactory_core::lab::{
    StudyStatePatch, append_decision, check_colab_status, find_study_workspace,
    init_study_workspace, inspect_lab_keys, read_study_state, update_study_state,
};
use serde_json::json;
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn computes_cohort_windows_including_leap_years_and_remote_feeds()
-> Result<(), Box<dyn std::error::Error>> {
    assert_eq!(
        compute_cohort_window("2026-03-15")?,
        ("2025-09-01".into(), "2026-02-28".into())
    );
    assert_eq!(
        compute_cohort_window("2024-03-01")?,
        ("2023-09-01".into(), "2024-02-29".into())
    );
    assert_eq!(
        compute_cohort_window("2026-01-10")?,
        ("2025-07-01".into(), "2025-12-31".into())
    );
    assert!(compute_cohort_window("bad-date").is_err());

    let server = MockServer::start().await;
    let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:arxiv="http://arxiv.org/schemas/atom">
  <entry>
    <published>2026-05-12T10:00:00Z</published>
    <arxiv:primary_category term="cs.LG"/>
  </entry>
</feed>"#;
    Mock::given(method("GET"))
        .and(path("/api/query"))
        .respond_with(ResponseTemplate::new(200).set_body_string(atom))
        .mount(&server)
        .await;

    let arxiv_def = freeze_cohort_from_arxiv(&server.uri(), "2605.00001", None, None).await?;
    assert_eq!(arxiv_def.corpus, "arxiv");
    assert_eq!(arxiv_def.primary_category, "cs.LG");
    assert_eq!(arxiv_def.window_start, "2025-11-01");
    assert_eq!(arxiv_def.window_end, "2026-04-30");

    Mock::given(method("GET"))
        .and(path("/api/records/12345"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"metadata": {"publication_date": "2025-08-03"}})),
        )
        .mount(&server)
        .await;

    let zenodo_def = freeze_cohort_from_zenodo(&server.uri(), "12345", "zenodo", "math.CO").await?;
    assert_eq!(zenodo_def.window_start, "2025-02-01");
    assert_eq!(zenodo_def.window_end, "2025-07-31");
    Ok(())
}

#[test]
fn checks_derivation_steps_complex_math_and_depth_limit() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = tempdir()?;
    std::fs::create_dir(dir.path().join(".exactory"))?;
    let steps = dir.path().join("steps.json");
    let body = json!([
        {"label": "trig", "from": "sin(x)**2 + cos(x)**2", "to": "1", "vars": {"x": [-3.0, 3.0]}},
        {"label": "euler", "from": "cexp(0)", "to": "1", "vars": {}},
        {"label": "unary_pow", "from": "-x**2", "to": "-(x*x)", "vars": {"x": [1.0, 5.0]}},
        {"label": "gamma_check", "from": "gamma(5)", "to": "24", "vars": {}},
        {"label": "broken", "from": "x + 1", "to": "x + 2", "vars": {"x": [0.0, 10.0]}},
        {"label": "unsafe_call", "from": "__import__('os')", "to": "1", "vars": {}},
        {"label": "div_zero", "from": "1 / 0", "to": "1", "vars": {}}
    ]);
    std::fs::write(&steps, serde_json::to_vec(&body)?)?;

    let report = check_derivation_steps_file(
        &steps,
        dir.path(),
        DEFAULT_SAMPLE_COUNT,
        DEFAULT_RELATIVE_TOLERANCE,
    )?;
    assert_eq!(report.counts.consistent, 4);
    assert_eq!(report.counts.invalid, 1);
    assert_eq!(report.counts.unparseable, 2);
    assert_eq!(report.invalid, 1);
    assert!(dir.path().join(".exactory/derivation-check.json").is_file());

    // Depth > 32 must exit 2 (CoreError::Usage).
    let deep = dir.path().join("deep.json");
    let nested = format!("{}1{}", "[".repeat(40), "]".repeat(40));
    std::fs::write(&deep, nested)?;
    let err = check_derivation_steps_file(&deep, dir.path(), 8, 1e-6);
    assert!(err.is_err());
    if let Err(e) = err {
        assert_eq!(e.resolve_exit_code(), 2);
    }
    Ok(())
}

#[test]
fn manages_lab_v2_workspace_keys_decisions_and_colab() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempdir()?;
    let state = init_study_workspace(dir.path(), "my-study", Some("screened-v1"))?;
    assert_eq!(state.version, 2);
    assert_eq!(state.stage, "initiate");
    assert_eq!(state.preparation_policy, "screened-v1");
    assert_eq!(state.runtime.constitution_sha256.len(), 64);

    // Duplicate init fails.
    assert!(init_study_workspace(dir.path(), "my-study", None).is_err());

    let nested = dir.path().join("experiment").join("code");
    assert_eq!(find_study_workspace(&nested)?, dir.path());

    // Check mode does not mutate study.json.
    let preview = update_study_state(
        dir.path(),
        &StudyStatePatch {
            stage: Some("literature".into()),
            waiting: Some(None),
            ..StudyStatePatch::default()
        },
        true,
    )?;
    assert_eq!(preview["result"]["stage"], "literature");
    assert_eq!(read_study_state(dir.path())?["stage"], "initiate");

    let updated = update_study_state(
        dir.path(),
        &StudyStatePatch {
            stage: Some("literature".into()),
            status: Some("active".into()),
            autopilot: Some(false),
            waiting: Some(None),
            ..StudyStatePatch::default()
        },
        false,
    )?;
    assert_eq!(updated["stage"], "literature");
    assert_eq!(updated["autopilot"], false);
    assert!(updated["waiting"].is_null());

    let dec = append_decision(
        dir.path(),
        "scope fixed",
        "strong baseline",
        None,
        "note.md",
        false,
    )?;
    assert_eq!(dec["stage"], "literature");
    assert!(dir.path().join(".exactory/decisions.jsonl").is_file());

    let keys = inspect_lab_keys(
        Some("secret_tok"),
        None,
        Some("z_tok"),
        &dir.path().join("none.json"),
    );
    assert!(keys["EXACTORY_API_KEY"].set);
    assert!(!keys["ZENODO_SANDBOX_TOKEN"].set);
    assert!(keys["ZENODO_TOKEN"].set);
    let rendered = serde_json::to_string(&keys)?;
    assert!(!rendered.contains("secret_tok"));
    assert!(!rendered.contains("z_tok"));

    let colab_dir = tempdir()?;
    let now_epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs_f64();
    std::fs::write(
        colab_dir.path().join("RUNNER_ALIVE"),
        format!("{now_epoch}"),
    )?;
    assert!(check_colab_status(Some(colab_dir.path()), 180.0)?.runner_alive);
    Ok(())
}
