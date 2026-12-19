//! Ownership-aware lineage publication. The renderer supplies the Markdown and
//! includes each returned record in the output manifest's "lineage" array.
//! The manifest's objective_id and revision bind all of its records.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::{compute_sha256_hex, read_confined_regular_file};
use crate::validation::{DEFAULT_JSON_MAX_DEPTH, parse_strict_json};

pub(crate) struct LineagePublicationPlan {
    root: PathBuf,
    node_id: String,
    slug: String,
    generated_rel_path: String,
    generated_sha256: String,
    generated_bytes: Vec<u8>,
    preserved_rel_path: Option<String>,
    previous_sha256: Option<String>,
    published: OnceLock<()>,
}

impl LineagePublicationPlan {
    pub(crate) fn generated_rel_path(&self) -> &str {
        &self.generated_rel_path
    }

    pub(crate) fn build_manifest_entry(&self) -> Value {
        json!({
            "node_id": self.node_id,
            "slug": self.slug,
            "path": self.generated_rel_path(),
            "sha256": self.generated_sha256,
            "preserved_path": self.preserved_rel_path,
        })
    }
}

// Check the integration signatures while render planning and publication are
// compiled separately from the controller wiring.
type PlanLineage =
    fn(&Path, &str, &str, &[u8], Option<&Value>) -> CoreResult<LineagePublicationPlan>;
const _: PlanLineage = plan_node_lineage_publication;
const _: fn(&LineagePublicationPlan) -> CoreResult<Value> = publish_node_lineage_plan;

fn resolve_lineage_root(root: &Path) -> CoreResult<PathBuf> {
    let absolute = std::path::absolute(root).map_err(|err| CoreError::format_io(root, err))?;
    // Use the controller's ancestor policy, including system-owned macOS
    // compatibility links. All subsequent operations use the physical root.
    super::reject_intermediate_symlinks_on_verifier_path(&absolute)
        .map_err(|_| CoreError::Validation("refusing unsafe ancestor of lineage root".into()))?;
    if !fs::symlink_metadata(&absolute)
        .map_err(|e| CoreError::format_io(root, e))?
        .is_dir()
    {
        return Err(CoreError::Validation(
            "lineage root must be a real directory".into(),
        ));
    }
    fs::canonicalize(&absolute).map_err(|err| CoreError::format_io(root, err))
}

fn read_lineage_digest(root: &Path, path: &str) -> CoreResult<Option<String>> {
    Ok(read_confined_regular_file(root, path)?.map(|bytes| compute_sha256_hex(&bytes)))
}

