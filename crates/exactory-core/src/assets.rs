use serde_json::{Map, Value};

use crate::error::{CoreError, CoreResult};
use crate::fs_atomic::compute_sha256_hex;
use crate::problem::{
    ADMISSION_ITEMS, NON_ADMISSION_ITEMS, PROBLEM_CHECKS, RUBRIC_CRITERIA, RUBRIC_GROUNDS,
};
use crate::problem_v8::{PROBLEM_CHECKS_V8, is_problem_review_v8};
use crate::review::{ACCOUNT_CONTEXT_NOTICE, ADJUDICATION_DISPOSITIONS, REVIEW_ROLES};

const RESEARCH_CLI_EXAMPLES_RAW_JSON: &str =
    include_str!("../../../docs/research-cli-examples.json");

const BAR_TEMPLATE_TEXT: &str = include_str!("../prompts/review/bar.txt");
const SLATE_TEMPLATE_TEXT: &str = include_str!("../prompts/review/slate.txt");
const NATIVE_MATH_TEMPLATE_TEXT: &str = include_str!("../prompts/review/native_math.txt");
const RESULT_TEMPLATE_TEXT: &str = include_str!("../prompts/review/result.txt");
const ADJUDICATOR_TEMPLATE_TEXT: &str = include_str!("../prompts/review/adjudicator.txt");

const BAR_V8_TEMPLATE_TEXT: &str = include_str!("../prompts/review/v8/bar.txt");
const SLATE_V8_TEMPLATE_TEXT: &str = include_str!("../prompts/review/v8/slate.txt");
const RESULT_V8_TEMPLATE_TEXT: &str = include_str!("../prompts/review/v8/result.txt");
const ADJUDICATOR_V8_TEMPLATE_TEXT: &str = include_str!("../prompts/review/v8/adjudicator.txt");

const GENERIC_NON_MATH_REVIEW_PROMPT_TEXT: &str = "You are an independent blind reviewer. Assess strictly the supplied JSON review packet without referencing outside files, author history, or prior assessments. Return concise JSON matching the packet contract.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedReviewPrompt {
    pub template_id: &'static str,
    pub text: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmbeddedSkill {
    pub name: &'static str,
    pub content: &'static str,
}

const EMBEDDED_SKILLS: &[EmbeddedSkill] = &[
    EmbeddedSkill {
        name: "ai-science",
        content: include_str!("../../../skills/ai-science/SKILL.md"),
    },
    EmbeddedSkill {
        name: "cohort",
        content: include_str!("../../../skills/cohort/SKILL.md"),
    },
    EmbeddedSkill {
        name: "deposit",
        content: include_str!("../../../skills/deposit/SKILL.md"),
    },
    EmbeddedSkill {
        name: "evaluate",
        content: include_str!("../../../skills/evaluate/SKILL.md"),
    },
    EmbeddedSkill {
        name: "experiment",
        content: include_str!("../../../skills/experiment/SKILL.md"),
    },
    EmbeddedSkill {
        name: "ideate",
        content: include_str!("../../../skills/ideate/SKILL.md"),
    },
    EmbeddedSkill {
        name: "init",
        content: include_str!("../../../skills/init/SKILL.md"),
    },
    EmbeddedSkill {
        name: "literature-review",
        content: include_str!("../../../skills/literature-review/SKILL.md"),
    },
    EmbeddedSkill {
        name: "login",
        content: include_str!("../../../skills/login/SKILL.md"),
    },
    EmbeddedSkill {
        name: "math-conjecturer",
        content: include_str!("../../../skills/math-conjecturer/SKILL.md"),
    },
    EmbeddedSkill {
        name: "math-section",
        content: include_str!("../../../skills/math-section/SKILL.md"),
    },
    EmbeddedSkill {
        name: "math-solver",
        content: include_str!("../../../skills/math-solver/SKILL.md"),
    },
    EmbeddedSkill {
        name: "propose-grand-challenge",
        content: include_str!("../../../skills/propose-grand-challenge/SKILL.md"),
    },
    EmbeddedSkill {
        name: "status",
        content: include_str!("../../../skills/status/SKILL.md"),
    },
    EmbeddedSkill {
        name: "submit",
        content: include_str!("../../../skills/submit/SKILL.md"),
    },
    EmbeddedSkill {
        name: "verify",
        content: include_str!("../../../skills/verify/SKILL.md"),
    },
    EmbeddedSkill {
        name: "write",
        content: include_str!("../../../skills/write/SKILL.md"),
    },
];

#[must_use]
pub fn get_constitution_text() -> &'static str {
    include_str!("../../../RESEARCH_CONSTITUTION.md")
}

#[must_use]
pub fn compute_constitution_sha256() -> String {
    compute_sha256_hex(get_constitution_text().as_bytes())
}

