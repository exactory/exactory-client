use crate::fs_atomic::compute_sha256_hex;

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
}
