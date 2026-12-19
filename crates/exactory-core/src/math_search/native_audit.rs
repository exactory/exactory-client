//! Read-only native evidence inventory. No command dispatch, controller
//! mutation, verifier, or path-based native readers are used by this module.

#[cfg(unix)]
mod markdown;
#[cfg(unix)]
mod reader;

use super::{CoreError, CoreResult};
use serde::Serialize;
use serde_json::Value;
use std::fmt::Write;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct NativeAuditRequest {
    pub slugs: Vec<String>,
    pub markdown_files: Vec<String>,
    pub source_pairs: Vec<(String, String)>,
    pub expected_digests: Vec<(String, String)>,
}

#[derive(Debug, Serialize)]
pub struct NativeAuditReport {
    pub schema_version: u32,
    pub command: &'static str,
    pub read_only: bool,
    pub ok: bool,
    pub complete: bool,
    pub scope: AuditScope,
    pub summary: AuditSummary,
    pub attacks: Vec<Attack>,
    pub markdown: Vec<Value>,
    pub links: Vec<Value>,
    pub findings: Vec<Value>,
}

#[derive(Debug, Serialize)]
pub struct AuditScope {
    pub attack_root: String,
    pub slugs: Vec<String>,
    pub markdown: Vec<String>,
}

#[derive(Debug, Serialize, Default)]
pub struct AuditSummary {
    pub attacks: usize,
    pub children: usize,
    pub finished: usize,
    pub unfinished: usize,
    pub invalid_finishes: usize,
    pub journal_moves: Option<usize>,
    pub units: usize,
    pub evidence_entries: usize,
    pub evidence_files: usize,
    pub stale_units: usize,
    pub stale_evidence: usize,
    pub unbound_evidence: usize,
    pub local_links: usize,
    pub unique_targets: usize,
    pub missing_links: usize,
    pub unsafe_links: usize,
    pub errors: usize,
}

#[derive(Debug, Serialize)]
pub struct Attack {
    pub slug: String,
    pub parent: Option<String>,
    pub children: Vec<String>,
    pub depth: Option<usize>,
    pub stage: String,
    pub journal_moves: Option<usize>,
    pub finish: Finish,
    pub units: Vec<Unit>,
}

