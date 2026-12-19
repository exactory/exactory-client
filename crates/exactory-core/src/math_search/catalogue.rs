//! Release-pinned strategy and entry definitions for native math search.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde_json::Value;

use crate::error::{CoreError, CoreResult};

pub(crate) struct CatalogueStrategy {
    pub name: &'static str,
    pub component: &'static str,
    pub entries: Vec<String>,
    pub precedes: Vec<String>,
    pub excludes: Vec<String>,
    pub costs: Vec<String>,
    pub questions: Vec<CatalogueQuestion>,
}

pub(crate) struct CatalogueQuestion {
    pub number: u32,
    pub required: bool,
    pub from_field: Option<String>,
    pub text: String,
}

pub(crate) const CANONICAL_SHAPE_KEYS: &[&str] = &[
    "objects",
    "quantifiers",
    "target_quantity",
    "ambient_structure",
    "symmetries",
    "configuration",
    "extremal_candidate",
    "finite_certificates",
    "monotonicity",
    "uniformity_parameter",
    "proof_shape",
    "neighbours",
    "known_bounds",
    "missing_input",
    "base_theory",
];

macro_rules! bundled_files {
    ($directory:literal, $($name:literal),+ $(,)?) => {
        &[$(($name, include_str!(concat!("../../../../skills/math-solver/", $directory, "/", $name, ".md")))),+]
    };
}

const STRATEGY_FILES: &[(&str, &str)] = bundled_files!(
    "strategies",
    "attack-the-negative-side",
    "decompose-and-parallelise",
    "ladder-the-parameter",
    "make-the-proof-constructive",
    "prove-the-barrier-first",
    "reduce-and-translate",
    "reduce-to-a-finite-computation",
    "replace-existence-with-probability",
    "solve-the-model-world-first",
    "split-structure-from-randomness",
    "strengthen-and-generalise",
    "transfer-between-finitary-and-infinitary",
    "transport-to-a-tractable-category",
    "verify-formally-with-lean4",
    "work-conditionally-then-discharge",
);

const ENTRY_FILES: &[(&str, &str)] = bundled_files!(
    "entries",
    "adjoin-the-wanted-object-by-generic-approximation",
    "attach-an-auxiliary-object-to-each-solution",
    "average-a-local-inequality-over-neighbourhoods",
    "axiomatise-the-method-and-build-a-near-miss",
    "bound-failure-by-random-restriction-and-encoding",
    "carry-the-model-argument-back",
    "certify-the-finite-residue-by-computation",
    "change-the-ambient-space",
    "choose-the-auxiliary-weight-or-certificate",
    "condition-on-the-one-missing-input",
    "consolidate-the-proof",
    "decide-the-direction-from-construction-cost",
    "declare-the-stall-and-inventory-what-stands",
    "diagonalise-against-every-candidate-under-a-guessing-principle",
    "embed-the-object-in-a-family-and-move-along-it",
    "enumerate-small-cases-to-locate-the-threshold",
    "export-the-lemma-to-sibling-problems",
    "extract-structure-from-a-hypothetical-counterexample",
    "formalise-while-fresh",
    "import-the-engine-from-an-adjacent-problem",
    "isolate-a-model-problem",
    "iterate-a-structure-versus-randomness-increment",
    "iterate-the-construction-and-bookkeep-every-candidate",
    "make-the-bound-explicit-then-attack-the-lossiest-step",
    "measure-size-by-entropy",
    "modify-the-problem-inside-the-methods-invariance",
    "optimise-the-certificate-family-numerically",
    "pin-the-extremal-candidate-first",
    "predict-the-value-and-test-it-numerically",
    "prove-the-special-case-where-the-method-is-stronger",
    "prove-the-subcritical-or-asymptotic-version-first",
    "reduce-dependent-events-to-pairwise-overlaps",
    "reduce-existence-to-one-algebraic-obstruction",
    "reduce-the-counterexample-to-a-combinatorial-principle",
    "reduce-to-finite-witnesses",
    "reduce-to-one-generating-instance",
    "relax-to-the-averaged-or-fractional-version",
    "replace-counting-by-an-algebraic-invariant",
    "revive-the-abandoned-route",
    "seed-and-amplify",
    "split-into-components-with-explicit-interfaces",
    "strengthen-the-inductive-hypothesis",
    "strengthen-the-target",
    "test-independence-under-two-opposite-axioms",
    "test-strengthenings-by-counterexample",
    "vary-the-side-parameter-the-construction-fixed",
);

// The bundled front matter uses one line per scalar or bracketed list.
struct FrontMatter {
    name: &'static str,
    fields: BTreeMap<&'static str, &'static str>,
}