pub fn build_review_role_prompt(role: &str) -> CoreResult<RenderedReviewPrompt> {
    let trimmed = role.trim();
    let (template_id, template) = match trimmed {
        "bar" => ("math-review-bar-v1", BAR_TEMPLATE_TEXT),
        "slate" => ("math-review-slate-v1", SLATE_TEMPLATE_TEXT),
        "native_math" => ("math-review-native-math-v1", NATIVE_MATH_TEMPLATE_TEXT),
        "result" => ("math-review-result-v1", RESULT_TEMPLATE_TEXT),
        "adjudicator" => ("math-review-adjudicator-v1", ADJUDICATOR_TEMPLATE_TEXT),
        "manuscript" | "standalone" | "verification" => {
            ("generic-non-math-v1", GENERIC_NON_MATH_REVIEW_PROMPT_TEXT)
        }
        _ => {
            return Err(CoreError::Usage(format!(
                "unknown review role '{trimmed}' (expected one of: {})",
                REVIEW_ROLES.join(", ")
            )));
        }
    };
    let rendered = template
        .replace("{{ADMISSION_ITEMS}}", &ADMISSION_ITEMS.join(", "))
        .replace("{{NON_ADMISSION_ITEMS}}", &NON_ADMISSION_ITEMS.join(", "))
        .replace("{{RUBRIC_GROUNDS}}", &RUBRIC_GROUNDS.join(", "))
        .replace("{{RUBRIC_CRITERIA}}", &RUBRIC_CRITERIA.join(", "))
        .replace("{{PROBLEM_CHECKS}}", &PROBLEM_CHECKS.join(", "))
        .replace(
            "{{ADJUDICATION_DISPOSITIONS}}",
            &ADJUDICATION_DISPOSITIONS.join(", "),
        );
    let text = format!("{}{ACCOUNT_CONTEXT_NOTICE}", rendered.trim_end());
    let sha256 = compute_sha256_hex(text.as_bytes());
    Ok(RenderedReviewPrompt {
        template_id,
        text,
        sha256,
    })
}

pub fn build_review_role_prompt_for_protocol(
    role: &str,
    review_protocol: Option<&str>,
) -> CoreResult<RenderedReviewPrompt> {
    if !is_problem_review_v8(review_protocol) {
        return build_review_role_prompt(role);
    }
    let trimmed = role.trim();
    let (template_id, template) = match trimmed {
        "bar" => ("math-review-bar-v8", BAR_V8_TEMPLATE_TEXT),
        "slate" => ("math-review-slate-v8", SLATE_V8_TEMPLATE_TEXT),
        "result" => ("math-review-result-v8", RESULT_V8_TEMPLATE_TEXT),
        "adjudicator" => ("math-review-adjudicator-v8", ADJUDICATOR_V8_TEMPLATE_TEXT),
        _ => return build_review_role_prompt(role),
    };
    let rendered = template
        .replace("{{ADMISSION_ITEMS}}", &ADMISSION_ITEMS.join(", "))
        .replace("{{NON_ADMISSION_ITEMS}}", &NON_ADMISSION_ITEMS.join(", "))
        .replace("{{RUBRIC_GROUNDS}}", &RUBRIC_GROUNDS.join(", "))
        .replace("{{RUBRIC_CRITERIA}}", &RUBRIC_CRITERIA.join(", "))
        .replace("{{PROBLEM_CHECKS}}", &PROBLEM_CHECKS.join(", "))
        .replace("{{PROBLEM_CHECKS_V8}}", &PROBLEM_CHECKS_V8.join(", "))
        .replace(
            "{{ADJUDICATION_DISPOSITIONS}}",
            &ADJUDICATION_DISPOSITIONS.join(", "),
        );
    let text = format!("{}{ACCOUNT_CONTEXT_NOTICE}", rendered.trim_end());
    let sha256 = compute_sha256_hex(text.as_bytes());
    Ok(RenderedReviewPrompt {
        template_id,
        text,
        sha256,
    })
}

#[must_use]
pub fn list_embedded_skills() -> &'static [EmbeddedSkill] {
    EMBEDDED_SKILLS
}

#[must_use]
pub fn find_embedded_skill(name: &str) -> Option<&'static EmbeddedSkill> {
    EMBEDDED_SKILLS.iter().find(|s| s.name == name)
}

#[must_use]
pub fn extract_skill_description(skill: &EmbeddedSkill) -> String {
    for line in skill.content.lines().take(20) {
        if let Some(rest) = line.strip_prefix("description:") {
            return rest.trim().trim_matches('"').to_string();
        }
    }
    String::new()
}

