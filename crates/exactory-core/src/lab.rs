use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::CLI_VERSION_STR;
use crate::assets::compute_constitution_sha256;
use crate::credentials::load_api_key;
use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{read_regular_file, write_atomic_bytes};
use crate::store::ResearchStore;

pub const STUDY_STAGES: &[&str] = &[
    "initiate",
    "cohort",
    "literature",
    "ideate",
    "experiment",
    "write",
    "evaluate",
    "deposit",
    "submit",
    "complete",
];

pub const PREPARATION_POLICIES: &[&str] = &["exhaustive-v1", "screened-v1", "lineage-v1"];
const DEFAULT_PREPARATION_POLICY: &str = "lineage-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StudyLoopState {
    pub target: Option<f64>,
    pub budget: Option<i64>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeStamp {
    pub kind: String,
    pub version: String,
    pub constitution_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StudyState {
    pub version: u32,
    pub slug: String,
    pub stage: String,
    pub status: String,
    pub autopilot: bool,
    pub waiting: Option<String>,
    #[serde(rename = "loop")]
    pub loop_state: StudyLoopState,
    pub preparation_policy: String,
    pub created: String,
    pub updated: String,
    pub runtime: RuntimeStamp,
}

#[derive(Debug, Clone, Default)]
pub struct StudyStatePatch {
    pub stage: Option<String>,
    pub status: Option<String>,
    pub autopilot: Option<bool>,
    pub waiting: Option<Option<String>>,
    pub loop_target: Option<f64>,
    pub loop_budget: Option<i64>,
    pub loop_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CredentialPresence {
    pub set: bool,
    pub unlocks: &'static str,
    pub without_it: &'static str,
    pub create_at: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_command: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ColabStatus {
    pub ok: bool,
    pub runner_alive: bool,
    pub sync_root: String,
}

pub fn init_study_workspace(
    dir: &Path,
    slug: &str,
    preparation_policy: Option<&str>,
) -> CoreResult<StudyState> {
    let trimmed_slug = slug.trim();
    if trimmed_slug.is_empty() {
        return Err(CoreError::Validation("slug must not be empty".into()));
    }
    let policy = preparation_policy.unwrap_or(DEFAULT_PREPARATION_POLICY);
    if !PREPARATION_POLICIES.contains(&policy) {
        return Err(CoreError::Usage(format!(
            "invalid preparation policy '{policy}'; expected one of: {}",
            PREPARATION_POLICIES.join(", ")
        )));
    }

    let _init_lock = crate::store::acquire_workspace_init_lock(dir)?;
    let study_path = dir.join(".exactory").join("study.json");
    if study_path.exists() {
        return Err(CoreError::Validation(format!(
            "study workspace already initialized at {}",
            study_path.display()
        )));
    }

    let subdirs = [
        ".exactory",
        "context",
        "cohort/notes",
        "idea",
        "experiment/code",
        "experiment/plots",
        "evidence",
        "research",
        "learnings",
    ];
    for rel in subdirs {
        let target = dir.join(rel);
        fs::create_dir_all(&target).map_err(|e| CoreError::format_io(&target, e))?;
    }

    let now = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let state = StudyState {
        version: 2,
        slug: trimmed_slug.to_string(),
        stage: "initiate".into(),
        status: "pending".into(),
        autopilot: true,
        waiting: Some("context".into()),
        loop_state: StudyLoopState {
            target: None,
            budget: None,
            notes: String::new(),
        },
        preparation_policy: policy.to_string(),
        created: now.clone(),
        updated: now,
        runtime: RuntimeStamp {
            kind: "exactory-rust".into(),
            version: CLI_VERSION_STR.into(),
            constitution_sha256: compute_constitution_sha256(),
        },
    };

    let _store = ResearchStore::open(dir, true)?;

    let context_readme = dir.join("context").join("README.md");
    if !context_readme.exists() {
        write_atomic_bytes(
            &context_readme,
            b"# Study Context\n\nPlace research questions, constraints, and operator notes here.\n",
            true,
        )?;
    }

    let literature_md = dir.join("research").join("literature.md");
    if !literature_md.exists() {
        write_atomic_bytes(&literature_md, b"# Literature Notes\n", true)?;
    }

    let mut rendered = serde_json::to_string_pretty(&state)
        .map_err(|e| CoreError::Json(format!("failed to serialize study.json: {e}")))?;
    rendered.push('\n');
    write_atomic_bytes(&study_path, rendered.as_bytes(), false)?;

    Ok(state)
}

#[must_use]
pub fn inspect_lab_keys(
    exactory_api_key: Option<&str>,
    zenodo_sandbox_token: Option<&str>,
    zenodo_token: Option<&str>,
    credentials_path: &Path,
) -> BTreeMap<String, CredentialPresence> {
    let mut map = BTreeMap::new();
    map.insert(
        "EXACTORY_API_KEY".into(),
        CredentialPresence {
            set: load_api_key(exactory_api_key, credentials_path).is_some(),
            unlocks: "the Grand Challenge and suggestion reads in stage 2, and stage 7 submit",
            without_it: "the study runs to a finished local paper, and sends nothing to exactory",
            create_at: "https://www.exactory.ai/keys",
            login_command: Some("exactory login --email <your email>"),
        },
    );
    map.insert(
        "ZENODO_SANDBOX_TOKEN".into(),
        CredentialPresence {
            set: zenodo_sandbox_token.is_some_and(|v| !v.trim().is_empty()),
            unlocks: "the stage 6 test deposit to the Zenodo sandbox",
            without_it: "the draft stays in the workspace, and no test record is created",
            create_at: "https://sandbox.zenodo.org/account/settings/applications/tokens/new/",
            login_command: None,
        },
    );
    map.insert(
        "ZENODO_TOKEN".into(),
        CredentialPresence {
            set: zenodo_token.is_some_and(|v| !v.trim().is_empty()),
            unlocks: "the stage 6 production deposit, which mints the DOI stage 7 submits",
            without_it: "the draft stays in the workspace, no DOI is minted, and stage 7 has nothing to submit",
            create_at: "https://zenodo.org/account/settings/applications/tokens/new/",
            login_command: None,
        },
    );
    map
}

pub fn find_study_workspace(start: &Path) -> CoreResult<PathBuf> {
    for ancestor in start.ancestors() {
        if ancestor.join(".exactory").join("study.json").is_file() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Err(CoreError::Usage(
        "no study workspace found (missing .exactory/study.json in current or ancestor directory)"
            .into(),
    ))
}

pub fn is_legacy_sqlite_workspace(workspace: &Path) -> bool {
    workspace
        .join(".exactory")
        .join("research.sqlite3")
        .exists()
}

pub fn read_study_state(workspace: &Path) -> CoreResult<Value> {
    let path = workspace.join(".exactory").join("study.json");
    let bytes = read_regular_file(&path)?;
    serde_json::from_slice(&bytes).map_err(|e| CoreError::Json(format!("invalid study.json: {e}")))
}

pub fn update_study_state(
    workspace: &Path,
    patch: &StudyStatePatch,
    is_check_only: bool,
) -> CoreResult<Value> {
    if is_legacy_sqlite_workspace(workspace) {
        return Err(CoreError::Validation(
            "this workspace uses a v1 Python research.sqlite3 store; finish it with exactory-client exactory--v0.94.2"
                .into(),
        ));
    }

    let mut value = read_study_state(workspace)?;
    let obj = value
        .as_object_mut()
        .ok_or_else(|| CoreError::Json("study.json must be a JSON object".into()))?;

    if let Some(stage) = &patch.stage {
        if !STUDY_STAGES.contains(&stage.as_str()) {
            return Err(CoreError::Usage(format!(
                "invalid stage '{stage}'; expected one of: {}",
                STUDY_STAGES.join(", ")
            )));
        }
        obj.insert("stage".into(), Value::String(stage.clone()));
    }
    if let Some(status) = &patch.status {
        obj.insert("status".into(), Value::String(status.clone()));
    }
    if let Some(autopilot) = patch.autopilot {
        obj.insert("autopilot".into(), Value::Bool(autopilot));
    }
    if let Some(waiting) = &patch.waiting {
        match waiting {
            Some(w) => obj.insert("waiting".into(), Value::String(w.clone())),
            None => obj.insert("waiting".into(), Value::Null),
        };
    }

    if patch.loop_target.is_some() || patch.loop_budget.is_some() || patch.loop_notes.is_some() {
        let loop_entry = obj
            .entry("loop")
            .or_insert_with(|| json!({"target": null, "budget": null, "notes": ""}));
        if let Some(loop_obj) = loop_entry.as_object_mut() {
            if let Some(target) = patch.loop_target {
                if !target.is_finite() {
                    return Err(CoreError::Usage(format!(
                        "loop_target must be a finite number (got {target})"
                    )));
                }
                loop_obj.insert("target".into(), json!(target));
            }
            if let Some(budget) = patch.loop_budget {
                loop_obj.insert("budget".into(), json!(budget));
            }
            if let Some(notes) = &patch.loop_notes {
                loop_obj.insert("notes".into(), Value::String(notes.clone()));
            }
        }
    }

    obj.insert(
        "updated".into(),
        Value::String(Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()),
    );

    if is_check_only {
        return Ok(json!({ "check": true, "ok": true, "result": value }));
    }

    let path = workspace.join(".exactory").join("study.json");
    let mut rendered = serde_json::to_string_pretty(&value)
        .map_err(|e| CoreError::Json(format!("failed to serialize study.json: {e}")))?;
    rendered.push('\n');
    write_atomic_bytes(&path, rendered.as_bytes(), false)?;
    Ok(value)
}

pub fn append_decision(
    workspace: &Path,
    decision: &str,
    why: &str,
    stage_override: Option<&str>,
    evidence: &str,
    is_check_only: bool,
) -> CoreResult<Value> {
    if is_legacy_sqlite_workspace(workspace) {
        return Err(CoreError::Validation(
            "this workspace uses a v1 Python research.sqlite3 store; finish it with exactory-client exactory--v0.94.2"
                .into(),
        ));
    }

    let state = read_study_state(workspace)?;
    let stage = match stage_override {
        Some(s) => {
            if !STUDY_STAGES.contains(&s) {
                return Err(CoreError::Usage(format!(
                    "invalid stage '{s}'; expected one of: {}",
                    STUDY_STAGES.join(", ")
                )));
            }
            s.to_string()
        }
        None => state
            .get("stage")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                CoreError::Validation("study.json missing 'stage'; pass --stage".into())
            })?
            .to_string(),
    };

    let entry = json!({
        "at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "stage": stage,
        "decision": decision,
        "why": why,
        "evidence": evidence,
    });

    if is_check_only {
        return Ok(json!({ "check": true, "ok": true, "result": entry }));
    }

    let log_path = workspace.join(".exactory").join("decisions.jsonl");
    let mut existing = if log_path.exists() {
        String::from_utf8(read_regular_file(&log_path)?).map_err(|e| {
            CoreError::Validation(format!("decisions.jsonl is not valid UTF-8: {e}"))
        })?
    } else {
        String::new()
    };
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    let line = serde_json::to_string(&entry)
        .map_err(|e| CoreError::Json(format!("failed to serialize decision entry: {e}")))?;
    existing.push_str(&line);
    existing.push('\n');
    write_atomic_bytes(&log_path, existing.as_bytes(), false)?;

    Ok(entry)
}

pub fn check_colab_status(colab_dir: Option<&Path>, max_age_secs: f64) -> CoreResult<ColabStatus> {
    let dir = colab_dir.ok_or_else(|| {
        CoreError::Usage("EXACTORY_LAB_COLAB_DIR is not set or does not exist".into())
    })?;
    if !dir.is_dir() {
        return Err(CoreError::Usage(format!(
            "EXACTORY_LAB_COLAB_DIR is not a directory: {}",
            dir.display()
        )));
    }
    let marker = dir.join("RUNNER_ALIVE");
    let now_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    let runner_alive = fs::read_to_string(&marker)
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .is_some_and(|ts| ts.is_finite() && (now_epoch - ts) <= max_age_secs);

    Ok(ColabStatus {
        ok: true,
        runner_alive,
        sync_root: dir.display().to_string(),
    })
}