impl FrontMatter {
    fn parse(name: &'static str, source: &'static str) -> Result<Self, String> {
        let mut lines = source.lines();
        if lines.next() != Some("---") {
            return Err(format!("{name} has no front matter"));
        }
        let mut fields = BTreeMap::new();
        for line in lines {
            if line == "---" {
                let front = Self { name, fields };
                if front.get_field("name")? != name {
                    return Err(format!("catalogue name differs from {name}.md"));
                }
                return Ok(front);
            }
            let (key, value) = line
                .split_once(':')
                .ok_or_else(|| format!("invalid front matter in {name}"))?;
            if fields.insert(key.trim(), value.trim()).is_some() {
                return Err(format!("duplicate {key} in {name}"));
            }
        }
        Err(format!("unterminated front matter in {name}"))
    }

    fn get_field(&self, key: &str) -> Result<&'static str, String> {
        self.fields
            .get(key)
            .copied()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{} missing {key}", self.name))
    }

    fn parse_list(&self, key: &str) -> Result<Vec<String>, String> {
        let body = self
            .get_field(key)?
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .ok_or_else(|| format!("{} has malformed {key}", self.name))?;
        if body.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut items = Vec::new();
        for item in body.split(',').map(str::trim) {
            if item.is_empty()
                || items.iter().any(|s| s == item)
                || (key == "costs" && !super::COSTS.contains(&item))
            {
                return Err(format!("{} has invalid {key} item '{item}'", self.name));
            }
            items.push(item.to_owned());
        }
        Ok(items)
    }
}

fn parse_questions(name: &str, source: &str) -> Result<Vec<CatalogueQuestion>, String> {
    let mut lines = source.lines();
    if !lines.any(|line| line == "## Precondition procedure") {
        return Err(format!("{name} missing precondition procedure"));
    }
    let mut questions = Vec::new();
    for line in lines.take_while(|line| !line.starts_with("## ")) {
        let Some((number, body)) = line.split_once(". ") else {
            continue;
        };
        let Ok(number) = number.parse::<u32>() else {
            continue;
        };
        let invalid = || format!("{name} malformed precondition question {number}");
        let (text, fields) = body
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once("(from:"))
            .ok_or_else(invalid)?;
        let (from, kind) = fields.split_once(';').ok_or_else(invalid)?;
        if number as usize != questions.len() + 1
            || text.trim().is_empty()
            || from.trim().is_empty()
        {
            return Err(invalid());
        }
        questions.push(CatalogueQuestion {
            number,
            required: match kind.trim() {
                "required" => true,
                "optional" => false,
                _ => return Err(invalid()),
            },
            from_field: Some(from.trim().into()),
            text: text.trim().into(),
        });
    }
    if !questions.iter().any(|q| q.required) {
        return Err(format!("{name} has no required questions"));
    }
    Ok(questions)
}

struct Catalogue {
    strategies: BTreeMap<String, CatalogueStrategy>,
    entries: BTreeSet<&'static str>,
}

fn parse_catalogue() -> Result<Catalogue, String> {
    let mut entries = BTreeSet::new();
    for &(name, source) in ENTRY_FILES {
        let front = FrontMatter::parse(name, source)?;
        front.get_field("move_class")?;
        front.parse_list("costs")?;
        if !entries.insert(name) {
            return Err(format!("duplicate entry {name}"));
        }
    }
    let mut strategies = BTreeMap::new();
    for &(name, source) in STRATEGY_FILES {
        let front = FrontMatter::parse(name, source)?;
        front.get_field("description")?;
        let strategy = CatalogueStrategy {
            name,
            component: front.get_field("component")?,
            entries: front.parse_list("entries")?,
            precedes: front.parse_list("precedes")?,
            excludes: front.parse_list("excludes")?,
            costs: front.parse_list("costs")?,
            questions: parse_questions(name, source)?,
        };
        if strategy.entries.is_empty()
            || strategy
                .entries
                .iter()
                .any(|e| !entries.contains(e.as_str()))
        {
            return Err(format!("{name} has missing or unknown entries"));
        }
        if strategies.insert(name.to_owned(), strategy).is_some() {
            return Err(format!("duplicate strategy {name}"));
        }
    }
    for strategy in strategies.values() {
        for other in strategy.precedes.iter().chain(&strategy.excludes) {
            if !strategies.contains_key(other) {
                return Err(format!(
                    "{} references unknown strategy {other}",
                    strategy.name
                ));
            }
        }
    }
    Ok(Catalogue {
        strategies,
        entries,
    })
}

fn load_catalogue() -> CoreResult<&'static Catalogue> {
    static CATALOGUE: OnceLock<Result<Catalogue, String>> = OnceLock::new();
    CATALOGUE
        .get_or_init(parse_catalogue)
        .as_ref()
        .map_err(|err| CoreError::Validation(err.clone()))
}

pub(crate) fn load_bundled_catalogue() -> CoreResult<&'static BTreeMap<String, CatalogueStrategy>> {
    Ok(&load_catalogue()?.strategies)
}