fn load_research_cli_examples_map() -> CoreResult<Map<String, Value>> {
    let parsed: Value = serde_json::from_str(RESEARCH_CLI_EXAMPLES_RAW_JSON)
        .map_err(|e| CoreError::Json(format!("invalid embedded research CLI examples: {e}")))?;
    parsed.as_object().cloned().ok_or_else(|| {
        CoreError::Json("embedded research CLI examples must be a JSON object".into())
    })
}

pub fn list_research_cli_examples() -> CoreResult<Vec<String>> {
    let mut keys: Vec<String> = load_research_cli_examples_map()?
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    keys.sort();
    Ok(keys)
}

pub fn lookup_research_cli_example(operation: &str) -> CoreResult<Option<Value>> {
    let normalized = operation
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .replace('_', "-")
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok(None);
    }
    let canonical = match normalized.as_str() {
        "form-outcome" => "problem-form-outcome",
        "problem-forming" => "forming",
        other => other,
    };
    Ok(load_research_cli_examples_map()?.remove(canonical))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_constitution_and_all_seventeen_skills() {
        let digest = compute_constitution_sha256();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        let skills = list_embedded_skills();
        assert_eq!(skills.len(), 17);
        assert!(find_embedded_skill("ai-science").is_some());
        assert!(find_embedded_skill("math-conjecturer").is_some());
        assert!(find_embedded_skill("verify").is_some());
        assert!(find_embedded_skill("does-not-exist").is_none());
    }

    #[test]
    fn math_conjecturer_skill_contains_required_guidance_phrases() -> Result<(), &'static str> {
        let skill = find_embedded_skill("math-conjecturer")
            .ok_or("missing embedded math-conjecturer skill")?;
        for phrase in [
            "An attack on a stated question",
            "exact_reduction",
            "A check by two counts",
        ] {
            assert!(
                skill.content.contains(phrase),
                "math-conjecturer skill missing expected phrase: {phrase}"
            );
        }
        Ok(())
    }

    #[test]
    fn build_review_role_prompt_renders_all_eight_review_roles_and_rejects_unknown()
    -> CoreResult<()> {
        let expected = [
            ("bar", "math-review-bar-v1"),
            ("slate", "math-review-slate-v1"),
            ("native_math", "math-review-native-math-v1"),
            ("result", "math-review-result-v1"),
            ("adjudicator", "math-review-adjudicator-v1"),
            ("manuscript", "generic-non-math-v1"),
            ("standalone", "generic-non-math-v1"),
            ("verification", "generic-non-math-v1"),
        ];
        assert_eq!(REVIEW_ROLES.len(), expected.len());
        for (role, expected_template_id) in expected {
            assert!(REVIEW_ROLES.contains(&role));
            let rendered = build_review_role_prompt(role)?;
            assert_eq!(rendered.template_id, expected_template_id);
            assert!(!rendered.text.contains("{{"));
            assert!(!rendered.text.contains("}}"));
            assert!(rendered.text.ends_with(ACCOUNT_CONTEXT_NOTICE));
            assert_eq!(rendered.sha256.len(), 64);
            assert!(
                rendered
                    .sha256
                    .chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            );
            assert_eq!(
                rendered.sha256,
                compute_sha256_hex(rendered.text.as_bytes())
            );
        }
        assert_eq!(
            build_review_role_prompt("  bar  ")?,
            build_review_role_prompt("bar")?
        );

        let bar_prompt = build_review_role_prompt("bar")?;
        for token in RUBRIC_GROUNDS.iter().chain(RUBRIC_CRITERIA.iter()) {
            assert!(
                bar_prompt.text.contains(token),
                "bar prompt missing spliced token: {token}"
            );
        }

        let adjudicator_prompt = build_review_role_prompt("adjudicator")?;
        for token in ADMISSION_ITEMS
            .iter()
            .chain(ADJUDICATION_DISPOSITIONS.iter())
        {
            assert!(
                adjudicator_prompt.text.contains(token),
                "adjudicator prompt missing spliced token: {token}"
            );
        }

        let result_prompt = build_review_role_prompt("result")?;
        for token in ADMISSION_ITEMS
            .iter()
            .chain(NON_ADMISSION_ITEMS.iter())
            .chain(RUBRIC_CRITERIA.iter())
            .chain(PROBLEM_CHECKS.iter())
        {
            assert!(
                result_prompt.text.contains(token),
                "result prompt missing spliced token: {token}"
            );
        }

        for invalid in ["", "   ", "unknown_role"] {
            match build_review_role_prompt(invalid) {
                Err(CoreError::Usage(msg)) => {
                    assert!(msg.contains("unknown review role"));
                }
                other => {
                    return Err(CoreError::Validation(format!(
                        "expected Usage error for role '{invalid}', got: {other:?}"
                    )));
                }
            }
        }
        Ok(())
    }
}
