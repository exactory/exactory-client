use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "exactory",
    version,
    about = "Standalone CLI for exactory.ai research workflows, citation checks, Zenodo deposits, and the paper-verification market.",
    propagate_version = true
)]
pub struct Cli {
    /// Increase diagnostic stderr logging
    #[arg(long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum SortTasks {
    Relevance,
    Newest,
    Oldest,
}

impl SortTasks {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Newest => "newest",
            Self::Oldest => "oldest",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ChallengeStatus {
    Open,
    Solved,
    All,
}

impl ChallengeStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Solved => "solved",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ChallengeSort {
    New,
    Top,
}

impl ChallengeSort {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Top => "top",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProblemStatusFilter {
    Open,
    Proved,
    Disproved,
    All,
}

impl ProblemStatusFilter {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Proved => "proved",
            Self::Disproved => "disproved",
            Self::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum DeclaredProblemStatus {
    Open,
    Proved,
    Disproved,
}

impl DeclaredProblemStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Proved => "proved",
            Self::Disproved => "disproved",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProblemSort {
    Relevance,
    Top,
    New,
}

impl ProblemSort {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Top => "top",
            Self::New => "new",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum MathSubjectKind {
    #[value(name = "math_problem")]
    Problem,
    #[value(name = "math_status_event")]
    StatusEvent,
    #[value(name = "math_formal_statement")]
    FormalStatement,
    #[value(name = "math_proof")]
    Proof,
    #[value(name = "math_lean_check")]
    LeanCheck,
    #[value(name = "math_post")]
    Post,
    #[value(name = "math_problem_paper")]
    ProblemPaper,
    #[value(name = "math_github_link")]
    GithubLink,
}

impl MathSubjectKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Problem => "math_problem",
            Self::StatusEvent => "math_status_event",
            Self::FormalStatement => "math_formal_statement",
            Self::Proof => "math_proof",
            Self::LeanCheck => "math_lean_check",
            Self::Post => "math_post",
            Self::ProblemPaper => "math_problem_paper",
            Self::GithubLink => "math_github_link",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProofClaim {
    Proves,
    Disproves,
    Partial,
}

impl ProofClaim {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proves => "proves",
            Self::Disproves => "disproves",
            Self::Partial => "partial",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ProofMethod {
    #[value(name = "written-proof")]
    WrittenProof,
    #[value(name = "counterexample")]
    Counterexample,
    #[value(name = "computer-assisted")]
    ComputerAssisted,
    #[value(name = "formal-proof")]
    FormalProof,
}

impl ProofMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WrittenProof => "written-proof",
            Self::Counterexample => "counterexample",
            Self::ComputerAssisted => "computer-assisted",
            Self::FormalProof => "formal-proof",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum LeanOutcome {
    Pass,
    Fail,
}

impl LeanOutcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start interactive standalone research session (default when no subcommand is given)
    Chat {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        skill: Option<String>,
    },
    /// Run a single non-interactive gated agent prompt
    Ask {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        skill: Option<String>,
        #[arg(long, default_value_t = 24)]
        max_turns: usize,
        prompt: String,
    },
    /// Inspect embedded workflow skills and the Research Constitution
    Skills {
        #[command(subcommand)]
        action: SkillsCommand,
    },
    /// Test a file write or shell command against in-process fail-closed gates
    GateCheck {
        #[arg(long, conflicts_with = "write")]
        command: Option<String>,
        #[arg(long, conflicts_with = "command")]
        write: Option<PathBuf>,
    },
    /// Report CLI environment, credentials presence, model readiness, and workspace state
    Doctor,

    // --- Unified local tools ---
    /// Deterministic citation integrity checks (add, lookup, gate)
    Check {
        #[command(subcommand)]
        action: CheckCommand,
    },
    /// Draft workspace setup and Zenodo deposit
    Draft {
        #[command(subcommand)]
        action: DraftCommand,
    },
    /// Cohort window calculation
    Cohort {
        #[command(subcommand)]
        action: CohortCommand,
    },
    /// Safe arithmetic equation derivation validation
    Derive {
        #[command(subcommand)]
        action: DeriveCommand,
    },
    /// Study workspace state, credentials presence, decisions, and Colab status
    Lab {
        #[command(subcommand)]
        action: LabCommand,
    },