/// Includes harness entries which no strategy dispatches.
pub fn is_known_catalogue_entry(entry: &str) -> bool {
    load_catalogue().is_ok_and(|catalogue| catalogue.entries.contains(entry))
}

pub(super) fn is_valid_strategy_name(name: &str) -> bool {
    // The name also supplies the file stem of study/<strategy>.md.
    name.trim() == name && !name.contains('\0') && super::is_valid_step_dir_name(name)
}

/// Explicit declarations restrict a built-in strategy and define a custom one.
pub fn validate_strategy_entry_dispatch(
    strategy: &str,
    entry: &str,
    opening_entries: Option<&[String]>,
) -> CoreResult<()> {
    let builtin = load_bundled_catalogue()?.get(strategy);
    let declared = match opening_entries {
        Some(entries) => {
            entries.iter().all(|e| !e.trim().is_empty()) && entries.iter().any(|e| e == entry)
        }
        None => builtin.is_some(),
    };
    if !is_valid_strategy_name(strategy)
        || !declared
        || builtin.is_some_and(|s| !s.entries.iter().any(|e| e == entry))
    {
        return Err(CoreError::Validation(format!(
            "entry '{entry}' is not declared for strategy '{strategy}'"
        )));
    }
    Ok(())
}

pub(crate) fn resolve_problem_dotted_path<'a>(
    problem: &'a Value,
    dotted: &str,
) -> Option<&'a Value> {
    dotted.split('.').try_fold(problem, |value, key| {
        if key.is_empty() || key.trim() != key {
            return None;
        }
        value.as_object()?.get(key)
    })
}

/// A trigger needs settled text. A planning citation only needs an existing field.
pub fn validate_trigger_feature(problem: &Value, feature: &str) -> CoreResult<()> {
    let value = resolve_problem_dotted_path(problem, feature)
        .and_then(Value::as_str)
        .map(str::trim);
    if !value.is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown")) {
        return Err(CoreError::Validation(format!(
            "trigger feature '{feature}' must cite settled text in problem.json"
        )));
    }
    Ok(())
}