#[derive(Debug, Serialize, Default)]
pub struct Finish {
    pub state: &'static str,
    pub outcome: Option<String>,
    pub units: Vec<u64>,
    pub sha256: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Unit {
    pub number: u64,
    pub form: Option<String>,
    pub moves: Vec<u64>,
    pub unit_sha256: Option<String>,
    pub recorded_unit_sha256: Option<String>,
    pub unit_digest_state: &'static str,
    pub evidence: Vec<Evidence>,
}

#[derive(Debug, Serialize)]
pub struct Evidence {
    pub name: String,
    pub kind: &'static str,
    #[serde(flatten)]
    pub file: EvidenceFile,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub companions: Vec<EvidenceFile>,
}

#[derive(Debug, Serialize, Clone)]
pub struct EvidenceFile {
    pub path: String,
    pub size: Option<usize>,
    pub evidence_sha256: Option<String>,
    pub recorded_evidence_sha256: Option<String>,
    pub digest_state: &'static str,
    pub source: Option<Value>,
}

pub fn audit_native_attacks(
    workspace_root: &Path,
    attack_root: &Path,
    request: &NativeAuditRequest,
) -> CoreResult<NativeAuditReport> {
    for slug in &request.slugs {
        super::validate_slug(slug)?;
    }
    for (_, digest) in &request.expected_digests {
        if super::validate_sha256_hex(digest).is_err() {
            return Err(CoreError::Usage(
                "Expected 64 lowercase hexadecimal SHA-256 digits".into(),
            ));
        }
    }
    #[cfg(unix)]
    {
        Ok(scan::run_audit(workspace_root, attack_root, request))
    }
    #[cfg(not(unix))]
    {
        let _ = (workspace_root, attack_root);
        Err(CoreError::Validation(
            "Descriptor-relative native audit is unavailable on this platform".into(),
        ))
    }
}

pub fn format_native_audit_human(report: &NativeAuditReport) -> String {
    let mut out = String::from("Native evidence audit\n\n");
    let width = report
        .attacks
        .iter()
        .map(|a| a.slug.len())
        .max()
        .unwrap_or(0)
        .max(6);
    let _ = writeln!(
        out,
        "{:<width$}  {:<width$}  MOVES  {:<20}  UNITS  EVIDENCE",
        "ATTACK", "PARENT", "FINISH"
    );
    for a in &report.attacks {
        let finish = match a.finish.state {
            "absent" => "unfinished",
            "valid" => a.finish.outcome.as_deref().unwrap_or("valid"),
            state => state,
        };
        let moves = a
            .journal_moves
            .map_or_else(|| "?".into(), |n| n.to_string());
        let count: usize = a.units.iter().map(|u| u.evidence.len()).sum();
        let _ = writeln!(
            out,
            "{:<width$}  {:<width$}  {moves:>5}  {finish:<20}  {:>5}  {count:>8}",
            a.slug,
            a.parent.as_deref().unwrap_or("-"),
            a.units.len()
        );
    }
    let s = &report.summary;
    let _ = writeln!(
        out,
        "\n{} attacks, {} finished, {} units, {} evidence files\n{} local references, {} unique targets, {} missing, {} unsafe\n",
        s.attacks,
        s.finished,
        s.units,
        s.evidence_files,
        s.local_links,
        s.unique_targets,
        s.missing_links,
        s.unsafe_links
    );
    for a in &report.attacks {
        for unit in &a.units {
            let _ = writeln!(
                out,
                "{}/{}  unit SHA-256 {}  {}",
                a.slug,
                unit.number,
                unit.unit_sha256.as_deref().unwrap_or("-"),
                unit.unit_digest_state
            );
            for entry in &unit.evidence {
                for file in std::iter::once(&entry.file).chain(&entry.companions) {
                    let state = if file.digest_state == "not_recorded" {
                        "no historical evidence digest"
                    } else {
                        file.digest_state
                    };
                    let _ = writeln!(
                        out,
                        "     {}  {}  {state}",
                        file.path,
                        file.evidence_sha256.as_deref().unwrap_or("-")
                    );
                }
            }
        }
    }
    for finding in &report.findings {
        let _ = write!(
            out,
            "{}  {}  {}",
            finding["code"].as_str().unwrap_or(""),
            finding["path"].as_str().unwrap_or(""),
            finding["message"].as_str().unwrap_or("")
        );
        for key in [
            "line", "column", "target", "move", "pointer", "expected", "actual",
        ] {
            match &finding[key] {
                Value::Number(n) => {
                    let _ = write!(out, " {key}={n}");
                }
                Value::String(s) if !s.is_empty() => {
                    let _ = write!(out, " {key}={s}");
                }
                _ => {}
            }
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "\nResult: {}",
        if report.ok && report.complete {
            "PASS"
        } else {
            "FAIL"
        }
    );
    out
}

#[cfg(unix)]
mod scan {
    use super::super::{
        DEFAULT_JSON_MAX_DEPTH, TreeDocument, UNIT_FORMS, budget, compute_canonical_digest,
        compute_native_ancestors, compute_sha256_hex, is_valid_step_dir_name, parse_strict_json,
        replay_existing_tree, require_enum, require_str,
        unit_evidence::{ParsedUnitStamp, UnitEvidenceFile, parse_unit_stamp_bytes},
        validate_native_finish_receipt_bytes, validate_sha256_hex, validate_slug,
    };
    use super::*;
    use reader::{ConfinedReadOnlyRoot, Issue, Kind, ReadResult, validate_path};
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::rc::Rc;

    const RECORD_LIMIT: usize = 50_000;

    fn parse_json(raw: &[u8]) -> Option<Value> {
        parse_strict_json(std::str::from_utf8(raw).ok()?, DEFAULT_JSON_MAX_DEPTH).ok()
    }

    fn sorted_unique(values: &[String]) -> Vec<String> {
        values
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    impl NativeAuditReport {
        fn error(&mut self, code: &str, path: &str, message: &str) -> &mut Value {
            self.ok = false;
            self.summary.errors += 1;
            let mut finding = json!({"code":code,"severity":"error","path":path,"message":message});
            if let Some(relative) = path.strip_prefix(&format!("{}/", self.scope.attack_root)) {
                let mut parts = relative.split('/');
                if let Some(slug) = parts.next().filter(|s| validate_slug(s).is_ok()) {
                    finding["slug"] = json!(slug);
                    if parts.next() == Some("units")
                        && let Some(n) = parts.next().and_then(|n| n.parse::<u64>().ok())
                    {
                        finding["unit"] = json!(n);
                    }
                }
            }
            let index = self.findings.len();
            self.findings.push(finding);
            &mut self.findings[index]
        }

        fn problem(&mut self, path: &str, issue: Issue) {
            self.complete = false;
            let msg = match issue {
                Issue::Missing => "Required file or directory is missing",
                Issue::Unsafe => "Refused an unsafe path or file type",
                Issue::Limit => "Audit resource limit exceeded",
                Issue::Changed => "File or directory changed during inspection",
                Issue::Unreadable => "Could not read the file or directory",
            };
            self.error(issue.code(), path, msg);
        }

        fn mismatch(&mut self, code: &str, path: &str, expected: &str, actual: &str) {
            let finding = self.error(code, path, "SHA-256 differs from the reference digest");
            if validate_sha256_hex(expected).is_ok() {
                finding["expected"] = json!(expected);
            }
            finding["actual"] = json!(actual);
        }
    }

    struct Audit<'a> {
        root: ConfinedReadOnlyRoot,
        report: NativeAuditReport,
        request: &'a NativeAuditRequest,
        // An evidence file may also be an explicit index or a required draft.
        // Use the same bytes for every interpretation within this invocation.
        snapshots: BTreeMap<String, ReadResult<Rc<[u8]>>>,
        documents: BTreeSet<String>,
        identities: BTreeMap<String, Vec<Value>>,

        targets: BTreeSet<String>,
    }

    #[derive(Default)]
    struct Hierarchy {
        claims: BTreeMap<String, bool>,
        parents: BTreeMap<String, String>,
        children: BTreeMap<String, Vec<String>>,
        managed_finishes: BTreeMap<String, Option<String>>,
        invalid: BTreeSet<String>,
    }

    pub(super) fn run_audit(
        workspace: &Path,
        attack: &Path,
        request: &NativeAuditRequest,
    ) -> NativeAuditReport {
        let mut report = NativeAuditReport {
            schema_version: 1,
            command: "math audit",
            read_only: true,
            ok: true,
            complete: true,
            scope: AuditScope {
                attack_root: String::new(),
                slugs: sorted_unique(&request.slugs),
                markdown: sorted_unique(&request.markdown_files),
            },
            summary: AuditSummary {
                journal_moves: Some(0),
                ..Default::default()
            },
            attacks: Vec::new(),
            markdown: Vec::new(),
            links: Vec::new(),
            findings: Vec::new(),
        };
        let root = match ConfinedReadOnlyRoot::open(workspace, attack) {
            Ok(root) => root,
            Err(issue) => {
                report.complete = false;
                if issue == Issue::Missing {
                    report.error(
                        "missing_attack_root",
                        "",
                        "Workspace or attack root does not exist",
                    );
                } else {
                    report.problem("", issue)
                }
                return report;
            }
        };
        report.scope.attack_root.clone_from(&root.attack_root);
        let mut audit = Audit {
            root,
            report,
            request,
            snapshots: BTreeMap::new(),
            documents: BTreeSet::new(),
            identities: BTreeMap::new(),
            targets: BTreeSet::new(),
        };
        let hierarchy = audit.discover();
        let selected = audit.select(&hierarchy);
        for slug in selected {
            audit.inspect_attack(&slug, &hierarchy);
        }
        audit.check_descendants();
        audit.check_comparisons();
        audit.inspect_documents();
        if let Err(e) = audit.root.verify_attack_root() {
            audit.report.problem(&audit.root.attack_root, e);
        }
        audit.summarize();
        audit.report
    }

    impl Audit<'_> {
        fn read(&mut self, path: &str) -> ReadResult<Rc<[u8]>> {
            if let Some(snapshot) = self.snapshots.get(path) {
                return snapshot.clone();
            }
            if self.snapshots.len() >= RECORD_LIMIT {
                return Err(Issue::Limit);
            }
            let result = self.root.read(path);
            self.snapshots.insert(path.to_string(), result.clone());
            result
        }

        fn optional(&mut self, path: &str) -> Option<Rc<[u8]>> {
            match self.read(path) {
                Ok(bytes) => Some(bytes),
                Err(Issue::Missing) => None,
                Err(e) => {
                    self.report.problem(path, e);
                    None
                }
            }
        }

        fn read_json_value(&mut self, path: &str) -> Option<Value> {
            let raw = self.optional(path)?;
            let doc = parse_json(&raw);
            if doc.is_none() {
                self.report.complete = false;
                self.report
                    .error("invalid_json", path, "Expected strict UTF-8 JSON");
            }
            doc
        }

        fn read_json_object(&mut self, path: &str) -> Option<Value> {
            let doc = self.read_json_value(path)?;
            if !doc.is_object() {
                self.report.complete = false;
                self.report
                    .error("invalid_json", path, "Expected a JSON object");
                return None;
            }
            Some(doc)
        }

        fn list(&mut self, path: &str) -> Vec<(String, ReadResult<Kind>)> {
            match self.root.list(path) {
                Ok(entries) => entries,
                Err(Issue::Missing) => Vec::new(),
                Err(e) => {
                    self.report.problem(path, e);
                    Vec::new()
                }
            }
        }

        fn discover(&mut self) -> Hierarchy {
            let mut hierarchy = Hierarchy::default();
            let base = self.root.attack_root.clone();
            for (slug, kind) in self.list(&base) {
                let dir = format!("{base}/{slug}");
                match kind {
                    Err(e) => {
                        self.report.problem(&dir, e);
                        continue;
                    }
                    Ok(Kind::File) => continue,
                    _ if slug.starts_with('.') => continue,
                    _ => {}
                }
                let problem = format!("{dir}/problem.json");
                let exists = match self.root.kind(&problem) {
                    Ok(Kind::File) => true,
                    Err(Issue::Missing) => false,
                    Err(e) => {
                        self.report.problem(&problem, e);
                        false
                    }
                    _ => {
                        self.report.problem(&problem, Issue::Unsafe);
                        false
                    }
                };
                if !exists
                    && !self.list(&dir).iter().any(|(name, _)| {
                        matches!(
                            name.as_str(),
                            "parent.json"
                                | "journal.jsonl"
                                | "units"
                                | "study"
                                | "deterministic"
                                | "openings.json"
                                | "preconditions.json"
                                | "novelty.md"
                                | "tasks.json"
                        )
                    })
                {
                    continue;
                }
                if validate_slug(&slug).is_err() {
                    self.report
                        .error("invalid_slug", &dir, "Invalid native attack directory name");
                    continue;
                }
                if exists {
                    let claim = self.read_json_object(&problem).is_some_and(|doc| {
                        doc["claim"].as_str().is_some_and(|s| !s.trim().is_empty())
                    });
                    hierarchy.claims.insert(slug.clone(), claim);
                } else {
                    self.report.complete = false;
                    self.report.error(
                        "incomplete_attack",
                        &problem,
                        "Attack directory lacks a regular problem.json",
                    );
                }
                let path = format!("{dir}/parent.json");
                let errors = self.report.summary.errors;
                if let Some(doc) = self.read_json_object(&path) {
                    if let Some(parent) = doc["parent"]
                        .as_str()
                        .map(str::trim)
                        .filter(|p| validate_slug(p).is_ok())
                    {
                        hierarchy.parents.insert(slug.clone(), parent.into());
                    } else {
                        self.report.error(
                            "invalid_parent_metadata",
                            &path,
                            "Expected a valid parent slug",
                        );
                    }
                }
                if errors != self.report.summary.errors {
                    hierarchy.invalid.insert(slug);
                }
            }
            self.merge_tree(&mut hierarchy);
            for (child, parent) in &hierarchy.parents {
                hierarchy
                    .children
                    .entry(parent.clone())
                    .or_default()
                    .push(child.clone());
                if !hierarchy.claims.contains_key(parent) {
                    self.report.error(
                        "missing_parent",
                        &format!("{base}/{child}/parent.json"),
                        "Parent attack is missing",
                    );
                    hierarchy.invalid.insert(child.clone());
                }
            }
            hierarchy
        }

        fn merge_tree(&mut self, hierarchy: &mut Hierarchy) {
            let path = format!("{}/.search/tree.json", self.root.attack_root);
            let raw = match self.root.read_tree() {
                Ok(bytes) => bytes,
                Err(Issue::Missing) => return,
                Err(e) => {
                    self.report.problem(&path, e);
                    return;
                }
            };
            let Some(state) = parse_json(&raw)
                .and_then(|v| serde_json::from_value::<TreeDocument>(v).ok())
                .and_then(|tree| replay_existing_tree(&tree).ok())
            else {
                self.report.complete = false;
                self.report.error(
                    "invalid_managed_tree",
                    &path,
                    "Managed tree failed strict replay",
                );
                return;
            };
            for node in state.nodes.values() {
                let Some(slug) = node["slug"].as_str().filter(|s| validate_slug(s).is_ok()) else {
                    self.report
                        .error("invalid_slug", &path, "Managed node has an invalid slug");
                    continue;
                };
                if !hierarchy.claims.contains_key(slug) {
                    self.report.error(
                        "missing_attack",
                        &format!("{}/{slug}", self.root.attack_root),
                        "Managed attack is missing",
                    );
                    self.report.complete = false;
                }
                if node["status"] == "finished" {
                    let sha = node["finish_receipt_sha256"].as_str().map(String::from);
                    if state.max_policy_version >= 2 && sha.is_none() {
                        self.report.error(
                            "finish_receipt_digest_missing",
                            &path,
                            "Managed finish digest is missing",
                        );
                        hierarchy.invalid.insert(slug.to_string());
                    }
                    hierarchy.managed_finishes.insert(slug.to_string(), sha);
                }
                if let Some(parent) = node["native_parent"]
                    .as_str()
                    .and_then(|id| state.nodes.get(id))
                    .and_then(|n| n["slug"].as_str())
                {
                    if hierarchy.parents.get(slug).is_some_and(|p| p != parent) {
                        self.report.error(
                            "hierarchy_conflict",
                            &format!("{}/{slug}/parent.json", self.root.attack_root),
                            "Native and managed parents disagree",
                        );
                        hierarchy.invalid.insert(slug.to_string());
                    } else {
                        hierarchy.parents.insert(slug.to_string(), parent.into());
                    }
                }
            }
        }

        fn select(&mut self, hierarchy: &Hierarchy) -> BTreeSet<String> {
            if self.report.scope.slugs.is_empty() {
                return hierarchy.claims.keys().cloned().collect();
            }
            let mut queue: VecDeque<_> = self.report.scope.slugs.clone().into();
            let mut selected = BTreeSet::new();
            while let Some(slug) = queue.pop_front() {
                if !hierarchy.claims.contains_key(&slug) {
                    self.report.complete = false;
                    self.report.error(
                        "missing_attack",
                        &format!("{}/{slug}", self.root.attack_root),
                        "Requested attack is missing",
                    );
                } else if selected.insert(slug.clone())
                    && let Some(children) = hierarchy.children.get(&slug)
                {
                    queue.extend(children.iter().cloned());
                }
            }
            selected
        }

        fn read_journal(&mut self, dir: &str) -> Option<Vec<Value>> {
            let path = format!("{dir}/journal.jsonl");
            let bytes = match self.read(&path) {
                Ok(bytes) => bytes,
                Err(Issue::Missing) => return Some(Vec::new()),
                Err(e) => {
                    self.report.problem(&path, e);
                    return None;
                }
            };
            let mut rows = Vec::new();
            let mut valid = true;
            for (index, line) in bytes.split(|&b| b == b'\n').enumerate() {
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if rows.len() >= RECORD_LIMIT {
                    self.report.problem(&path, Issue::Limit);
                    return None;
                }
                let Some(row) = parse_json(line).filter(Value::is_object) else {
                    self.report.complete = false;
                    self.report.error(
                        "invalid_journal",
                        &path,
                        "Expected a strict JSON object on each nonblank line",
                    )["line"] = json!(index + 1);
                    valid = false;
                    break;
                };
                self.inspect_fields(&path, &row, row["move"].as_u64());
                if let Some(steps) = row.get("steps") {
                    if let Some(items) = steps.as_array() {
                        for item in items {
                            if let Some(name) = item
                                .as_str()
                                .filter(|s| is_valid_step_dir_name(s) && !s.contains(".."))
                            {
                                let result = format!("{dir}/deterministic/{name}/result.json");
                                match self.read(&result) {
                                    Ok(bytes)
                                        if parse_json(&bytes).is_some_and(|v| {
                                            v["status"]
                                                .as_str()
                                                .is_some_and(|s| !s.trim().is_empty())
                                        }) => {}
                                    Ok(_) => {
                                        self.report.error(
                                            "invalid_deterministic_evidence",
                                            &result,
                                            "Invalid journal step result",
                                        );
                                    }
                                    Err(e) => self.report.problem(&result, e),
                                }
                            } else {
                                self.report.problem(&path, Issue::Unsafe)
                            }
                        }
                    } else {
                        self.report.error(
                            "invalid_journal",
                            &path,
                            "Expected an array of step identifiers",
                        );
                    }
                }
                if let Some(note) = row
                    .pointer("/literature_pivot_check/note_path")
                    .filter(|v| !v.is_null())
                {
                    if let Some(note) = note.as_str() {
                        if let Err(e) = self.read(note) {
                            self.report.problem(note, e);
                        }
                    } else {
                        self.report
                            .error("invalid_journal", &path, "Invalid literature note path");
                    }
                }
                rows.push(row);
            }
            valid.then_some(rows)
        }

        fn read_finish(
            &mut self,
            slug: &str,
            path: &str,
            managed: Option<&Option<String>>,
        ) -> Finish {
            let raw = match self.read(path) {
                Err(Issue::Missing) => {
                    if managed.is_some() {
                        self.report.error(
                            "finish_receipt_missing",
                            path,
                            "Managed finish has no native receipt",
                        );
                    }
                    return Finish {
                        state: "absent",
                        ..Default::default()
                    };
                }
                Err(e) => {
                    self.report.problem(path, e);
                    return Finish {
                        state: "unreadable",
                        ..Default::default()
                    };
                }
                Ok(raw) => raw,
            };
            let Ok((doc, sha, mut units)) = validate_native_finish_receipt_bytes(&raw, slug) else {
                self.report.error(
                    "invalid_finish_receipt",
                    path,
                    "Invalid outcome or unit list in native finish receipt",
                );
                return Finish {
                    state: "invalid",
                    sha256: Some(compute_sha256_hex(&raw)),
                    ..Default::default()
                };
            };
            units.sort_unstable();
            let mut state = "valid";
            if let Some(Some(expected)) = managed
                && expected != &sha
            {
                self.report
                    .mismatch("finish_receipt_drift", path, expected, &sha);
                state = "invalid";
            }
            Finish {
                state,
                outcome: doc["outcome"].as_str().map(String::from),
                units,
                sha256: Some(sha),
            }
        }

        fn queue_markdown(&mut self, path: &str) -> Option<usize> {
            let bytes = self.optional(path)?;
            self.documents.insert(path.into());
            Some(bytes.len())
        }

        fn inspect_study(&mut self, dir: &str) -> bool {
            let mut has_problem = false;
            let mut pending = vec![format!("{dir}/study")];
            while let Some(folder) = pending.pop() {
                for (name, kind) in self.list(&folder) {
                    let path = format!("{folder}/{name}");
                    match kind {
                        Ok(Kind::Directory) => pending.push(path),
                        Ok(Kind::File) if is_markdown(&name) => {
                            let size = self.queue_markdown(&path);
                            if path == format!("{dir}/study/problem.md") {
                                has_problem = size.is_some_and(|n| n > 0);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => self.report.problem(&path, e),
                    }
                }
            }
            has_problem
        }

        fn inspect_attack(&mut self, slug: &str, hierarchy: &Hierarchy) {
            let dir = format!("{}/{slug}", self.root.attack_root);
            let depth = match compute_native_ancestors(&hierarchy.parents, slug) {
                Ok(chain) => Some(chain.len()),
                Err(error) => {
                    let code = if error.to_string().starts_with("native_parent_cycle") {
                        "native_parent_cycle"
                    } else {
                        "native_nesting_depth_exceeded"
                    };
                    self.report.error(
                        code,
                        &format!("{dir}/parent.json"),
                        "Parent chain has a cycle or exceeds depth 32",
                    );
                    None
                }
            };
            let receipt = format!("{dir}/units/FINISHED.json");
            let mut finish = self.read_finish(slug, &receipt, hierarchy.managed_finishes.get(slug));
            let rows = self.read_journal(&dir);
            let study = self.inspect_study(&dir);
            let novelty = self
                .queue_markdown(&format!("{dir}/novelty.md"))
                .is_some_and(|n| n > 0);
            self.queue_markdown(&format!("{dir}/LINEAGE.md"));
            let inventory = self.queue_markdown(&format!("{dir}/units/INVENTORY.md"));
            let before = self.report.summary.errors;
            let mut numbers = BTreeSet::new();
            let mut units = Vec::new();
            for (name, kind) in self.list(&format!("{dir}/units")) {
                let path = format!("{dir}/units/{name}");
                if let Err(e) = kind {
                    self.report.problem(&path, e);
                    continue;
                }
                if name.bytes().all(|b| b.is_ascii_digit()) {
                    if let Ok(n) = name.parse::<u64>()
                        && n > 0
                        && n.to_string() == name
                        && kind == Ok(Kind::Directory)
                    {
                        numbers.insert(n);
                    } else {
                        self.report.error(
                            "invalid_unit_directory",
                            &path,
                            "Unit numbers must name canonical positive integer directories",
                        );
                    }
                }
            }
            let mut valid = depth.is_some()
                && !hierarchy.invalid.contains(slug)
                && rows.is_some()
                && before == self.report.summary.errors
                && finish.units.iter().copied().eq(numbers.iter().copied());
            for number in numbers {
                let (unit, unit_valid) = self.inspect_unit(
                    &dir,
                    number,
                    rows.as_deref(),
                    inventory.is_some_and(|n| n > 0),
                );
                valid &= unit_valid;
                for file in ["draft.md", "evaluation.md"] {
                    let path = format!("{dir}/units/{number}/{file}");
                    if self.queue_markdown(&path).is_none_or(|n| n == 0) && finish.state == "valid"
                    {
                        self.report.error(
                            "missing_completion_document",
                            &path,
                            "Finish requires a nonempty draft and evaluation",
                        );
                        valid = false;
                    }
                }
                units.push(unit);
            }
            if finish.outcome.as_deref() == Some("solved-in-literature") {
                valid &= study && novelty;
            }
            if finish.state == "valid" && !valid {
                finish.state = "invalid";
                self.report.error(
                    "invalid_finish_receipt",
                    &receipt,
                    "Unit coverage, prerequisites or unit validation failed",
                );
            }
            let stage = match finish.state {
                "valid" => format!("finished ({})", finish.outcome.as_deref().unwrap_or("")),
                "absent" if inventory.is_some() => "stage 8 (write)".into(),
                "absent" => self
                    .derive_stage(&dir, rows.as_deref(), novelty, hierarchy.claims[slug])
                    .into(),
                state => format!("{state} finish"),
            };
            self.report.attacks.push(Attack {
                slug: slug.into(),
                parent: hierarchy.parents.get(slug).cloned(),
                children: hierarchy.children.get(slug).cloned().unwrap_or_default(),
                depth,
                stage,
                journal_moves: rows.as_ref().map(Vec::len),
                finish,
                units,
            });
        }

        fn derive_stage(
            &mut self,
            dir: &str,
            rows: Option<&[Value]>,
            novelty: bool,
            claim: bool,
        ) -> &'static str {
            let Some(rows) = rows else { return "unknown" };
            let openings = self.read_json_object(&format!("{dir}/openings.json"));
            let zero_openings = openings
                .as_ref()
                .is_some_and(|o| o["openings"].as_array().is_some_and(Vec::is_empty));
            let path = format!("{dir}/preconditions.json");
            let reset = if let Some(doc) = self.read_json_value(&path) {
                let valid = match doc.get("strategies").unwrap_or(&doc) {
                    Value::Array(list) => list.iter().all(Value::is_object),
                    Value::Object(map) => map.values().all(Value::is_object),
                    _ => false,
                };
                if !valid {
                    self.report.complete = false;
                    self.report.error(
                        "invalid_json",
                        &path,
                        "Expected a strategy map or array of objects",
                    );
                    return "unknown";
                }
                match budget::extract_validated_failure_reset(&doc, rows.len()) {
                    Ok((reset, _)) => reset,
                    Err(_) => {
                        self.report.complete = false;
                        self.report.error(
                            "invalid_json",
                            &path,
                            "Expected a strategy map or array of objects",
                        );
                        return "unknown";
                    }
                }
            } else {
                0
            };
            // Only unfinished attacks without an inventory need a stage here.
            let budget =
                match budget::derive_move_budget(rows, None, reset, zero_openings, false, false) {
                    Ok(budget) => budget,
                    Err(err) => {
                        self.report.complete = false;
                        self.report.error(
                            "invalid_journal",
                            &format!("{dir}/journal.jsonl"),
                            &err.to_string(),
                        );
                        return "unknown";
                    }
                };
            if budget.cashout_due {
                "stage 7 (cash out)"
            } else if openings.is_some() {
                "stage 5 (attack)"
            } else if novelty {
                "stage 4 (precondition scan)"
            } else if claim {
                "stage 3 (study and novelty check)"
            } else {
                "stage 2 (set the problem)"
            }
        }

        fn check_descendants(&mut self) {
            let mut order: Vec<_> = (0..self.report.attacks.len()).collect();
            order.sort_by_key(|&i| std::cmp::Reverse(self.report.attacks[i].depth));
            let mut finished = BTreeSet::new();
            for i in order {
                let attack = &mut self.report.attacks[i];
                if attack.finish.state != "valid" {
                    continue;
                }
                if attack.children.iter().all(|child| finished.contains(child)) {
                    finished.insert(attack.slug.clone());
                } else {
                    attack.finish.state = "invalid";
                    attack.stage = "invalid finish".into();
                    let receipt = format!(
                        "{}/{}/units/FINISHED.json",
                        self.root.attack_root, attack.slug
                    );
                    self.report.error(
                        "unfinished_children",
                        &receipt,
                        "One or more descendants lack a valid finish",
                    );
                }
            }
        }

        fn inspect_stamp(&mut self, path: &str, unit: &mut Unit) -> Option<Vec<UnitEvidenceFile>> {
            let bytes = match self.read(path) {
                Ok(bytes) => bytes,
                Err(Issue::Missing) => {
                    unit.unit_digest_state = "missing";
                    self.report
                        .error("missing_unit_stamp", path, "Unit check stamp is missing");
                    return None;
                }
                Err(e) => {
                    self.report.problem(path, e);
                    return None;
                }
            };
            let stamp = match parse_unit_stamp_bytes(&bytes) {
                Ok(stamp) => stamp,
                Err(err) => {
                    self.report
                        .error("invalid_unit_stamp", path, &err.to_string());
                    return None;
                }
            };
            let sha = stamp.unit_sha256();
            unit.recorded_unit_sha256 = Some(sha.to_owned());
            if let Some(live) = &unit.unit_sha256 {
                if sha == live {
                    unit.unit_digest_state = "match";
                } else {
                    unit.unit_digest_state = "mismatch";
                    self.report.mismatch("unit_digest_stale", path, sha, live);
                }
            }
            let ParsedUnitStamp::Extended(bound) = stamp else {
                return None;
            };
            let manifest = bound.evidence_manifest;
            if manifest
                .iter()
                .any(|file| validate_path(&file.path).is_err())
                || !compute_canonical_digest(&json!(manifest))
                    .is_ok_and(|sha| sha == bound.evidence_sha256)
            {
                unit.unit_digest_state = "invalid";
                self.report.error(
                    "invalid_unit_stamp",
                    path,
                    "Invalid evidence path or manifest digest",
                );
                return None;
            }
            Some(manifest)
        }

        fn inspect_unit(
            &mut self,
            dir: &str,
            number: u64,
            rows: Option<&[Value]>,
            inventory: bool,
        ) -> (Unit, bool) {
            let base = format!("{dir}/units/{number}");
            let path = format!("{base}/unit.json");
            let stamp_path = format!("{base}/check-unit.json");
            let raw = match self.read(&path) {
                Ok(raw) => Some(raw),
                Err(e) => {
                    self.report.problem(&path, e);
                    None
                }
            };
            let live = raw.as_deref().map(compute_sha256_hex);
            let doc = raw.as_deref().and_then(parse_json).unwrap_or_default();
            // Broken links fail the audit independently of the native
            // receipt. Only unit semantics and stamps affect completion.
            self.inspect_fields(&path, &doc, None);
            let before = self.report.summary.errors;
            let form = doc["form"]
                .as_str()
                .map(str::trim)
                .filter(|f| UNIT_FORMS.contains(f));
            let moves: Vec<_> = doc["moves"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect();
            if !inventory || !validate_unit(&doc, &moves, rows.unwrap_or_default()) {
                self.report.error(
                    "invalid_unit",
                    &path,
                    "Invalid unit metadata, journal move costs or inventory",
                );
            }
            if !doc.is_object() {
                self.report.complete = false;
            }
            let mut unit = Unit {
                number,
                form: form.map(String::from),
                moves,
                unit_sha256: live,
                recorded_unit_sha256: None,
                unit_digest_state: "invalid",
                evidence: Vec::new(),
            };
            let manifest = self.inspect_stamp(&stamp_path, &mut unit);
            let Some(entries) = doc["evidence"].as_array() else {
                self.report.error(
                    "invalid_evidence",
                    &path,
                    "Evidence must be an array of nonempty strings",
                );
                return (unit, false);
            };
            if entries.is_empty() {
                self.report.findings.push(json!({"severity":"info","code":"empty_evidence","path":path,"unit":number,"message":"Historical unit lists no evidence"}));
            }
            let mut seen = BTreeSet::new();
            let mut steps = BTreeMap::new();
            for item in entries {
                if self.report.summary.evidence_entries >= RECORD_LIMIT {
                    self.report.problem(&path, Issue::Limit);
                    break;
                }
                self.report.summary.evidence_entries += 1;
                let Some(name) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    self.report.error(
                        "invalid_evidence",
                        &path,
                        "Expected a nonempty evidence string",
                    );
                    continue;
                };
                let (relative, step) = match self.resolve_evidence(dir, name) {
                    Ok(value) => value,
                    Err(e) => {
                        self.report.problem(&path, e);
                        continue;
                    }
                };
                let file_path = format!("{dir}/{relative}");
                let mut paths = vec![relative.clone()];
                let mut status = None;
                if step {
                    let (state, companions) = steps
                        .entry(relative.clone())
                        .or_insert_with(|| self.inspect_step(dir, &relative, form));
                    status = state.clone();
                    paths.extend(companions.iter().cloned());
                }
                let mut files = Vec::new();
                for rel in paths {
                    let full = format!("{dir}/{rel}");
                    let first = seen.insert(rel.clone());
                    let mut file = self.inspect_file(&full, first);
                    if let Some(bound) = &manifest {
                        let expected = bound
                            .binary_search_by(|item| item.path.cmp(&rel))
                            .ok()
                            .map(|index| &bound[index]);
                        file.recorded_evidence_sha256 = expected.map(|item| item.sha256.clone());
                        if expected.is_some_and(|item| {
                            file.evidence_sha256.as_ref() == Some(&item.sha256)
                                && file.size.is_some_and(|n| n as u64 == item.size_bytes)
                        }) {
                            file.digest_state = "match";
                        } else {
                            file.digest_state = "mismatch";
                            if first {
                                self.report.mismatch(
                                    "evidence_digest_mismatch",
                                    &full,
                                    file.recorded_evidence_sha256.as_deref().unwrap_or(""),
                                    file.evidence_sha256.as_deref().unwrap_or(""),
                                );
                            }
                        }
                    }
                    if first && file.evidence_sha256.is_some() {
                        self.identities
                            .entry(full)
                            .or_default()
                            .push(json!({"slug":dir.rsplit('/').next(),"unit":number,"name":name}));
                    }
                    files.push(file);
                }
                let mut files = files.into_iter();
                if let Some(file) = files.next() {
                    if !step && is_markdown(&file_path) && file.size.is_some() {
                        self.documents.insert(file_path);
                    }
                    unit.evidence.push(Evidence {
                        name: name.into(),
                        kind: if step { "deterministic" } else { "file" },
                        file,
                        status,
                        companions: files.collect(),
                    });
                }
            }
            if let Some(bound) = manifest
                && bound.iter().any(|item| !seen.contains(&item.path))
            {
                // Never open a path solely on the authority of a stored manifest.
                self.report.error(
                    "evidence_digest_mismatch",
                    &stamp_path,
                    "Recorded manifest includes evidence absent from the live unit",
                );
                self.report.summary.stale_evidence += 1;
            }
            (unit, before == self.report.summary.errors)
        }

        fn resolve_evidence(&self, dir: &str, name: &str) -> ReadResult<(String, bool)> {
            if name == "deterministic" {
                return Err(Issue::Unsafe);
            }
            let step = if let Some(rest) = name.strip_prefix("deterministic/") {
                let id = rest.trim_end_matches('/');
                if !is_valid_step_dir_name(id) {
                    return Err(Issue::Unsafe);
                }
                validate_path(id)?;
                Some(id)
            } else {
                validate_path(name)?;
                if !is_valid_step_dir_name(name) {
                    return Ok((name.into(), false));
                }
                match self.root.kind(&format!("{dir}/deterministic/{name}")) {
                    Ok(_) => Some(name),
                    Err(Issue::Missing) => match self.root.kind(&format!("{dir}/{name}")) {
                        Ok(_) => None,
                        Err(Issue::Missing) => Some(name),
                        Err(e) => return Err(e),
                    },
                    Err(e) => return Err(e),
                }
            };
            Ok(match step {
                Some(id) => (format!("deterministic/{id}/result.json"), true),
                None => (name.into(), false),
            })
        }

        fn inspect_file(&mut self, path: &str, first: bool) -> EvidenceFile {
            let mut file = EvidenceFile {
                path: path.into(),
                size: None,
                evidence_sha256: None,
                recorded_evidence_sha256: None,
                digest_state: "not_recorded",
                source: None,
            };
            match self.read(path) {
                Ok(bytes) => {
                    file.size = Some(bytes.len());
                    file.evidence_sha256 = Some(compute_sha256_hex(&bytes));
                }
                Err(e) if first => {
                    if e == Issue::Missing {
                        self.report.complete = false;
                        self.report
                            .error("missing_evidence", path, "Listed evidence is missing");
                    } else {
                        self.report.problem(path, e);
                    }
                }
                Err(_) => {}
            }
            file
        }

        fn inspect_step(
            &mut self,
            dir: &str,
            relative: &str,
            form: Option<&str>,
        ) -> (Option<String>, Vec<String>) {
            let step = relative.strip_suffix("/result.json").unwrap_or(relative);
            let base = format!("{dir}/{step}");
            let result_path = format!("{base}/result.json");
            let result = self
                .read(&result_path)
                .ok()
                .and_then(|raw| parse_json(&raw))
                .unwrap_or_default();
            let status = result["status"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if status.is_none()
                || status != Some("pass")
                    && form != Some("counterexample-or-computational-evidence")
            {
                self.report.error(
                    "invalid_deterministic_evidence",
                    &result_path,
                    "Missing or incompatible deterministic result status",
                );
            }
            let mut companions = Vec::new();
            let log_path = format!("{base}/inspection.log");
            let log = self.optional(&log_path);
            if log.is_some() {
                companions.push(format!("{step}/inspection.log"));
            }
            let receipt_path = format!("{base}/verification-receipt.json");
            let receipt = self.optional(&receipt_path).and_then(|bytes| {
                companions.push(format!("{step}/verification-receipt.json"));
                let parsed = parse_json(&bytes).filter(Value::is_object);
                if parsed.is_none() {
                    self.report.complete = false;
                    self.report.error(
                        "invalid_json",
                        &receipt_path,
                        "Expected a strict JSON receipt object",
                    );
                }
                parsed
            });
            if let Some(doc) = &receipt {
                let body = &doc["receipt"];
                let sha = compute_canonical_digest(body).ok();
                if !body.is_object()
                    || sha.is_none()
                    || sha.as_deref() != doc["receipt_sha256"].as_str()
                    || result
                        .get("receipt_sha256")
                        .is_some_and(|v| v != &doc["receipt_sha256"])
                    || result
                        .get("verification_receipt")
                        .is_some_and(|v| v != body)
                    || [
                        "step",
                        "kind",
                        "status",
                        "log_sha256",
                        "checker_input_sha256",
                        "lean_source_digests",
                    ]
                    .iter()
                    .any(|&field| {
                        body.get(field)
                            .is_some_and(|v| result.get(field).is_some_and(|r| v != r))
                    })
                {
                    self.report.error(
                        "evidence_receipt_mismatch",
                        &receipt_path,
                        "Verification receipt disagrees with result or receipt digest",
                    );
                }
            } else if result.get("receipt_sha256").is_some()
                || result.get("verification_receipt").is_some()
            {
                self.report.error(
                    "missing_evidence",
                    &receipt_path,
                    "Recorded verification receipt is missing",
                );
            }
            let body = receipt.as_ref().map(|doc| &doc["receipt"]);
            let field = |key: &str| result.get(key).or_else(|| body.and_then(|b| b.get(key)));
            if let Some(recorded) = field("log_sha256") {
                self.check_recorded_file(&log_path, recorded, "evidence_log_hash_mismatch");
            }
            let checker = if field("kind").and_then(Value::as_str) == Some("lean") {
                "axioms-check.lean"
            } else {
                "check.sh"
            };
            for (key, file) in [
                ("checker_input_sha256", checker),
                ("axioms_check_sha256", "axioms-check.lean"),
                ("axioms_output_sha256", "axioms-check.stdout"),
                ("formal_target_sha256", "formal-target.json"),
            ] {
                if let Some(recorded) = field(key) {
                    self.check_recorded_file(
                        &format!("{base}/{file}"),
                        recorded,
                        "evidence_source_hash_mismatch",
                    );
                }
            }
            if let Some(sources) = field("lean_source_digests") {
                if let Some(map) = sources.as_object() {
                    for (name, digest) in map {
                        self.check_recorded_file(
                            &format!("{base}/{name}"),
                            digest,
                            "evidence_source_hash_mismatch",
                        );
                    }
                } else {
                    self.report.error(
                        "invalid_deterministic_evidence",
                        &result_path,
                        "Invalid source digest map",
                    );
                }
            }
            (status.map(String::from), companions)
        }

        fn check_recorded_file(&mut self, path: &str, recorded: &Value, code: &str) {
            match self.read(path) {
                Ok(raw) => {
                    let actual = compute_sha256_hex(&raw);
                    if recorded != &actual {
                        self.report
                            .mismatch(code, path, recorded.as_str().unwrap_or(""), &actual);
                    }
                }
                Err(e) => self.report.problem(path, e),
            }
        }

        fn check_comparisons(&mut self) {
            let mut sources: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            let mut expectations_matched = BTreeMap::new();
            for (path, original) in self.request.source_pairs.iter().collect::<BTreeSet<_>>() {
                if !self.identities.contains_key(path) {
                    self.report.error(
                        "unknown_evidence",
                        path,
                        "Source comparison requires a listed evidence file",
                    );
                    continue;
                }
                let Ok(live) = self.read(path) else { continue };
                match self.read(original) {
                    Ok(bytes) => {
                        let sha = compute_sha256_hex(&bytes);
                        let equal = live == bytes;
                        if !equal {
                            self.report.mismatch(
                                "source_mismatch",
                                path,
                                &sha,
                                &compute_sha256_hex(&live),
                            );
                        }
                        sources
                            .entry(path.clone())
                            .or_default()
                            .push(json!({"path":original,"source_sha256":sha,"match":equal}));
                    }
                    Err(e) => self.report.problem(original, e),
                }
            }
            for (path, digest) in self
                .request
                .expected_digests
                .iter()
                .collect::<BTreeSet<_>>()
            {
                if !self.identities.contains_key(path) {
                    self.report.error(
                        "unknown_evidence",
                        path,
                        "Digest comparison requires a listed evidence file",
                    );
                    continue;
                }
                if let Ok(bytes) = self.read(path) {
                    let actual = compute_sha256_hex(&bytes);
                    let matched = digest == &actual;
                    *expectations_matched.entry(path).or_insert(true) &= matched;
                    if !matched {
                        self.report
                            .mismatch("evidence_digest_mismatch", path, digest, &actual);
                    }
                }
            }
            let mut counted = BTreeSet::new();
            for a in &mut self.report.attacks {
                for unit in &mut a.units {
                    for entry in &mut unit.evidence {
                        for file in std::iter::once(&mut entry.file).chain(&mut entry.companions) {
                            if let Some(values) = sources.get(&file.path) {
                                file.source = if values.len() == 1 {
                                    values.first().cloned()
                                } else {
                                    Some(json!(values))
                                };
                            }
                            if let Some(&all_matched) = expectations_matched.get(&file.path) {
                                if !all_matched {
                                    file.digest_state = "mismatch";
                                } else if file.digest_state == "not_recorded" {
                                    file.digest_state = "match";
                                }
                            }
                            if file.size.is_some()
                                && counted.insert((a.slug.as_str(), unit.number, file.path.clone()))
                            {
                                match file.digest_state {
                                    "not_recorded" => self.report.summary.unbound_evidence += 1,
                                    "mismatch" => self.report.summary.stale_evidence += 1,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
            }
        }

        fn inspect_fields(&mut self, path: &str, doc: &Value, movement: Option<u64>) {
            for pointer in [
                "/statement",
                "/novelty",
                "/action",
                "/output",
                "/proof",
                "/notes",
                "/summary",
                "/description",
                "/literature_pivot_check/summary",
                "/literature_pivot_check/reason",
            ] {
                if let Some(value) = doc.pointer(pointer) {
                    self.inspect_text(path, value, pointer, movement);
                }
            }
        }

        fn inspect_text(
            &mut self,
            path: &str,
            value: &Value,
            pointer: &str,
            movement: Option<u64>,
        ) {
            match value {
                Value::String(text) => self.scan_markdown(path, text, Some(pointer), movement),
                Value::Array(values) => {
                    for (i, v) in values.iter().enumerate() {
                        self.inspect_text(path, v, &format!("{pointer}/{i}"), movement);
                    }
                }
                Value::Object(map) => {
                    for (key, v) in map {
                        let escaped = key.replace('~', "~0").replace('/', "~1");
                        self.inspect_text(path, v, &format!("{pointer}/{escaped}"), movement);
                    }
                }
                _ => {}
            }
        }

        fn inspect_documents(&mut self) {
            self.documents
                .extend(self.report.scope.markdown.iter().cloned());
            for path in std::mem::take(&mut self.documents) {
                let bytes = match self.read(&path) {
                    Err(e) => {
                        self.report.problem(&path, e);
                        continue;
                    }
                    Ok(bytes) => bytes,
                };
                let Ok(text) = std::str::from_utf8(&bytes) else {
                    self.report.complete = false;
                    self.report
                        .error("invalid_markdown", &path, "Markdown is not UTF-8");
                    continue;
                };
                let start = self.report.links.len();
                self.scan_markdown(&path, text, None, None);
                let links = &self.report.links[start..];
                let targets: BTreeSet<_> =
                    links.iter().filter_map(|l| l["target"].as_str()).collect();
                let missing: BTreeSet<_> = links
                    .iter()
                    .filter(|l| l["status"] == "missing")
                    .filter_map(|l| l["target"].as_str())
                    .collect();
                let referenced: usize = targets
                    .iter()
                    .filter_map(|t| self.identities.get(*t))
                    .map(Vec::len)
                    .sum();
                let total: usize = self.identities.values().map(Vec::len).sum();
                self.report.markdown.push(json!({"path":path,"local_links":links.len(),"unique_targets":targets.len(),
                "unique_missing_targets":missing.len(),"referenced_evidence":referenced,"unreferenced_evidence":total-referenced}));
            }
            for link in &mut self.report.links {
                if let Some(ids) = link["target"].as_str().and_then(|p| self.identities.get(p)) {
                    link["evidence"] = json!(ids);
                }
            }
            self.report
                .links
                .sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        }

        fn scan_markdown(
            &mut self,
            path: &str,
            text: &str,
            pointer: Option<&str>,
            movement: Option<u64>,
        ) {
            let refs = match markdown::extract_links(text) {
                Ok(refs) => refs,
                Err(e) => {
                    self.report.problem(path, e);
                    return;
                }
            };
            for link in refs {
                if self.report.links.len() >= RECORD_LIMIT {
                    self.report.problem(path, Issue::Limit);
                    break;
                }
                let (target, resolution) = match markdown::resolve_target(path, link.raw) {
                    Ok(None) => continue,
                    Ok(Some(target)) => {
                        self.targets.insert(target.clone());
                        let resolution = self.root.kind(&target);
                        (Some(target), resolution)
                    }
                    Err(e) => (None, Err(e)),
                };
                let status = match resolution {
                    Ok(Kind::File) => "resolved",
                    Err(Issue::Missing) => {
                        self.report.summary.missing_links += 1;
                        "missing"
                    }
                    Err(Issue::Unsafe) | Ok(Kind::Directory) => {
                        self.report.summary.unsafe_links += 1;
                        "unsafe"
                    }
                    Err(e) => {
                        self.report.problem(path, e);
                        "unreadable"
                    }
                };
                let mut record = json!({"path":path,"line":link.line,"column":link.column,"raw":link.raw,"target":target,
                "status":status,"image":link.image,"evidence":[]});
                if let Some(ptr) = pointer {
                    record["pointer"] = json!(ptr);
                }
                if let Some(n) = movement {
                    record["move"] = json!(n);
                }
                if matches!(status, "missing" | "unsafe") {
                    let (code, message) = if status == "missing" {
                        ("missing_link", "Local Markdown target is missing")
                    } else {
                        ("unsafe_link", "Refused an unsafe Markdown target")
                    };
                    let finding = self.report.error(code, path, message);
                    for key in ["line", "column", "pointer", "move", "target"] {
                        if let Some(value) = record.get(key) {
                            finding[key] = value.clone();
                        }
                    }
                }
                self.report.links.push(record);
            }
        }

        fn summarize(&mut self) {
            let report = &mut self.report;
            let s = &mut report.summary;
            s.attacks = report.attacks.len();
            for a in &report.attacks {
                s.children += usize::from(a.parent.is_some());
                s.journal_moves = s.journal_moves.zip(a.journal_moves).map(|(a, b)| a + b);
                match a.finish.state {
                    "valid" => s.finished += 1,
                    "absent" => s.unfinished += 1,
                    _ => s.invalid_finishes += 1,
                }
                s.units += a.units.len();
                s.stale_units += a
                    .units
                    .iter()
                    .filter(|u| u.unit_digest_state == "mismatch")
                    .count();
            }
            s.evidence_files = self.identities.len();
            s.local_links = report.links.len();
            s.unique_targets = self.targets.len();
            report.ok = report.complete && s.errors == 0;
        }
    }

    fn is_markdown(name: &str) -> bool {
        name.rsplit_once('.').is_some_and(|(_, ext)| {
            ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
        })
    }

    fn validate_unit(doc: &Value, moves: &[u64], rows: &[Value]) -> bool {
        let Some(obj) = doc.as_object() else {
            return false;
        };
        let Ok(form) = require_enum(obj, "form", UNIT_FORMS) else {
            return false;
        };
        if require_str(obj, "statement").is_err()
            || require_str(obj, "novelty").is_err()
            || moves.is_empty()
            || doc["moves"]
                .as_array()
                .is_none_or(|a| a.len() != moves.len())
        {
            return false;
        }
        let Some(costs) = doc["costs"].as_array() else {
            return false;
        };
        let mut expected = BTreeSet::new();
        for &number in moves {
            let Some(mv) = rows.iter().find(|m| m["move"].as_u64() == Some(number)) else {
                return false;
            };
            if let Some(paid) = mv["costs_paid"].as_array() {
                expected.extend(paid.iter().filter_map(Value::as_str));
            }
        }
        if costs.len() != expected.len()
            || !costs
                .iter()
                .zip(&expected)
                .all(|(c, &e)| !e.is_empty() && c.as_str().map(str::trim) == Some(e))
        {
            return false;
        }
        match form {
            "full-proof" | "second-proof" => {
                !expected.contains("object") && !expected.contains("obligations")
            }
            "algorithm" | "counterexample" => !expected.contains("constructivity"),
            _ => true,
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::{budget, compute_attack_status, unit_evidence};
    use super::*;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::path::PathBuf;
    use tempfile::TempDir;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
    const PROOF: &str = "attack/a/units/1/A.md";
    const META: &str = "attack/a/units/1/unit.json";
    const STAMP: &str = "attack/a/units/1/check-unit.json";
    const FINISH: &str = "attack/a/units/FINISHED.json";

    fn digest(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    #[derive(Debug, PartialEq)]
    struct Snapshot {
        mode: u32,
        modified: std::time::SystemTime,
        bytes: Vec<u8>,
        sha256: String,
        link: Option<PathBuf>,
    }

    fn snapshot(root: &Path) -> TestResult<BTreeMap<PathBuf, Snapshot>> {
        let mut paths = vec![PathBuf::new()];
        let mut entries = BTreeMap::new();
        while let Some(relative) = paths.pop() {
            let full = root.join(&relative);
            let meta = fs::symlink_metadata(&full)?;
            if meta.is_dir() {
                for child in fs::read_dir(&full)? {
                    paths.push(relative.join(child?.file_name()));
                }
            }
            let bytes = if meta.is_file() {
                fs::read(&full)?
            } else {
                Vec::new()
            };
            entries.insert(
                relative,
                Snapshot {
                    mode: meta.mode(),
                    modified: meta.modified()?,
                    sha256: digest(&bytes),
                    bytes,
                    link: if meta.is_symlink() {
                        Some(fs::read_link(full)?)
                    } else {
                        None
                    },
                },
            );
        }
        Ok(entries)
    }

    fn inspect(workspace: &Path, attack: &Path, request: &NativeAuditRequest) -> TestResult<Value> {
        let before = snapshot(workspace)?;
        let result = audit_native_attacks(workspace, attack, request);
        assert_eq!(before, snapshot(workspace)?);
        let report = result?;
        let human = format_native_audit_human(&report);
        assert!(human.contains(if report.ok { "PASS" } else { "FAIL" }));
        for attack in &report.attacks {
            for unit in &attack.units {
                for evidence in &unit.evidence {
                    if let Some(sha) = &evidence.file.evidence_sha256 {
                        assert!(human.contains(sha));
                    }
                }
            }
        }
        Ok(serde_json::to_value(report)?)
    }

    fn audit(workspace: &Path, request: &NativeAuditRequest) -> TestResult<Value> {
        inspect(workspace, Path::new("attack"), request)
    }

    fn build_request() -> NativeAuditRequest {
        NativeAuditRequest {
            markdown_files: [
                "attack/SEARCH_TREE.md",
                "work/COMPILATION-1.md",
                "work/COMPILATION-2.md",
                "work/CHECKPOINT.md",
            ]
            .map(String::from)
            .to_vec(),
            ..Default::default()
        }
    }

    fn write_unit(root: &Path, slug: &str, evidence: Value) -> TestResult {
        let path = root.join(format!("attack/{slug}/units/1"));
        let statement = if slug == "a" {
            "See [proof](A.md)"
        } else {
            "Result"
        };
        let raw = serde_json::to_vec(
            &json!({"form":"full-proof","statement":statement,"novelty":"new","moves":[1],"costs":[],"evidence":evidence}),
        )?;
        fs::write(path.join("unit.json"), &raw)?;
        fs::write(
            path.join("check-unit.json"),
            json!({"unit_sha256":digest(&raw)}).to_string(),
        )?;
        Ok(())
    }

    fn build_fixture() -> TestResult<TempDir> {
        let ws = tempfile::tempdir()?;
        let root = ws.path();
        for slug in ["root", "a", "b"] {
            let path = root.join("attack").join(slug);
            fs::create_dir_all(path.join("study"))?;
            fs::create_dir_all(path.join("units"))?;
            fs::write(
                path.join("problem.json"),
                r#"{"claim":"example","quadruple":{},"shape":{},"known":[]}"#,
            )?;
            if slug == "root" {
                continue;
            }
            fs::create_dir(path.join("units/1"))?;
            fs::write(path.join("parent.json"), r#"{"parent":"root"}"#)?;
            fs::write(
                path.join("openings.json"),
                r#"{"openings":[{"name":"study"}]}"#,
            )?;
            fs::write(path.join("tasks.json"), "[]")?;
            fs::write(path.join("activity.jsonl"), "{}\n")?;
            for file in [
                "LINEAGE.md",
                "study/problem.md",
                "study/study.md",
                "novelty.md",
                "units/INVENTORY.md",
                "units/1/draft.md",
                "units/1/evaluation.md",
            ] {
                fs::write(path.join(file), "text")?;
            }
            fs::write(
                path.join("units/FINISHED.json"),
                r#"{"outcome":"cashed-out","units":[1]}"#,
            )?;
        }
        fs::write(
            root.join("attack/a/journal.jsonl"),
            "\n{\"move\":1,\"output\":\"[data](units/1/data.txt)\"}\n",
        )?;
        fs::write(
            root.join("attack/b/journal.jsonl"),
            "{\"move\":1}\n\n{\"move\":2}\n",
        )?;
        fs::write(root.join(PROOF), "proof [data](data.txt)")?;
        fs::write(root.join("attack/a/units/1/data.txt"), "abc")?;
        fs::write(root.join("attack/b/units/1/B.md"), "proof B")?;
        write_unit(root, "a", json!(["units/1/A.md", "units/1/data.txt"]))?;
        write_unit(root, "b", json!(["units/1/B.md"]))?;
        fs::write(
            root.join("attack/SEARCH_TREE.md"),
            "[A](a/units/1/A.md) [again](a/units/1/A.md#proof) [B](b/units/1/B.md)",
        )?;
        for directory in ["work", "final", "intermediate"] {
            fs::create_dir(root.join(directory))?;
        }
        fs::copy(root.join(PROOF), root.join("work/ORIGINAL-A.md"))?;
        fs::write(
            root.join("work/COMPILATION-1.md"),
            "[A](../attack/a/units/1/A.md)",
        )?;
        fs::write(
            root.join("work/COMPILATION-2.md"),
            "[B](../attack/b/units/1/B.md)",
        )?;
        fs::write(
            root.join("work/CHECKPOINT.md"),
            "[A](../attack/a/units/1/A.md)",
        )?;
        Ok(ws)
    }

    fn assert_code(report: &Value, code: &str) {
        assert_eq!(report["ok"], false);
        assert!(
            report["findings"]
                .as_array()
                .is_some_and(|findings| findings.iter().any(|f| f["code"] == code)),
            "{code} was missing from {}",
            report["findings"]
        );
    }

    #[test]
    fn a01_a06_counts_occurrences_and_hashes_raw_bytes_without_a_store() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let mut request = build_request();
        let report = audit(&root, &request)?;
        assert_eq!(report["ok"], true, "{}", report["findings"]);
        assert_eq!(report["complete"], true);
        assert_eq!(report["read_only"], true);
        assert_eq!(report["command"], "math audit");
        assert_eq!(report["schema_version"], 1);
        for (name, count) in [
            ("attacks", 3),
            ("children", 2),
            ("finished", 2),
            ("unfinished", 1),
            ("journal_moves", 3),
            ("units", 2),
            ("evidence_entries", 3),
            ("evidence_files", 3),
            ("unbound_evidence", 3),
            ("local_links", 9),
            ("unique_targets", 3),
            ("errors", 0),
        ] {
            assert_eq!(report["summary"][name], count, "{name}");
        }
        let unit = &report["attacks"][0]["units"][0];
        assert_eq!(unit["unit_sha256"], digest(&fs::read(root.join(META))?));
        assert_eq!(
            unit["evidence"][0]["evidence_sha256"],
            digest(&fs::read(root.join(PROOF))?)
        );
        assert_eq!(unit["evidence"][0]["digest_state"], "not_recorded");
        assert_eq!(
            unit["evidence"][1]["evidence_sha256"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        request.slugs = vec!["a".into(), "root".into(), "root".into()];
        request.markdown_files.push("attack/SEARCH_TREE.md".into());
        let overlap = inspect(&root, &root.join("attack"), &request)?;
        assert_eq!(overlap["summary"], report["summary"]);
        assert_eq!(overlap["links"], report["links"]);
        request.slugs = vec!["a".into()];
        let one = audit(&root, &request)?;
        assert_eq!(one["summary"]["attacks"], 1);
        assert_eq!(one["summary"]["journal_moves"], 1);
        assert_eq!(one["summary"]["evidence_files"], 2);
        request.slugs = vec!["absent".into()];
        let missing = audit(&root, &request)?;
        assert_code(&missing, "missing_attack");
        assert_eq!(missing["attacks"], json!([]));
        assert_code(
            &inspect(&root, Path::new("absent"), &Default::default())?,
            "missing_attack_root",
        );
        Ok(())
    }

    #[test]
    fn a07_a10_distinguish_metadata_proof_source_and_stamp_failures() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let raw = fs::read(root.join(META))?;
        let original = fs::read(root.join(PROOF))?;
        let mut request = build_request();
        fs::write(root.join(META), [raw.as_slice(), b" "].concat())?;
        let stale = audit(&root, &request)?;
        assert_code(&stale, "unit_digest_stale");
        assert_eq!(stale["attacks"][0]["finish"]["state"], "invalid");
        assert_eq!(
            stale["attacks"][0]["units"][0]["evidence"][0]["evidence_sha256"],
            digest(&original)
        );
        fs::write(root.join(META), &raw)?;
        fs::write(root.join(PROOF), "edited [data](data.txt)")?;
        let legacy = audit(&root, &request)?;
        assert_eq!(legacy["ok"], true);
        assert_eq!(
            legacy["attacks"][0]["units"][0]["evidence"][0]["digest_state"],
            "not_recorded"
        );
        request
            .source_pairs
            .push((PROOF.into(), "work/ORIGINAL-A.md".into()));
        let source = audit(&root, &request)?;
        assert_code(&source, "source_mismatch");
        assert_eq!(source["summary"]["errors"], 1);
        request.source_pairs.clear();
        request
            .expected_digests
            .push((PROOF.into(), digest(&original)));
        let expected = audit(&root, &request)?;
        assert_code(&expected, "evidence_digest_mismatch");
        assert_eq!(expected["summary"]["errors"], 1);
        request.expected_digests.clear();
        let manifest = json!([
            {"path":"units/1/A.md","sha256":digest(&original),"size_bytes":original.len()},
            {"path":"units/1/data.txt","sha256":digest(b"abc"),"size_bytes":3}
        ]);
        let bound = json!({"unit_sha256":digest(&raw),"evidence_sha256":digest(&serde_json::to_vec(&manifest)?),"evidence_manifest":manifest});
        fs::write(root.join(STAMP), bound.to_string())?;
        let edited = audit(&root, &request)?;
        assert_code(&edited, "evidence_digest_mismatch");
        assert_eq!(edited["summary"]["stale_evidence"], 1);
        assert_eq!(edited["attacks"][0]["finish"]["state"], "invalid");
        fs::write(root.join(PROOF), original)?;
        let matched = audit(&root, &request)?;
        assert_eq!(matched["ok"], true, "{}", matched["findings"]);
        assert_eq!(
            matched["attacks"][0]["units"][0]["evidence"][0]["digest_state"],
            "match"
        );
        fs::remove_file(root.join(STAMP))?;
        for (data, code, state) in [
            (None, "missing_unit_stamp", "missing"),
            (Some("{".into()), "invalid_unit_stamp", "invalid"),
            (
                Some(json!({"unit_sha256":"0".repeat(64)}).to_string()),
                "unit_digest_stale",
                "mismatch",
            ),
        ] {
            if let Some(data) = data {
                fs::write(root.join(STAMP), data)?;
            }
            let r = audit(&root, &request)?;
            assert_code(&r, code);
            assert_eq!(r["attacks"][0]["units"][0]["unit_digest_state"], state);
            assert_eq!(r["attacks"][1]["finish"]["state"], "valid");
        }
        Ok(())
    }

    #[test]
    fn unit_evidence_stamp_schema_matches_finish_verification() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let dir = root.join("attack/a");
        let raw = fs::read(root.join(META))?;
        let validated = unit_evidence::validate_and_hash_unit_evidence(
            &dir,
            1,
            &raw,
            &serde_json::from_slice(&raw)?,
            &[json!({"move":1})],
        )?;
        let extended = unit_evidence::format_check_unit_stamp_value(&validated);
        let legacy = json!({"unit_sha256":validated.unit_sha256});
        let mut extra = extended.clone();
        extra["unknown"] = json!(true);
        let mut malformed = extended.clone();
        malformed["evidence_manifest"][0]["size_bytes"] = json!("3");
        let request = NativeAuditRequest {
            slugs: vec!["a".into()],
            ..Default::default()
        };
        for stamp in [
            json!({"unit_sha256":validated.unit_sha256, "unknown":true}),
            json!({"unit_sha256":validated.unit_sha256, "evidence_sha256":validated.evidence_sha256}),
            json!({"unit_sha256":validated.unit_sha256, "evidence_manifest":validated.evidence_manifest}),
            extra,
            malformed,
        ] {
            fs::write(root.join(STAMP), stamp.to_string())?;
            let error = unit_evidence::verify_unit_stamp_read_only(&dir, 1, true)
                .err()
                .ok_or("finish accepted an invalid stamp")?;
            assert!(error.to_string().contains("invalid_unit_stamp"));
            let report = audit(&root, &request)?;
            assert_code(&report, "invalid_unit_stamp");
            assert_eq!(
                report["attacks"][0]["units"][0]["unit_digest_state"],
                "invalid"
            );
            assert_eq!(report["attacks"][0]["finish"]["state"], "invalid");
        }
        for (stamp, state) in [(legacy, "not_recorded"), (extended, "match")] {
            fs::write(root.join(STAMP), stamp.to_string())?;
            unit_evidence::verify_unit_stamp_read_only(&dir, 1, true)?;
            let report = audit(&root, &request)?;
            assert_eq!(report["ok"], true, "{}", report["findings"]);
            assert_eq!(report["attacks"][0]["finish"]["state"], "valid");
            assert_eq!(
                report["attacks"][0]["units"][0]["evidence"][0]["digest_state"],
                state
            );
        }
        Ok(())
    }

    #[test]
    fn a11_a12_evidence_semantics_and_step_precedence() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let request = build_request();
        write_unit(&root, "a", json!("units/1/A.md"))?;
        assert_code(&audit(&root, &request)?, "invalid_evidence");
        write_unit(&root, "a", json!([]))?;
        let empty = audit(&root, &request)?;
        assert_eq!(empty["ok"], true);
        assert!(
            empty["findings"]
                .as_array()
                .is_some_and(|f| f.iter().any(|v| v["code"] == "empty_evidence"))
        );
        write_unit(&root, "a", json!(["units/1/missing", "units/1/A.md"]))?;
        assert_code(&audit(&root, &request)?, "missing_evidence");
        let step = root.join("attack/a/deterministic/run");
        fs::create_dir_all(&step)?;
        fs::write(root.join("attack/a/run"), "shadowed")?;
        fs::write(step.join("inspection.log"), "log")?;
        fs::write(step.join("proof.lean"), "source")?;
        let receipt = json!({"status":"pass","log_sha256":digest(b"log")});
        let sha = digest(&serde_json::to_vec(&receipt)?);
        fs::write(
            step.join("verification-receipt.json"),
            json!({"receipt":receipt,"receipt_sha256":sha}).to_string(),
        )?;
        fs::write(step.join("result.json"),json!({"status":"pass","log_sha256":digest(b"log"),"lean_source_digests":{"proof.lean":digest(b"source")},"verification_receipt":receipt,"receipt_sha256":sha}).to_string())?;
        write_unit(&root, "a", json!(["run", "deterministic/run/"]))?;
        let r = audit(&root, &request)?;
        assert_eq!(r["ok"], true, "{}", r["findings"]);
        assert_eq!(r["summary"]["evidence_files"], 4);
        assert_eq!(r["attacks"][0]["units"][0]["evidence"][0]["status"], "pass");
        fs::write(step.join("inspection.log"), "changed")?;
        fs::write(step.join("proof.lean"), "changed")?;
        let changed = audit(&root, &request)?;
        assert_code(&changed, "evidence_log_hash_mismatch");
        assert_code(&changed, "evidence_source_hash_mismatch");
        Ok(())
    }

    #[test]
    fn a13_a16_links_and_unsafe_paths() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let mut request = build_request();
        request.markdown_files.remove(0);
        let partial = audit(&root, &request)?;
        assert_eq!(partial["summary"]["local_links"], 6);
        assert_eq!(partial["summary"]["unique_targets"], 3);
        let checkpoint = root.join("work/CHECKPOINT.md");
        request = build_request();
        fs::write(&checkpoint, "[lost](missing.md)")?;
        let r = audit(&root, &request)?;
        assert_code(&r, "missing_link");
        assert_eq!(r["summary"]["local_links"], 9);
        assert_eq!(r["summary"]["unique_targets"], 4);
        assert_eq!(r["summary"]["missing_links"], 1);
        fs::write(root.join("work/a b.md"), "ok")?;
        fs::write(
            &checkpoint,
            concat!(
                "[Ab C]: <a b.md> 'title'\n\n",
                "é ![alt][ab   c] [Ab C][] [ab c] [one](a%20b.md?x#x \"title\")\n",
                "~~~\n[x](bad)\n~~~\n```rust\n[x](bad)\n```\n\n    [x](bad)\n",
                "<!-- [x](bad) --> ``[x](bad)`` [x](#ignored) [x](https://example.org) [x](mailto:user@example.org)\n"
            ),
        )?;
        request.markdown_files = vec!["work/CHECKPOINT.md".into()];
        let valid = audit(&root, &request)?;
        assert_eq!(valid["ok"], true, "{}", valid["findings"]);
        assert_eq!(valid["summary"]["local_links"], 7);
        let location = valid["links"]
            .as_array()
            .and_then(|links| links.iter().find(|l| l["path"] == "work/CHECKPOINT.md"))
            .ok_or("missing location")?;
        assert_eq!(location["line"], 3);
        assert_eq!(location["column"], 3);
        for path in [
            "/etc/passwd",
            "../../outside",
            "%2e%2e/out",
            "a%2fb",
            "x%00",
            "x%5c",
            "C:/bad",
            r"x\bad",
            r"\\host\bad",
            "file:a",
            "javascript:x",
            "data:text",
            "../.exactory/state",
            "../attack/.search/tree.json",
            "../verifier/verifier-key-v1.bin",
            "../research/sources/sealed/file",
        ] {
            fs::write(&checkpoint, format!("[x]({path})"))?;
            let rejected = audit(&root, &request)?;
            assert_eq!(rejected["summary"]["unsafe_links"], 1, "{path}");
            assert_eq!(rejected["ok"], false);
        }
        Ok(())
    }

    #[test]
    fn nested_links_report_resolved_and_missing_targets_at_their_original_positions() -> TestResult
    {
        let ws = unfinished_attack()?;
        let root = fs::canonicalize(ws.path())?;
        fs::write(
            root.join("attack/sample/novelty.md"),
            concat!(
                "- Evidence\n",
                "    - [problem](problem.json)\n",
                "      1. [missing](lost.md)\n",
                "         [problem](problem.json)\n\n",
                "1. More\n",
                "    1. [problem](problem.json)\n",
                "        - [missing](lost.md)\n\n",
                "Outside\n\n",
                "    [code](ignored.md)\n",
            ),
        )?;
        let report = audit(&root, &Default::default())?;
        assert_code(&report, "missing_link");
        assert_eq!(report["summary"]["local_links"], 5);
        assert_eq!(report["summary"]["missing_links"], 2);
        for (link, (line, column, status)) in report["links"]
            .as_array()
            .ok_or("missing links")?
            .iter()
            .zip([
                (2, 7, "resolved"),
                (3, 10, "missing"),
                (4, 10, "resolved"),
                (7, 8, "resolved"),
                (8, 11, "missing"),
            ])
        {
            assert_eq!(link["line"], line);
            assert_eq!(link["column"], column);
            assert_eq!(link["status"], status);
        }
        Ok(())
    }

    #[test]
    fn a17_a18_refuse_symlinks_and_special_files() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let request = build_request();
        let alias = root.join("alias");
        symlink(&root, &alias)?;
        let before = snapshot(&root)?;
        assert_code(&audit(&alias, &request)?, "unsafe_path");
        assert_eq!(before, snapshot(&root)?);
        for name in [
            "attack",
            "attack/a",
            "attack/a/units",
            META,
            STAMP,
            "attack/a/journal.jsonl",
            PROOF,
            "work/CHECKPOINT.md",
        ] {
            let path = root.join(name);
            let moved = root.join("saved");
            fs::rename(&path, &moved)?;
            symlink(&moved, &path)?;
            assert_code(&audit(&root, &request)?, "unsafe_path");
            fs::remove_file(&path)?;
            fs::rename(&moved, &path)?;
        }
        let target = root.join("work/target");
        fs::write(root.join("work/CHECKPOINT.md"), "[x](target)")?;
        symlink("nowhere", &target)?;
        assert_eq!(audit(&root, &request)?["summary"]["unsafe_links"], 1);
        fs::remove_file(&target)?;
        fs::hard_link(root.join(PROOF), &target)?;
        assert_code(&audit(&root, &request)?, "unsafe_path");
        fs::remove_file(&target)?;
        #[cfg(target_os = "linux")]
        {
            rustix::fs::mkfifoat(rustix::fs::CWD, &target, rustix::fs::Mode::RUSR)?;
            assert_eq!(audit(&root, &request)?["summary"]["unsafe_links"], 1);
            fs::remove_file(&target)?;
            let _listener = std::os::unix::net::UnixListener::bind(&target)?;
            assert_eq!(audit(&root, &request)?["summary"]["unsafe_links"], 1);
        }
        Ok(())
    }

    #[test]
    fn a19_finish_coverage_literature_and_descendants() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let request = build_request();
        let parent = root.join("attack/root");
        fs::write(
            parent.join("units/FINISHED.json"),
            r#"{"outcome":"solved-in-literature","units":[]}"#,
        )?;
        assert_code(&audit(&root, &request)?, "invalid_finish_receipt");
        fs::write(parent.join("study/problem.md"), "paper")?;
        fs::write(parent.join("novelty.md"), "known")?;
        assert_eq!(audit(&root, &request)?["summary"]["finished"], 3);
        fs::remove_file(root.join(FINISH))?;
        assert_code(&audit(&root, &request)?, "unfinished_children");
        for units in [json!([1, 1]), json!([2]), json!([])] {
            fs::write(
                root.join(FINISH),
                json!({"outcome":"cashed-out","units":units}).to_string(),
            )?;
            let r = audit(&root, &request)?;
            assert_code(&r, "invalid_finish_receipt");
            assert_eq!(r["summary"]["invalid_finishes"], 2);
        }
        fs::write(root.join(FINISH), r#"{"outcome":"cashed-out","units":[1]}"#)?;
        fs::create_dir(root.join("attack/a/units/01"))?;
        assert_code(&audit(&root, &request)?, "invalid_finish_receipt");
        fs::remove_dir(root.join("attack/a/units/01"))?;
        fs::write(root.join("attack/a/units/1/evaluation.md"), "")?;
        assert_code(&audit(&root, &request)?, "invalid_finish_receipt");
        Ok(())
    }

    #[test]
    fn stages_follow_status_and_move_budget_for_historical_journals() -> TestResult {
        let ws = unfinished_attack()?;
        let root = fs::canonicalize(ws.path())?;
        let mut early: Vec<_> = (1..=17)
            .map(|n| {
                let pass = match n {
                    1 => 1,
                    2..=9 => 2,
                    _ => 3,
                };
                json!({"move":n,"pass":pass})
            })
            .collect();
        check_stage(&root, &early, 0, true)?;
        // An inconsistent label cannot restore slots forfeited on move two.
        early[16]["pass"] = json!(1);
        check_stage(&root, &early, 0, true)?;
        let mut walsh: Vec<_> = (1..=24).map(|n| json!({"move":n,"pass":1})).collect();
        for n in 21..=24 {
            check_stage(&root, &walsh[..n], 0, n == 24)?;
        }
        walsh[0]["closes"] = json!(true);
        check_stage(&root, &walsh[..3], 0, true)?;
        Ok(())
    }

    fn unfinished_attack() -> TestResult<TempDir> {
        let ws = tempfile::tempdir()?;
        let dir = ws.path().join("attack/sample");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("problem.json"), "{}")?;
        fs::write(dir.join("openings.json"), r#"{"openings":[{"name":"A"}]}"#)?;
        Ok(ws)
    }

    fn check_stage(root: &Path, rows: &[Value], reset: usize, due: bool) -> TestResult {
        let journal = rows
            .iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>();
        fs::write(root.join("attack/sample/journal.jsonl"), &journal)?;
        let expected =
            budget::derive_move_budget(rows, None, reset, false, false, false)?.with_slug("sample");
        assert_eq!(expected.cashout_due, due);
        let status = compute_attack_status(&root.join("attack"), "sample")?;
        assert_eq!(status["budget"], json!(expected));
        let report = audit(root, &Default::default())?;
        assert_eq!(report["ok"], true, "{}", report["findings"]);
        assert_eq!(report["complete"], true);
        assert_eq!(report["attacks"][0]["stage"], status["stage"], "{journal}");
        Ok(())
    }

    #[test]
    fn array_preconditions_reset_the_failure_window() -> TestResult {
        let ws = unfinished_attack()?;
        let root = fs::canonicalize(ws.path())?;
        let rows: Vec<_> = (1..=4)
            .map(|n| json!({"move":n,"pass":1,"failure_signal_fired":true}))
            .collect();
        check_stage(&root, &rows, 0, true)?;
        fs::write(
            root.join("attack/sample/preconditions.json"),
            r#"[{"name":"A","failed_after_move":3},{"name":"B","failed_after_move":1}]"#,
        )?;
        check_stage(&root, &rows, 3, false)?;
        Ok(())
    }

    #[test]
    fn a20_no_partial_journal_counts() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        for bad in [
            b"{\"move\":1}\n{".as_slice(),
            br#"{"move":1,"move":2}"#,
            b"\xff",
        ] {
            fs::write(root.join("attack/a/journal.jsonl"), bad)?;
            let r = audit(&root, &build_request())?;
            assert_code(&r, "invalid_journal");
            assert!(r["attacks"][0]["journal_moves"].is_null());
            assert!(r["summary"]["journal_moves"].is_null());
            assert_eq!(r["complete"], false);
        }
        Ok(())
    }

    #[test]
    fn a21_replay_native_parent_and_reject_conflicts() -> TestResult {
        let ws = tempfile::tempdir()?;
        let root = fs::canonicalize(ws.path())?;
        let golden: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/v0950_golden_math_search.json"
        ))?;
        let mut tree = golden["tree_before_deliver"].clone();
        let events = tree["events"].as_array_mut().ok_or("events")?;
        events.truncate(7);
        events.swap(3, 5);
        events.swap(4, 6);
        events.truncate(6);
        let mut review = events[3].clone();
        review["payload"]["spec"]["target_id"] = json!("proposal-000002");
        review["payload"]["spec"]["reviewer"] =
            json!({"id":"review-aux","attestation_id":"review-assignment:aux"});
        review["payload"]["result"]["review_id"] = json!("review-000002");
        let mut admit = events[4].clone();
        admit["payload"]["target"] = json!("proposal-000002");
        admit["payload"]["result"] =
            json!({"account_id":"account-000002","node_id":"node-000002","slug":"aux1-v1"});
        events[5]["payload"]["spec"]["native_parent"] = json!("node-000001");
        events.extend([review, admit]);
        for (i, event) in events.iter_mut().enumerate() {
            event["sequence"] = json!(i + 1);
            event["request_id"] = json!(format!("req-{i}"));
            event["payload"]
                .as_object_mut()
                .ok_or("payload")?
                .remove("spec_digest");
        }
        for slug in ["root-v1", "aux1-v1"] {
            let dir = root.join("attack").join(slug);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("problem.json"), "{}")?;
        }
        fs::create_dir(root.join("attack/.search"))?;
        fs::write(root.join("attack/.search/tree.json"), tree.to_string())?;
        let valid = audit(&root, &Default::default())?;
        assert_eq!(valid["ok"], true, "{}", valid["findings"]);
        assert_eq!(valid["attacks"][0]["parent"], "root-v1");
        fs::write(
            root.join("attack/aux1-v1/parent.json"),
            r#"{"parent":"other"}"#,
        )?;
        assert_code(&audit(&root, &Default::default())?, "hierarchy_conflict");
        Ok(())
    }

    #[test]
    fn reject_cycles_excess_depth_incomplete_directories_and_escaped_roots() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let request = NativeAuditRequest::default();
        for path in [
            root.join("../attack"),
            root.with_file_name("other"),
            PathBuf::from("../attack"),
        ] {
            assert_code(&inspect(&root, &path, &request)?, "unsafe_path");
        }
        let attack = root.join("attack");
        fs::create_dir_all(attack.join("partial/units"))?;
        assert_code(&audit(&root, &request)?, "incomplete_attack");
        fs::remove_dir_all(attack.join("partial"))?;
        fs::write(attack.join("root/parent.json"), r#"{"parent":"a"}"#)?;
        assert_code(&audit(&root, &request)?, "native_parent_cycle");
        fs::remove_file(attack.join("root/parent.json"))?;
        for i in 0..=33 {
            let dir = attack.join(format!("sub{i}"));
            fs::create_dir(&dir)?;
            fs::write(dir.join("problem.json"), "{}")?;
            if i > 0 {
                fs::write(
                    dir.join("parent.json"),
                    json!({"parent":format!("sub{}",i-1)}).to_string(),
                )?;
            }
        }
        let deep = audit(&root, &request)?;
        assert_code(&deep, "native_nesting_depth_exceeded");
        assert_eq!(deep["summary"]["errors"], 1);
        Ok(())
    }

    #[test]
    fn reject_unsafe_records_and_check_typed_references() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let mut request = build_request();
        for name in [
            "../a",
            "/a",
            r"a\b",
            "a//b",
            "a/./b",
            ".SEARCH/tree.json",
            "C:/x",
            "x\0y",
        ] {
            write_unit(&root, "a", json!([name]))?;
            assert_code(&audit(&root, &request)?, "unsafe_path");
        }
        write_unit(&root, "a", json!(["units/1/A.md"]))?;
        request
            .source_pairs
            .push((PROOF.into(), "../forbidden".into()));
        assert_code(&audit(&root, &request)?, "unsafe_path");
        request.source_pairs.clear();
        fs::write(root.join("attack/a/journal.jsonl"),
            json!({"move":1,"steps":["missing"],"literature_pivot_check":{"note_path":"work/CHECKPOINT.md","summary":"[x](units/1/A.md)"}}).to_string())?;
        let r = audit(&root, &request)?;
        assert_code(&r, "missing_file");
        assert!(r["links"].as_array().is_some_and(|links| {
            links.iter().any(|link| {
                link["pointer"] == "/literature_pivot_check/summary" && link["move"] == 1
            })
        }));
        Ok(())
    }

    #[test]
    fn retain_file_digests_for_malformed_records_and_keep_link_checks_independent() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let request = build_request();
        let step = root.join("attack/a/deterministic/result.json");
        fs::create_dir_all(&step)?;
        fs::write(step.join("result.json"), r#"{"status":"pass"}"#)?;
        fs::write(step.join("verification-receipt.json"), "bad")?;
        write_unit(&root, "a", json!(["result.json"]))?;
        let r = audit(&root, &request)?;
        assert_code(&r, "invalid_json");
        let evidence = &r["attacks"][0]["units"][0]["evidence"][0];
        assert_eq!(evidence["status"], "pass");
        assert_eq!(evidence["companions"][0]["evidence_sha256"], digest(b"bad"));
        fs::remove_file(step.join("verification-receipt.json"))?;
        let raw = fs::read_to_string(root.join(META))?.replace("[proof](A.md)", "[proof](bad.md)");
        fs::write(root.join(META), &raw)?;
        fs::write(
            root.join(STAMP),
            json!({"unit_sha256":digest(raw.as_bytes())}).to_string(),
        )?;
        let r = audit(&root, &request)?;
        assert_code(&r, "missing_link");
        assert_eq!(r["attacks"][0]["finish"]["state"], "valid");
        Ok(())
    }

    #[test]
    fn reject_internal_workspaces_and_report_broken_tree_and_missing_evidence() -> TestResult {
        let ws = build_fixture()?;
        let root = fs::canonicalize(ws.path())?;
        let sealed = root.join(".exactory");
        fs::create_dir_all(sealed.join("attack"))?;
        assert_code(&audit(&sealed, &Default::default())?, "unsafe_path");
        fs::create_dir(root.join("attack/.search"))?;
        fs::write(root.join("attack/.search/tree.json"), "{}")?;
        fs::remove_file(root.join(PROOF))?;
        let r = audit(&root, &build_request())?;
        assert_code(&r, "invalid_managed_tree");
        assert_code(&r, "missing_evidence");
        assert_eq!(r["attacks"][0]["finish"]["state"], "invalid");
        Ok(())
    }

    #[test]
    fn a22_scale_with_read_only_inputs() -> TestResult {
        for (references, targets) in [(415, 106), (693, 156)] {
            let ws = tempfile::tempdir()?;
            let root = fs::canonicalize(ws.path())?;
            fs::create_dir_all(root.join("attack/root"))?;
            fs::write(root.join("attack/root/problem.json"), "{}")?;
            fs::create_dir(root.join(".exactory"))?;
            fs::write(root.join(".exactory/state"), "private")?;
            for i in 0..targets {
                fs::write(root.join(format!("{i}.md")), "[not crawled](bad)")?;
            }
            let body: String = (0..references)
                .map(|i| format!("[x]({}.md#part)\n", i % targets))
                .collect();
            fs::write(root.join("index.md"), body)?;
            let request = NativeAuditRequest {
                markdown_files: vec!["index.md".into()],
                ..Default::default()
            };
            for (relative, item) in snapshot(&root)? {
                fs::set_permissions(
                    root.join(relative),
                    fs::Permissions::from_mode(item.mode & 0o555),
                )?;
            }
            let result = audit(&root, &request);
            for (relative, item) in snapshot(&root)? {
                fs::set_permissions(
                    root.join(relative),
                    fs::Permissions::from_mode(item.mode | 0o200),
                )?;
            }
            let r = result?;
            assert_eq!(r["ok"], true, "{}", r["findings"]);
            assert_eq!(r["summary"]["local_links"], references);
            assert_eq!(r["summary"]["unique_targets"], targets);
        }
        Ok(())
    }
}