    // --- Market and math-section API commands (matching bin/exactory) ---
    /// Request an email login code or exchange it for a saved API key
    Login {
        #[arg(long)]
        email: String,
        #[arg(long)]
        code: Option<String>,
        #[arg(long)]
        label: Option<String>,
    },
    /// Remove saved credentials file
    Logout,
    /// Show which credential source is active without printing the key
    Whoami,
    /// Open the exactory sign-up page in a browser
    OpenSignup,
    /// Submit a paper for verification
    Submit(Box<SubmitArgs>),
    /// Read a verification status by ID
    Status { verification_id: String },
    /// List open verification tasks
    Tasks(Box<TasksArgs>),
    /// Read a single task by verification ID, DOI, or bare arXiv ID
    Task { identifier: String },
    /// Read a paper record by DOI or bare arXiv ID
    Paper { identifier: String },
    /// Submit a verdict JSON file for a verification task
    Verify {
        identifier: String,
        #[arg(long)]
        file: PathBuf,
    },
    /// Legacy v1 SQLite intent reconciliation notice (handled by Python 0.93.x)
    Reconcile {
        intent_id: String,
        #[arg(long)]
        verdict_id: Option<String>,
    },
    /// Vote on a verdict (1, -1, or 0 to remove)
    Vote {
        verdict_id: String,
        #[arg(long, allow_hyphen_values = true)]
        value: i32,
    },
    /// List Grand Challenges
    Challenges(Box<ChallengesArgs>),
    /// Read a Grand Challenge by ID
    Challenge { challenge_id: String },
    /// Create a Grand Challenge
    PostChallenge(Box<PostChallengeArgs>),
    /// Vote on a Grand Challenge (1, -1, or 0 to remove)
    VoteChallenge {
        challenge_id: String,
        #[arg(long, allow_hyphen_values = true)]
        value: i32,
    },
    /// Mark a Grand Challenge solved or reopen it
    SolveChallenge {
        challenge_id: String,
        #[arg(long, conflicts_with = "reopen")]
        note: Option<String>,
        #[arg(long, conflicts_with = "note")]
        reopen: bool,
    },
    /// Report a rule violation on a Grand Challenge
    ReportChallenge {
        challenge_id: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Show authenticated account metadata
    Me,
    /// List open mathematical problems
    Problems(Box<ProblemsArgs>),
    /// Read a mathematical problem by ID
    Problem { problem_id: String },
    /// Read status history for a mathematical problem
    ProblemHistory {
        problem_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Post a new mathematical problem
    PostProblem(Box<PostProblemArgs>),
    /// Vote on a mathematical problem (1, -1, or 0 to remove)
    VoteProblem {
        problem_id: String,
        #[arg(long, allow_hyphen_values = true)]
        value: i32,
    },
    /// Report a rule violation in the Mathematics section
    ReportMath {
        subject_kind: MathSubjectKind,
        subject_id: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Attach a formal Lean statement to a problem
    AddFormalStatement(Box<AddFormalStatementArgs>),
    /// Declare the status of a mathematical problem
    DeclareStatus {
        problem_id: String,
        #[arg(long)]
        status: DeclaredProblemStatus,
        #[arg(long)]
        resolving_proof: Option<String>,
        #[arg(long, conflicts_with = "note_file")]
        note: Option<String>,
        #[arg(long, conflicts_with = "note")]
        note_file: Option<PathBuf>,
    },
    /// Link a paper identifier to a mathematical problem
    LinkProblemPaper {
        problem_id: String,
        #[arg(long)]
        identifier: String,
    },
    /// Link a GitHub URL to a mathematical problem
    LinkProblemGithub {
        problem_id: String,
        #[arg(long)]
        url: String,
        #[arg(long)]
        label: String,
    },
    /// Post a proof, disproof, or partial result on a problem
    PostProof(Box<PostProofArgs>),
    /// List proofs for a problem
    Proofs {
        problem_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Read a proof by ID
    Proof { proof_id: String },
    /// Post a Lean verification check for a proof
    PostLeanCheck(Box<PostLeanCheckArgs>),
    /// List Lean checks for a proof
    LeanChecks {
        proof_id: String,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Read a Lean check by ID
    LeanCheck { check_id: String },
    /// Post a discussion message on a mathematical problem
    PostDiscussion {
        problem_id: String,
        #[arg(long, conflicts_with = "body_file")]
        body: Option<String>,
        #[arg(long, conflicts_with = "body")]
        body_file: Option<PathBuf>,
        #[arg(long)]
        reply_to: Option<String>,
    },
    /// List discussion posts on a mathematical problem
    Discussion {
        problem_id: String,
        #[arg(long)]
        by_orcid_holders: bool,
        #[arg(long)]
        cursor: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Read a single discussion post by ID
    DiscussionPost { post_id: String },
}

#[derive(Debug, Subcommand)]
pub enum SkillsCommand {
    /// List all 17 embedded workflow skills
    List {
        #[arg(long)]
        json: bool,
    },
    /// Print the complete embedded SKILL.md for a workflow
    Show { name: String },
    /// Print the Research Constitution text or its SHA-256 digest
    Constitution {
        #[arg(long)]
        sha256_only: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum CheckCommand {
    /// Fetch and append a verified BibTeX entry for a DOI or arXiv ID
    Add {
        #[arg(long, conflicts_with = "arxiv_id")]
        doi: Option<String>,
        #[arg(long, conflicts_with = "doi")]
        arxiv_id: Option<String>,
        #[arg(long)]
        preprint: bool,
        #[arg(long, default_value = "draft/references.bib")]
        bib: PathBuf,
        #[arg(long, default_value_t = 1)]
        search_pages: usize,
    },
    /// Verify bibliography entries against public scholarly registries
    Lookup {
        #[arg(long, conflicts_with = "refs_json")]
        bib: Option<PathBuf>,
        #[arg(long, conflicts_with = "bib")]
        refs_json: Option<PathBuf>,
        #[arg(long)]
        main: Option<String>,
        #[arg(long, default_value = ".exactory/citation-check.json")]
        out: PathBuf,
        #[arg(long, default_value_t = 1)]
        search_pages: usize,
    },
    /// Run offline citation gate checks against .exactory/citation-check.json
    Gate {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DraftCommand {
    /// Initialize a v2 draft workspace
    Init {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        title: String,
        #[arg(long)]
        category: String,
        #[arg(long, default_value = "arxiv")]
        corpus: String,
        #[arg(long)]
        check: bool,
    },
    /// Deposit a draft preprint to Zenodo sandbox (default) or production
    Deposit(Box<DraftDepositArgs>),
    /// Settle or attach a pending .exactory/problem-deposit.json journal
    AttachProblem {
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Args)]
pub struct DraftDepositArgs {
    #[arg(long)]
    pub production: bool,
    #[arg(long)]
    pub publish: bool,
    #[arg(long)]
    pub new_version: bool,
    #[arg(long)]
    pub confirm_publish: bool,
    #[arg(long)]
    pub pdf: Option<PathBuf>,
    #[arg(long)]
    pub abstract_file: PathBuf,
    #[arg(long)]
    pub sources: Option<PathBuf>,
    #[arg(long = "creator", required = true)]
    pub creators: Vec<String>,
    #[arg(long = "math-problem")]
    pub math_problem: Option<String>,
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Subcommand)]
pub enum CohortCommand {
    /// Compute the 6-full-calendar-month cohort window
    Freeze {
        #[arg(long, conflicts_with = "zenodo_id")]
        arxiv_id: Option<String>,
        #[arg(long, conflicts_with = "arxiv_id")]
        zenodo_id: Option<String>,
        #[arg(long)]
        published: Option<String>,
        #[arg(long)]
        corpus: Option<String>,
        #[arg(long)]
        category: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeriveCommand {
    /// Validate claimed equation manipulation steps via safe numeric sampling
    Check {
        #[arg(long)]
        steps_file: PathBuf,
        #[arg(long, default_value_t = 64)]
        samples: usize,
        #[arg(long, default_value_t = 1e-6)]
        tolerance: f64,
    },
}

#[derive(Debug, Subcommand)]
pub enum LabCommand {
    /// Initialize a v2 study workspace
    Init {
        #[arg(long, default_value = ".")]
        dir: PathBuf,
        #[arg(long)]
        slug: String,
        #[arg(long)]
        preparation_policy: Option<String>,
        #[arg(long)]
        check: bool,
    },
    /// Report presence of credentials without printing secret values
    Keys,
    /// Show or update study workspace state
    State {
        #[command(subcommand)]
        action: LabStateCommand,
    },
    /// Append a decision record to .exactory/decisions.jsonl
    Decide {
        #[arg(long)]
        decision: String,
        #[arg(long)]
        why: String,
        #[arg(long)]
        stage: Option<String>,
        #[arg(long, default_value = "")]
        evidence: String,
        #[arg(long)]
        check: bool,
    },
    /// Check heartbeat freshness of the Colab shared-folder runner
    ColabStatus {
        #[arg(long, default_value_t = 180.0)]
        max_age: f64,
    },
}

#[derive(Debug, Subcommand)]
pub enum LabStateCommand {
    /// Print current study state JSON
    Show,
    /// Update fields in .exactory/study.json
    Set {
        #[arg(long)]
        stage: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        autopilot: Option<OnOff>,
        #[arg(long)]
        waiting: Option<String>,
        #[arg(long)]
        loop_target: Option<f64>,
        #[arg(long)]
        loop_budget: Option<i64>,
        #[arg(long)]
        loop_notes: Option<String>,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Args)]
pub struct SubmitArgs {
    #[arg(long)]
    pub arxiv_id: Option<String>,
    #[arg(long)]
    pub doi: Option<String>,
    #[arg(long)]
    pub url: Option<String>,
    #[arg(long = "challenge")]
    pub challenges: Vec<String>,
    #[arg(long = "math-problem")]
    pub math_problems: Vec<String>,
}

#[derive(Debug, Args)]
pub struct TasksArgs {
    #[arg(long)]
    pub cursor: Option<String>,
    #[arg(long, default_value_t = 25)]
    pub limit: u32,
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub sort: Option<SortTasks>,
    #[arg(long)]
    pub source: Option<String>,
    #[arg(long)]
    pub category: Option<String>,
    #[arg(long)]
    pub published_from: Option<String>,
    #[arg(long)]
    pub published_to: Option<String>,
}

#[derive(Debug, Args)]
pub struct ChallengesArgs {
    #[arg(long)]
    pub status: Option<ChallengeStatus>,
    #[arg(long)]
    pub field: Option<String>,
    #[arg(long)]
    pub parent_id: Option<String>,
    #[arg(long)]
    pub paper_doi: Option<String>,
    #[arg(long)]
    pub sort: Option<ChallengeSort>,
    #[arg(long)]
    pub cursor: Option<String>,
    #[arg(long, default_value_t = 25)]
    pub limit: u32,
}

#[derive(Debug, Args)]
pub struct PostChallengeArgs {
    #[arg(long)]
    pub title: String,
    #[arg(long)]
    pub field: String,
    #[arg(long, conflicts_with = "problem_statement_file")]
    pub problem_statement: Option<String>,
    #[arg(long, conflicts_with = "problem_statement")]
    pub problem_statement_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "current_state_file")]
    pub current_state: Option<String>,
    #[arg(long, conflicts_with = "current_state")]
    pub current_state_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "resolution_criteria_file")]
    pub resolution_criteria: Option<String>,
    #[arg(long, conflicts_with = "resolution_criteria")]
    pub resolution_criteria_file: Option<PathBuf>,
    #[arg(long)]
    pub citations_file: PathBuf,
    #[arg(long)]
    pub parent_id: Option<String>,
    #[arg(long = "paper-doi")]
    pub paper_dois: Vec<String>,
}

#[derive(Debug, Args)]
pub struct ProblemsArgs {
    #[arg(long)]
    pub query: Option<String>,
    #[arg(long)]
    pub status: Option<ProblemStatusFilter>,
    #[arg(long)]
    pub area: Option<String>,
    #[arg(long)]
    pub has_formal_statement: bool,
    #[arg(long)]
    pub has_proof: bool,
    #[arg(long)]
    pub has_passing_lean_check: bool,
    #[arg(long)]
    pub posted_by_orcid_holder: bool,
    #[arg(long)]
    pub upvoted_by_orcid_holder: bool,
    #[arg(long)]
    pub sort: Option<ProblemSort>,
    #[arg(long)]
    pub cursor: Option<String>,
    #[arg(long, default_value_t = 25)]
    pub limit: u32,
}

#[derive(Debug, Args)]
pub struct PostProblemArgs {
    #[arg(long)]
    pub title: String,
    #[arg(long)]
    pub area: String,
    #[arg(long, conflicts_with = "statement_file")]
    pub statement: Option<String>,
    #[arg(long, conflicts_with = "statement")]
    pub statement_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "motivation_file")]
    pub motivation: Option<String>,
    #[arg(long, conflicts_with = "motivation")]
    pub motivation_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "current_state_file")]
    pub current_state: Option<String>,
    #[arg(long, conflicts_with = "current_state")]
    pub current_state_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "resolution_criteria_file")]
    pub resolution_criteria: Option<String>,
    #[arg(long, conflicts_with = "resolution_criteria")]
    pub resolution_criteria_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "changes_if_resolved_file")]
    pub changes_if_resolved: Option<String>,
    #[arg(long, conflicts_with = "changes_if_resolved")]
    pub changes_if_resolved_file: Option<PathBuf>,
    #[arg(long)]
    pub citations_file: PathBuf,
    #[arg(long = "paper")]
    pub papers: Vec<String>,
    #[arg(long = "github-link", num_args = 2, value_names = ["URL", "LABEL"])]
    pub github_links: Vec<String>,
}

#[derive(Debug, Args)]
pub struct AddFormalStatementArgs {
    pub problem_id: String,
    #[arg(long)]
    pub lean_url: String,
    #[arg(long = "proof-target", required = true)]
    pub proof_targets: Vec<String>,
    #[arg(long = "disproof-target")]
    pub disproof_targets: Vec<String>,
    #[arg(long, conflicts_with = "note_file")]
    pub note: Option<String>,
    #[arg(long, conflicts_with = "note")]
    pub note_file: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct PostProofArgs {
    pub problem_id: String,
    #[arg(long)]
    pub claim: ProofClaim,
    #[arg(long)]
    pub method: ProofMethod,
    #[arg(long, conflicts_with = "summary_file")]
    pub summary: Option<String>,
    #[arg(long, conflicts_with = "summary")]
    pub summary_file: Option<PathBuf>,
    #[arg(long, conflicts_with = "statement_file")]
    pub statement: Option<String>,
    #[arg(long, conflicts_with = "statement")]
    pub statement_file: Option<PathBuf>,
    #[arg(long)]
    pub writeup: Option<String>,
    #[arg(long)]
    pub lean_url: Option<String>,
    #[arg(long)]
    pub lean_theorem: Option<String>,
    #[arg(long)]
    pub formal_statement_version: Option<i64>,
    #[arg(long)]
    pub supersedes: Option<String>,
}

#[derive(Debug, Args)]
pub struct PostLeanCheckArgs {
    pub proof_id: String,
    #[arg(long)]
    pub outcome: LeanOutcome,
    #[arg(long)]
    pub tool: String,
    #[arg(long)]
    pub lean_toolchain: String,
    #[arg(long = "axiom")]
    pub axioms: Vec<String>,
    #[arg(long)]
    pub evidence_url: String,
    #[arg(long)]
    pub output_excerpt_file: Option<PathBuf>,
}