pub(crate) fn validate_problem_document(
    problem: &Value,
    require_full_shape: bool,
) -> CoreResult<()> {
    let doc = super::require_obj(problem, "problem.json")?;
    super::require_str(doc, "claim")?;
    let quad = super::require_obj(&problem["quadruple"], "problem.json quadruple")?;
    super::require_str(quad, "statement")?;
    // Legacy native clients plan from a generated skeleton with a blank stage.
    if require_full_shape
        || problem["quadruple"]["stage"] != ""
        || problem["quadruple"]["direction"] != "undecided"
        || problem["quadruple"]["mode"] != "undecided"
    {
        super::require_str(quad, "stage")?;
    }
    for (key, choices) in [("direction", super::DIRECTIONS), ("mode", super::MODES)] {
        if !quad
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|v| choices.contains(&v))
        {
            return Err(CoreError::Validation(format!(
                "invalid problem.json quadruple.{key}"
            )));
        }
    }
    let shape = super::require_obj(&problem["shape"], "problem.json shape")?;
    if require_full_shape {
        for &key in CANONICAL_SHAPE_KEYS {
            if !shape.contains_key(key) {
                return Err(CoreError::Validation(format!(
                    "problem.json missing shape.{key}"
                )));
            }
        }
    }
    for (key, value) in shape {
        if !value.as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(CoreError::Validation(format!(
                "shape.{key} must be nonempty text"
            )));
        }
    }
    let known = problem["known"]
        .as_array()
        .ok_or_else(|| CoreError::Validation("problem.json missing 'known' array".into()))?;
    for (index, value) in known.iter().enumerate() {
        if !value.as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(CoreError::Validation(format!(
                "known[{index}] must be nonempty text"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn load_all_shipped_strategies_questions_and_entries() -> CoreResult<()> {
        let strategies = load_bundled_catalogue()?;
        assert_eq!(strategies.len(), 15);
        let questions: Vec<_> = strategies.values().flat_map(|s| &s.questions).collect();
        assert_eq!(questions.len(), 100);
        assert_eq!(questions.iter().filter(|q| q.required).count(), 67);
        assert!(
            questions
                .iter()
                .all(|q| q.from_field.is_some() && !q.text.is_empty())
        );
        let barrier = &strategies["prove-the-barrier-first"];
        assert_eq!(barrier.component, "direction");
        assert_eq!(barrier.precedes, ["verify-formally-with-lean4"]);
        assert!(barrier.excludes.is_empty());
        assert_eq!(
            barrier.costs,
            ["constructivity", "axioms", "object", "obligations"]
        );
        assert_eq!(barrier.questions[0].number, 1);
        assert_eq!(
            barrier.questions[0].from_field.as_deref(),
            Some("shape.known_bounds")
        );
        assert!(!barrier.questions[4].required);
        let mut entries = std::collections::BTreeSet::new();
        for strategy in strategies.values() {
            for entry in &strategy.entries {
                validate_strategy_entry_dispatch(strategy.name, entry, None)?;
                entries.insert(entry.as_str());
            }
        }
        assert_eq!(entries.len(), 44);
        entries.extend([
            "consolidate-the-proof",
            "declare-the-stall-and-inventory-what-stands",
        ]);
        assert_eq!(entries.len(), 46);
        assert!(entries.into_iter().all(is_known_catalogue_entry));
        assert!(!is_known_catalogue_entry(
            "replace-concrete-object-with-family"
        ));
        Ok(())
    }

    #[test]
    fn enforce_catalogue_and_explicit_dispatch_restrictions() -> CoreResult<()> {
        let strategy = "strengthen-and-generalise";
        let entry = "export-the-lemma-to-sibling-problems";
        validate_strategy_entry_dispatch(strategy, entry, None)?;
        validate_strategy_entry_dispatch(strategy, entry, Some(&[entry.into()]))?;
        assert!(validate_strategy_entry_dispatch(strategy, entry, Some(&[])).is_err());
        assert!(
            validate_strategy_entry_dispatch(
                strategy,
                entry,
                Some(&["strengthen-the-target".into()])
            )
            .is_err()
        );
        for other in ["seed-and-amplify", "consolidate-the-proof", "invented"] {
            assert!(validate_strategy_entry_dispatch(strategy, other, None).is_err());
            assert!(
                validate_strategy_entry_dispatch(strategy, other, Some(&[other.into()])).is_err()
            );
        }
        validate_strategy_entry_dispatch("alpha-yes", "e1", Some(&["e1".into()]))?;
        for entries in [
            None,
            Some(vec![]),
            Some(vec!["e2".into()]),
            Some(vec!["e1".into(), " ".into()]),
        ] {
            assert!(
                validate_strategy_entry_dispatch("alpha-yes", "e1", entries.as_deref()).is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn reject_disguised_builtins_and_paths_as_custom_strategy_names() {
        for strategy in [
            "strengthen-and-generalise ",
            "../outside",
            "/rooted",
            "a\\b",
        ] {
            assert!(
                validate_strategy_entry_dispatch(strategy, "e1", Some(&["e1".into()])).is_err()
            );
        }
    }

    #[test]
    fn require_settled_text_only_for_triggers() -> CoreResult<()> {
        let problem = json!({"claim": "A", "known": ["B"], "shape": {
            "objects": "graphs", "size": "unknown", "count": 4, "empty": " ", "none": null
        }});
        assert_eq!(
            resolve_problem_dotted_path(&problem, "shape.size"),
            Some(&json!("unknown"))
        );
        assert_eq!(
            resolve_problem_dotted_path(&problem, "known"),
            Some(&json!(["B"]))
        );
        validate_trigger_feature(&problem, "claim")?;
        validate_trigger_feature(&problem, "shape.objects")?;
        for path in [
            "",
            " ",
            "shape",
            "shape.",
            ".claim",
            "shape..objects",
            "shape.scale",
            "shape.size",
            "shape.empty",
            "shape.count",
            "shape.none",
            "known",
            "known.0",
        ] {
            assert!(validate_trigger_feature(&problem, path).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn require_complete_problem_and_support_legacy_shape() -> CoreResult<()> {
        let mut problem = json!({
            "claim": "A", "quadruple": {"statement": "A", "stage": "attack", "direction": "true", "mode": "existence"},
            "shape": {"size": "finite"}, "known": []
        });
        validate_problem_document(&problem, false)?;
        assert!(validate_problem_document(&problem, true).is_err());
        assert_eq!(CANONICAL_SHAPE_KEYS.len(), 15);
        for key in CANONICAL_SHAPE_KEYS {
            problem["shape"][key] = json!("unknown");
        }
        validate_problem_document(&problem, true)?;
        for (pointer, bad) in [
            ("/claim", json!(" ")),
            ("/quadruple/statement", json!(null)),
            ("/quadruple/stage", json!("")),
            ("/quadruple/direction", json!("up")),
            ("/quadruple/mode", json!("solve")),
            ("/shape/base_theory", json!(false)),
            ("/shape/objects", json!("  ")),
            ("/known", json!([""])),
            ("/known", json!([1])),
            ("/known", json!({})),
        ] {
            let mut invalid = problem.clone();
            *invalid
                .pointer_mut(pointer)
                .ok_or_else(|| CoreError::Validation(pointer.into()))? = bad;
            assert!(
                validate_problem_document(&invalid, true).is_err(),
                "{pointer}"
            );
        }
        Ok(())
    }
}