// A supplied manifest alone is not proof of ownership. Check the latest
// committed render result so a stale, edited or uncommitted projection cannot
// authorize replacement. Legacy manifests contain only filenames.
fn has_verified_ownership(
    root: &Path,
    node_id: &str,
    slug: &str,
    path: &str,
    digest: &str,
    manifest: &Value,
) -> CoreResult<bool> {
    let Some(rows) = manifest.get("lineage").and_then(Value::as_array) else {
        return Ok(false);
    };
    let mut matches = rows
        .iter()
        .filter(|row| row["node_id"] == node_id || row["path"] == path);
    let Some(row) = matches.next() else {
        return Ok(false);
    };
    if matches.next().is_some()
        || row["node_id"] != node_id
        || row["slug"] != slug
        || row["path"] != path
        || row["sha256"] != digest
        || !row["preserved_path"].is_null()
        || manifest["schema_version"] != 1
        || !manifest["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|p| p == path))
        || !manifest["objective_id"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
        || !manifest["revision"].as_u64().is_some_and(|r| r > 0)
    {
        return Ok(false);
    }
    let Some(raw) = read_confined_regular_file(root, ".search/tree.json")? else {
        return Ok(false);
    };
    let Some(tree) = std::str::from_utf8(&raw)
        .ok()
        .and_then(|s| parse_strict_json(s, DEFAULT_JSON_MAX_DEPTH).ok())
    else {
        return Ok(false);
    };
    let latest = tree["events"].as_array().and_then(|events| {
        events
            .iter()
            .rev()
            .find(|ev| ev["payload"]["command"] == "render")
    });
    Ok(tree["schema_version"] == 1
        && tree["objective_id"] == manifest["objective_id"]
        && latest.is_some_and(|ev| {
            ev["sequence"] == manifest["revision"] && &ev["payload"]["result"] == manifest
        }))
}

pub(crate) fn plan_node_lineage_publication(
    attack_root: &Path,
    node_id: &str,
    slug: &str,
    generated_bytes: &[u8],
    prior_manifest: Option<&Value>,
) -> CoreResult<LineagePublicationPlan> {
    super::validate_slug(slug)?;
    super::validate_slug(node_id)?;
    let root = resolve_lineage_root(attack_root)?;
    let local = format!("{slug}/LINEAGE.md");
    let previous = read_lineage_digest(&root, &local)?;
    let preserve = match (&previous, prior_manifest) {
        (None, _) => false,
        (Some(sha), Some(manifest)) => {
            !has_verified_ownership(&root, node_id, slug, &local, sha, manifest)?
        }
        (Some(_), None) => true,
    };
    let (generated_rel_path, previous_sha256, preserved_rel_path) = if preserve {
        let view = format!(".search/views/lineage/{node_id}.md");
        let existing = read_lineage_digest(&root, &view)?;
        (view, existing, Some(local))
    } else {
        (local, previous, None)
    };
    Ok(LineagePublicationPlan {
        root,
        node_id: node_id.into(),
        slug: slug.into(),
        generated_rel_path,
        previous_sha256,
        preserved_rel_path,
        published: OnceLock::new(),
        generated_sha256: compute_sha256_hex(generated_bytes),
        generated_bytes: generated_bytes.to_vec(),
    })
}

fn needs_publication(plan: &LineagePublicationPlan) -> CoreResult<bool> {
    if resolve_lineage_root(&plan.root)? != plan.root {
        return Err(CoreError::Validation(
            "lineage root changed after planning".into(),
        ));
    }
    if let Some(path) = &plan.preserved_rel_path
        && read_lineage_digest(&plan.root, path)?.is_none()
    {
        return Err(CoreError::Validation(
            "preserved lineage disappeared after planning".into(),
        ));
    }
    let current = read_lineage_digest(&plan.root, plan.generated_rel_path())?;
    // Matching bytes alone cannot distinguish a concurrent creation from
    // a successful retry of this plan.
    if current.as_ref() == Some(&plan.generated_sha256)
        && (current == plan.previous_sha256 || plan.published.get().is_some())
    {
        return Ok(false);
    }
    if current != plan.previous_sha256 {
        return Err(CoreError::Validation(
            "lineage destination changed after planning".into(),
        ));
    }
    Ok(true)
}

pub(crate) fn publish_node_lineage_plan(plan: &LineagePublicationPlan) -> CoreResult<Value> {
    if needs_publication(plan)? {
        let mut salt = [0u8; 16];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut salt)
            .map_err(|_| CoreError::Validation("cannot allocate lineage staging name".into()))?;
        let temp = format!(".lineage-{}.tmp", hex::encode(salt));
        publish_atomic_view(plan, &temp)?;
        let _ = plan.published.set(());
    }
    Ok(plan.build_manifest_entry())
}

#[cfg(unix)]
fn publish_atomic_view(plan: &LineagePublicationPlan, temp: &str) -> CoreResult<()> {
    use rustix::fs::{AtFlags, CWD, Mode, OFlags, linkat, mkdirat, openat, renameat, unlinkat};
    use rustix::io::Errno;
    use std::io::Write;

    let path = plan.root.join(plan.generated_rel_path());
    let io_error = |err: Errno| CoreError::format_io(&path, err.into());
    let dir_flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut dir = openat(CWD, "/", dir_flags, Mode::empty()).map_err(io_error)?;
    for part in plan.root.iter().skip(1) {
        dir = openat(&dir, part, dir_flags, Mode::empty()).map_err(io_error)?;
    }
    let (parent, name) = plan
        .generated_rel_path()
        .rsplit_once('/')
        .ok_or_else(|| CoreError::Validation("missing lineage parent".into()))?;
    for part in parent.split('/') {
        match mkdirat(&dir, part, Mode::from_raw_mode(0o700)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(err) => return Err(io_error(err)),
        }
        dir = openat(&dir, part, dir_flags, Mode::empty()).map_err(io_error)?;
    }
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let mut file = fs::File::from(openat(&dir, temp, flags, Mode::RUSR).map_err(io_error)?);
    let result = (|| {
        file.write_all(&plan.generated_bytes)
            .and_then(|()| file.sync_all())
            .map_err(|err| CoreError::format_io(&path, err))?;
        if !needs_publication(plan)? {
            return Ok(());
        }
        if plan.previous_sha256.is_some() {
            renameat(&dir, temp, &dir, name).map_err(io_error)
        } else {
            // Link the complete staged file without replacing a concurrent creation.
            linkat(&dir, temp, &dir, name, AtFlags::empty()).map_err(io_error)
        }
    })();
    let _ = unlinkat(&dir, temp, AtFlags::empty());
    result?;
    let _ = rustix::fs::fsync(&dir);
    Ok(())
}

#[cfg(not(unix))]
fn publish_atomic_view(plan: &LineagePublicationPlan, temp: &str) -> CoreResult<()> {
    use std::io::Write;
    let path = plan.root.join(plan.generated_rel_path());
    let parent = path
        .parent()
        .ok_or_else(|| CoreError::Validation("missing lineage parent".into()))?;
    fs::create_dir_all(parent).map_err(|e| CoreError::format_io(parent, e))?;
    let stage = parent.join(temp);
    let mut file = fs::File::create_new(&stage).map_err(|err| CoreError::format_io(&stage, err))?;
    let result = (|| {
        file.write_all(&plan.generated_bytes)
            .and_then(|()| file.sync_all())
            .map_err(|err| CoreError::format_io(&stage, err))?;
        drop(file);
        if !needs_publication(plan)? {
            return Ok(());
        }
        if plan.previous_sha256.is_some() {
            fs::rename(&stage, &path)
        } else {
            fs::hard_link(&stage, &path)
        }
        .map_err(|err| CoreError::format_io(&path, err))
    })();
    let _ = fs::remove_file(&stage);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;
    use std::fs;
    use tempfile::tempdir;

    const LOCAL: &str = "demo/LINEAGE.md";
    const VIEW: &str = ".search/views/lineage/node-000002.md";
    const AUTHORED: &[u8] = b"# Lineage for `demo`\r\n\r\noriginal\xff\n";
    const GENERATED: &[u8] = b"# Lineage for `demo`\n\n- Predecessor: `first`\n";
    type TestResult = Result<(), Box<dyn Error>>;

    fn plan(root: &Path, prior: Option<&Value>) -> CoreResult<LineagePublicationPlan> {
        plan_node_lineage_publication(root, "node-000002", "demo", GENERATED, prior)
    }

    fn write_authored(root: &Path) -> std::io::Result<()> {
        fs::create_dir_all(root.join("demo"))?;
        fs::write(root.join(LOCAL), AUTHORED)
    }

    fn record_render(root: &Path, row: Value) -> Result<Value, Box<dyn Error>> {
        let manifest = json!({
            "schema_version":1, "objective_id":"objective-1", "revision":2,
            "files":[row["path"],"SEARCH_TREE.md"], "lineage":[row]
        });
        fs::create_dir_all(root.join(".search"))?;
        fs::write(
            root.join(".search/tree.json"),
            serde_json::to_vec(&json!({
                "schema_version":1,"objective_id":"objective-1","events":[
                    {"sequence":1,"payload":{"command":"init"}},
                    {"sequence":2,"payload":{"command":"render","result":manifest}}
                ]
            }))?,
        )?;
        fs::write(
            root.join(".search/output-views.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        Ok(manifest)
    }

    #[test]
    fn l01_preserves_authored_bytes_even_with_generated_heading() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        write_authored(&root)?;
        let p = plan(&root, None)?;
        assert_eq!(p.preserved_rel_path.as_deref(), Some(LOCAL));
        let row = publish_node_lineage_plan(&p)?;
        assert_eq!(row["preserved_path"], LOCAL);
        assert_eq!(fs::read(root.join(LOCAL))?, AUTHORED);
        Ok(())
    }

    #[test]
    fn l02_reports_actual_view_link_and_digest_for_logical_predecessor() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        write_authored(&root)?;
        let p = plan(&root, None)?;
        assert_eq!(p.generated_rel_path, VIEW);
        assert_eq!(p.generated_sha256, compute_sha256_hex(GENERATED));
        let row = publish_node_lineage_plan(&p)?;
        assert_eq!(row["path"], VIEW);
        assert_eq!(row["sha256"], p.generated_sha256);
        assert_eq!(row["node_id"], "node-000002");
        assert_eq!(fs::read(root.join(VIEW))?, GENERATED);
        Ok(())
    }

    #[test]
    fn l03_creates_then_refreshes_only_the_committed_generated_file() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        let initial = plan_node_lineage_publication(&root, "node-000002", "demo", b"old", None)?;
        assert_eq!(initial.generated_rel_path, LOCAL);
        let manifest = record_render(&root, publish_node_lineage_plan(&initial)?)?;
        assert_eq!(fs::read(root.join(LOCAL))?, b"old");
        let p = plan(&root, Some(&manifest))?;
        assert!(p.preserved_rel_path.is_none());
        assert_eq!(publish_node_lineage_plan(&p)?["path"], LOCAL);
        assert_eq!(fs::read(root.join(LOCAL))?, GENERATED);
        assert!(!root.join(VIEW).exists());
        Ok(())
    }

    #[test]
    fn l04_repeated_publication_keeps_one_view_and_leaves_authorship_alone() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        write_authored(&root)?;
        let first = publish_node_lineage_plan(&plan(&root, None)?)?;
        let manifest = record_render(&root, first.clone())?;
        let before = fs::metadata(root.join(VIEW))?;
        let p = plan(&root, Some(&manifest))?;
        assert_eq!(publish_node_lineage_plan(&p)?, first);
        assert_eq!(fs::read(root.join(LOCAL))?, AUTHORED);
        assert_eq!(fs::read(root.join(VIEW))?, GENERATED);
        assert_eq!(
            fs::metadata(root.join(VIEW))?.modified()?,
            before.modified()?
        );
        Ok(())
    }

    #[test]
    fn l05_preserves_edits_before_and_after_planning() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        let initial = plan_node_lineage_publication(&root, "node-000002", "demo", b"old", None)?;
        let prior = record_render(&root, publish_node_lineage_plan(&initial)?)?;
        let p = plan(&root, Some(&prior))?;
        fs::remove_file(root.join(LOCAL))?;
        write_authored(&root)?;
        assert!(publish_node_lineage_plan(&p).is_err());
        let replanned = plan(&root, Some(&prior))?;
        assert_eq!(publish_node_lineage_plan(&replanned)?["path"], VIEW);
        assert_eq!(fs::read(root.join(LOCAL))?, AUTHORED);
        Ok(())
    }

    #[test]
    fn l06_rejects_stale_forged_or_incomplete_ownership() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        write_authored(&root)?;
        let row = json!({"path":LOCAL,"slug":"demo","node_id":"node-000002","sha256":compute_sha256_hex(AUTHORED),"preserved_path":null});
        let mut other = row.clone();
        other["node_id"] = json!("other");
        let prior = record_render(&root, other)?;
        let mut forged = prior.clone();
        forged["lineage"][0] = row.clone();
        let mut stale = forged.clone();
        stale["revision"] = json!(1);
        for invalid in [json!({"files":[LOCAL]}), prior, forged, stale] {
            assert_eq!(plan(&root, Some(&invalid))?.generated_rel_path, VIEW);
        }
        // Even equal bytes do not prove ownership without a pinned digest.
        fs::write(root.join(LOCAL), GENERATED)?;
        assert_eq!(plan(&root, None)?.generated_rel_path, VIEW);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn l07_rejects_unsafe_destinations_and_concurrent_creation() -> TestResult {
        use std::os::unix::fs::symlink;
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        let outside = tempdir()?;
        let p = plan(&root, None)?;
        write_authored(&root)?;
        assert!(publish_node_lineage_plan(&p).is_err());
        assert_eq!(fs::read(root.join(LOCAL))?, AUTHORED);
        // Equal content from a concurrent creator cannot confer ownership.
        fs::write(root.join(LOCAL), GENERATED)?;
        assert!(publish_node_lineage_plan(&p).is_err());
        fs::remove_file(root.join(LOCAL))?;
        symlink(outside.path().join("victim"), root.join(LOCAL))?;
        assert!(plan(&root, None).is_err());
        fs::remove_file(root.join(LOCAL))?;
        assert!(
            std::process::Command::new("mkfifo")
                .arg(root.join(LOCAL))
                .status()?
                .success()
        );
        assert!(plan(&root, None).is_err());
        fs::remove_file(root.join(LOCAL))?;
        fs::remove_dir(root.join("demo"))?;
        symlink(outside.path(), root.join("demo"))?;
        assert!(plan(&root, None).is_err());
        assert!(publish_node_lineage_plan(&p).is_err());
        assert!(!outside.path().join("LINEAGE.md").exists());
        fs::remove_file(root.join("demo"))?;
        write_authored(&root)?;
        let separate = plan(&root, None)?;
        symlink(outside.path(), root.join(".search"))?;
        assert!(plan(&root, None).is_err());
        assert!(publish_node_lineage_plan(&separate).is_err());
        assert!(!outside.path().join("views").exists());
        assert!(
            plan_node_lineage_publication(&root, "../escape", "demo", GENERATED, None).is_err()
        );
        assert!(
            plan_node_lineage_publication(&root, "node-1", "../escape", GENERATED, None).is_err()
        );
        Ok(())
    }

    #[test]
    fn l08_identical_retry_repairs_interrupted_publication() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        write_authored(&root)?;
        let p = plan(&root, None)?;
        fs::create_dir(root.join(".search"))?;
        fs::write(root.join(".search/views"), b"obstruction")?;
        assert!(publish_node_lineage_plan(&p).is_err());
        fs::remove_file(root.join(".search/views"))?;
        let row = publish_node_lineage_plan(&p)?;
        assert_eq!(publish_node_lineage_plan(&p)?, row);
        assert_eq!(fs::read(root.join(LOCAL))?, AUTHORED);
        assert_eq!(fs::read(root.join(VIEW))?, GENERATED);
        Ok(())
    }

    #[test]
    fn l09_check_does_not_create_or_modify_controller_or_node_files() -> TestResult {
        let tmp = tempdir()?;
        let root = tmp.path().canonicalize()?;
        let _ = plan(&root, None)?;
        assert_eq!(fs::read_dir(&root)?.count(), 0);
        write_authored(&root)?;
        let prior = record_render(&root, json!({"path":VIEW}))?;
        let paths = [
            LOCAL,
            ".search/tree.json",
            ".search/output-views.json",
            ".search/writer-runtime.json",
            "SEARCH_TREE.md",
        ];
        fs::write(root.join(paths[3]), b"identity")?;
        fs::write(root.join(paths[4]), b"tree")?;
        let snapshot = || {
            paths
                .iter()
                .map(|p| fs::read(root.join(p)))
                .collect::<std::io::Result<Vec<_>>>()
        };
        let before = snapshot()?;
        let _ = plan(&root, Some(&prior))?;
        assert_eq!(snapshot()?, before);
        assert!(!root.join(".search/views").exists());
        Ok(())
    }
}
