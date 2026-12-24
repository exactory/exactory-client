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
        agent: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long)]
        approval: Option<String>,
        #[arg(long)]
        skill: Option<String>,
    },
    /// Run a single non-interactive gated agent prompt
    Ask {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long)]
        approval: Option<String>,
        #[arg(long)]
        skill: Option<String>,
        #[arg(long, default_value_t = 24)]
        max_turns: usize,
        prompt: String,
    },
    /// Launch the interactive guided setup wizard (account, AI keys, models, approval mode, Zenodo)
    Setup,
    /// Inspect or verify live connectivity for Exactory, AI APIs, CLI exec backends, and Zenodo
    Connect {
        /// Target name (exactory, openai, anthropic, gemini, openrouter, custom, codex-cli, claude-cli, zenodo-sandbox, zenodo-production, zenodo, or all)
        target: Option<String>,
        /// Probe every configured provider and service live
        #[arg(long)]
        all: bool,
        /// Show instant local readiness without making network or subprocess calls
        #[arg(long)]
        quick: bool,
        /// Agent profile whose model and thinking level to test
        #[arg(long)]
        agent: Option<String>,
        /// Per-target probe timeout in seconds
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        /// Output machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Manage persistent CLI settings, providers, and per-agent model/thinking defaults
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Securely store, inspect, and remove API keys and tokens in the 0600 local vault
    Keys {
        #[command(subcommand)]
        action: KeysCommand,
    },
    /// Store and verify Zenodo tokens and default deposit metadata
    Zenodo {
        #[command(subcommand)]
        action: ZenodoCommand,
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
    Doctor {
        /// Probe configured API endpoints and CLI auth status without printing secrets
        #[arg(long)]
        check_auth: bool,
        /// Inspect .exactory workspace state inside this directory instead of the current directory
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Check for or install exactory CLI updates from GitHub Releases
    #[command(disable_version_flag = true)]
    Update {
        /// Check whether an eligible update is available without writing the binary
        #[arg(long)]
        check: bool,
        /// Install a specific published SemVer release version (without the exactory--v prefix)
        #[arg(long)]
        version: Option<String>,
        /// Install into <EXACTORY_PLUGIN_ROOT>/bin/exactory-native (defaults to plugin.json version)
        #[arg(long)]
        plugin_bin: bool,
        /// Confirm replacement without prompting when update_mode is ask
        #[arg(long)]
        yes: bool,
        /// Print structured JSON status output non-interactively
        #[arg(long)]
        json: bool,
        /// Internal detached background worker obeying update_mode and cooldown
        #[arg(long, hide = true)]
        background: bool,
    },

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
    /// Study workspace state, experiments, probes, and Colab runner
    Lab {
        #[command(subcommand)]
        action: LabCommand,
    },
    /// Manage shared Claude Code, Codex, and Antigravity plugin hooks and generated manifests
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Append-only v2 research store, literature, readings, gates, and claims
    Research {
        #[arg(long, global = true)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: ResearchCommand,
    },
    /// Independent blind review engine (routes, probes, assignments, stops, adjudications)
    Review {
        #[arg(long, global = true)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: ReviewCommand,
    },
    /// Native math-solver attack workspace harness and event-sourced objective controller
    Math {
        /// Attack directory, absolute or relative to the workspace
        #[arg(long, global = true, default_value = "attack")]
        attack_root: PathBuf,
        /// Workspace for relative attack roots and audit inputs (defaults to the current directory)
        #[arg(long, global = true, visible_alias = "workspace")]
        workspace_root: Option<PathBuf>,
        #[command(subcommand)]
        action: MathCommand,
    },

    // --- Market and math-section API commands (matching bin/exactory) ---
    /// Create a new Exactory account with email and password (sends a confirmation email)
    Signup {
        #[arg(long)]
        email: String,
        /// Read password from stdin instead of prompting interactively
        #[arg(long)]
        password_stdin: bool,
    },
    /// Sign in with email + password or emailed one-time code and save an API key (interactive menu when called bare)
    Login {
        #[arg(long)]
        email: Option<String>,
        #[arg(long, conflicts_with_all = ["password", "password_stdin"])]
        code: Option<String>,
        /// Prompt securely for your Exactory password to issue and save an API key
        #[arg(long, conflicts_with = "password_stdin")]
        password: bool,
        /// Read your Exactory password from stdin to issue and save an API key
        #[arg(long)]
        password_stdin: bool,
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
    /// Legacy v1 SQLite intent reconciliation notice (handled by Python exactory--v0.94.2)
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
    /// Read a mathematical problem by ID, or manage a local v2 open-problem workspace
    Problem {
        /// Remote mathematical problem ID on exactory.ai
        problem_id: Option<String>,
        /// Local v2 research workspace path (for workspace subcommands)
        #[arg(long, global = true)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<ProblemCommand>,
    },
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
    /// Verify a retained mathematical problem using GET requests only
    VerifyProblem(VerifyProblemArgs),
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
        /// Require a commit-pinned GitHub proof URL
        #[arg(long)]
        proof: bool,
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
        /// Bibliography file path (defaults to <workspace>/draft/references.bib or draft/references.bib)
        #[arg(long)]
        bib: Option<PathBuf>,
        /// Workspace directory used to resolve default bibliography path
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, default_value_t = 1)]
        search_pages: usize,
    },
    /// Verify bibliography entries against public scholarly registries
    Lookup {
        #[arg(long, conflicts_with = "refs_json")]
        bib: Option<PathBuf>,
        /// JSON array of {"bibliography": {"title": "...", "authors": [...], "doi": "...", "arxivId": "...", "hexagonId": "...", "pmid": "...", "year": 2024}} objects (for example citation-refs.json emitted by exactory problem export)
        #[arg(long, conflicts_with = "bib")]
        refs_json: Option<PathBuf>,
        /// Export directory emitted by exactory problem export (defaults --refs-json to <DIR>/citation-refs.json)
        #[arg(long, conflicts_with = "bib")]
        problem_export: Option<PathBuf>,
        #[arg(long)]
        main: Option<String>,
        /// Write default report and cache files under <DIR>/.exactory/ instead of the current directory
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Output JSON report path (defaults to <workspace>/.exactory/citation-check.json or .exactory/citation-check.json)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Positive lookup cache JSON path (defaults to <workspace>/.exactory/citation-cache.json)
        #[arg(long)]
        cache_path: Option<PathBuf>,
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
    /// Build a deterministic offline deposit ZIP archive from the v2 research store
    Package {
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        bundle: Option<String>,
        #[arg(long = "include")]
        includes: Vec<PathBuf>,
        #[arg(long)]
        workspace: Option<PathBuf>,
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
    /// Collect or resume an arXiv cohort into the v2 research store
    Collect(Box<CohortCollectArgs>),
    /// Inspect recorded cohort collections and pending partitions
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        collection_id: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct CohortCollectArgs {
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    #[arg(long, conflicts_with = "resume")]
    pub definition: Option<PathBuf>,
    #[arg(long, conflicts_with = "definition")]
    pub resume: Option<String>,
    #[arg(long)]
    pub request_id: String,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    #[arg(long)]
    pub max_requests: Option<usize>,
    #[arg(long, default_value_t = 100)]
    pub page_size: usize,
    #[arg(long)]
    pub recheck: bool,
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
    /// Execute an admitted and bound experiment script with output sealing
    Run(Box<LabRunArgs>),
    /// Run an exploratory probe script (sealing unread outputs for cycle pre-plan probes)
    Probe(Box<LabProbeArgs>),
    /// Serve Colab shared-folder schema v2 experiment jobs
    ColabServe {
        #[arg(long)]
        once: bool,
        #[arg(long)]
        poll: Option<f64>,
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Args)]
pub struct LabRunArgs {
    pub script: String,
    #[arg(long, default_value = "local")]
    pub backend: String,
    #[arg(long, default_value_t = 1800.0)]
    pub timeout: f64,
    #[arg(long, allow_hyphen_values = true)]
    pub seed: Option<i64>,
    #[arg(long)]
    pub admission: String,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Args)]
pub struct LabProbeArgs {
    #[arg(long)]
    pub id: String,
    #[arg(long)]
    pub question: String,
    #[arg(long)]
    pub script: PathBuf,
    #[arg(long = "input")]
    pub inputs: Vec<PathBuf>,
    #[arg(long, default_value = ".")]
    pub output_dir: String,
    #[arg(long, default_value_t = 300.0)]
    pub timeout: f64,
    #[arg(long, default_value = "")]
    pub observation: String,
    #[arg(long)]
    pub cycle_id: Option<String>,
    #[arg(long)]
    pub program_path: Option<String>,
    #[arg(long = "read-output")]
    pub read_outputs: Vec<String>,
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Args)]
pub struct ResearchJsonMutationArgs {
    #[arg(long)]
    pub file: PathBuf,
    #[arg(long, required_unless_present = "check")]
    pub request_id: Option<String>,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Validate the payload against the workspace without mutating the store
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Args)]
pub struct ResearchImportFulltextArgs {
    #[arg(long)]
    pub identifier: String,
    #[arg(long)]
    pub file: PathBuf,
    #[arg(long)]
    pub saved_by: String,
    #[arg(long)]
    pub obtained_from: String,
    #[arg(long)]
    pub obtained_at: String,
    #[arg(long)]
    pub statement: String,
    #[arg(long, required_unless_present = "check")]
    pub request_id: Option<String>,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Validate the local file without mutating the store
    #[arg(long)]
    pub check: bool,
    /// Record that OCR extraction was used or requested
    #[arg(long)]
    pub ocr: bool,
    /// Record that visual inspection of the supplied file is required
    #[arg(long)]
    pub visual_inspection_required: bool,
}

#[derive(Debug, Args)]
pub struct ResearchQueryArgs {
    /// Registered scholarly source ID with live queries enabled: arxiv, crossref, hexagon, or openalex (run --list-providers)
    #[arg(long, required_unless_present = "list_providers")]
    pub provider: Option<String>,
    /// Print the live-query capability of every registered source as JSON and exit
    #[arg(long)]
    pub list_providers: bool,
    /// Provider query endpoint (arxiv: atom; crossref and openalex: works; hexagon: works or atom). Defaults per provider
    #[arg(long)]
    pub endpoint: Option<String>,
    /// Free-text query (alias --query). Hexagon matches literal contiguous substrings; prefer short single tokens
    #[arg(long, visible_alias = "query")]
    pub q: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub author: Option<String>,
    #[arg(long = "abstract")]
    pub r#abstract: Option<String>,
    #[arg(long)]
    pub sponsor: Option<String>,
    #[arg(long)]
    pub identifier: Option<String>,
    #[arg(long)]
    pub tool: Option<String>,
    #[arg(long)]
    pub msc: Option<String>,
    #[arg(long)]
    pub limit: Option<u32>,
    #[arg(long)]
    pub cursor: Option<String>,
    /// Optional literature_search record identifier (defaults to request_id)
    #[arg(long)]
    pub id: Option<String>,
    /// Optional search question recorded on the captured literature_search entry
    #[arg(long)]
    pub question: Option<String>,
    /// Optional idempotency request identifier (generated from provider and timestamp when omitted)
    #[arg(long)]
    pub request_id: Option<String>,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Validate the query and build its URL without sending HTTP requests or writing the store
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Subcommand)]
pub enum ResearchCommand {
    /// Initialize a v2 append-only research store (.exactory/store-v2.json)
    Init {
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Validate target workspace without creating directories or initializing the store
        #[arg(long)]
        check: bool,
    },
    /// Show revision, record counts, and active publication bundle
    Status {
        #[arg(long)]
        summary: bool,
    },
    /// Suggest the next mechanical step for the research workspace
    Next {
        #[arg(long)]
        summary: bool,
    },
    /// Compute literature foundation counts and readiness for a profile
    Foundation {
        #[arg(long, default_value = "research")]
        profile: String,
    },
    /// Evaluate a named research gate
    Gate { action: String },
    /// Replay event log and verify every embedded artifact reference
    RecordCheck,
    /// Query stored works by case-insensitive substring terms
    PopulationQuery {
        #[arg(long = "term")]
        terms: Vec<String>,
        #[arg(long = "terms", num_args = 1..)]
        extra_terms: Vec<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        cursor: Option<usize>,
    },
    /// Acquire work metadata from arXiv, Hexagon, Crossref, DataCite, or OpenAlex
    Acquire {
        #[arg(long)]
        provider: String,
        #[arg(long)]
        identifier: String,
        #[arg(long, visible_alias = "id")]
        request_id: String,
        #[arg(long)]
        expected_revision: Option<u64>,
    },
    /// Execute a live paced scholarly source query, archive raw bytes in CAS, and record a cli_captured literature_search
    Query(Box<ResearchQueryArgs>),
    /// Import a local supplied fulltext PDF or text file with provenance
    ImportFulltext(Box<ResearchImportFulltextArgs>),
    /// Record a literature search JSON file
    Search(ResearchJsonMutationArgs),
    /// Record a single seven-field reading JSON file
    Read(ResearchJsonMutationArgs),
    /// Record a batch of 1..=100 seven-field readings from a JSON file
    ReadBatch(ResearchJsonMutationArgs),
    /// Record a critical fulltext requirement from a JSON file
    RequireFulltext(ResearchJsonMutationArgs),
    /// Record terminal source availability evidence from a JSON file
    Availability(ResearchJsonMutationArgs),
    /// Record an authorized source deferral from a JSON file
    DeferSource(ResearchJsonMutationArgs),
    /// Resume an active source deferral from a JSON file
    ResumeSource(ResearchJsonMutationArgs),
    /// Store a local file in content-addressed storage and record local_artifact
    Artifact {
        #[arg(long)]
        id: String,
        #[arg(long)]
        file: PathBuf,
        #[arg(long)]
        media_type: String,
        #[arg(long, required_unless_present = "check")]
        request_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Validate the local file and preview its artifact record without writing CAS or mutating the store
        #[arg(long)]
        check: bool,
    },
    /// Record study intent JSON object
    Intent(ResearchJsonMutationArgs),
    /// Set active study target JSON object
    Target(ResearchJsonMutationArgs),
    /// Record grand challenge positioning JSON object
    GrandChallenge(ResearchJsonMutationArgs),
    /// Record field and cohort standards JSON object
    Standards(ResearchJsonMutationArgs),
    /// Record study rationale JSON object
    Rationale(ResearchJsonMutationArgs),
    /// Record innovation analysis JSON object
    Innovation(ResearchJsonMutationArgs),
    /// Record scientific context JSON object
    Context(ResearchJsonMutationArgs),
    /// Record literature search depth plan JSON object
    Depth(ResearchJsonMutationArgs),
    /// Record prospective or retrospective strategy dossier JSON object
    Strategy(ResearchJsonMutationArgs),
    /// Record tracked study work item JSON object
    WorkItem(ResearchJsonMutationArgs),
    /// Record verified research lead JSON object
    ResearchLead(ResearchJsonMutationArgs),
    /// Record strategic workspace decision JSON object
    ResearchDecision(ResearchJsonMutationArgs),
    /// Record source impact assessment JSON object
    SourceImpact(ResearchJsonMutationArgs),
    /// Record an imported (non-prospective) execution result JSON object
    Result(ResearchJsonMutationArgs),
    /// Record a cycle assessment JSON object
    Assess(ResearchJsonMutationArgs),
    /// Record manuscript files and claim-evidence links JSON object
    Manuscript(ResearchJsonMutationArgs),
    /// Record a manuscript review JSON object (supports verified isolated same-family standing)
    ManuscriptReview(ResearchJsonMutationArgs),
    /// Record a blind manuscript impact prediction JSON object
    ManuscriptPrediction(ResearchJsonMutationArgs),
    /// Record a contribution analysis JSON object
    ContributionAnalysis(ResearchJsonMutationArgs),
    /// Record a scoped publication candidate JSON object
    PublicationScope(ResearchJsonMutationArgs),
    /// Select an existing publication_scope record as active
    SelectPublicationScope(ResearchJsonMutationArgs),
    /// Record a scoped publication review JSON object
    ScopedReview(ResearchJsonMutationArgs),
    /// Record a study resource budget JSON object (distinct from review call budgets)
    Budget(ResearchJsonMutationArgs),
    /// Record an owner-authorized gate override backed by a workspace context/ instruction file
    GateOverride(ResearchJsonMutationArgs),
    /// Refuse caller-supplied gate auto-pass (fail-closed until trusted stop ingestion exists)
    GateAutoPass(ResearchJsonMutationArgs),
    /// Record a research cycle JSON object
    Cycle(ResearchJsonMutationArgs),
    /// Record a frozen cycle_plan JSON object
    CyclePlan(ResearchJsonMutationArgs),
    /// Record an execution_admission JSON object
    Admit(ResearchJsonMutationArgs),
    /// Bind an experiment script, backend, timeout, and seed to an admission
    BindRun(ResearchJsonMutationArgs),
    /// Reconcile an interrupted execution prelaunch claim or recover terminal artifacts
    ReconcileRun(ResearchJsonMutationArgs),
    /// Record a checkpoint JSON object
    Checkpoint(ResearchJsonMutationArgs),
    /// Record a publication_bundle JSON object
    Bundle(ResearchJsonMutationArgs),
    /// Record a bundle_selection JSON object
    SelectBundle(ResearchJsonMutationArgs),
    /// Check claim dependencies against live store digests
    CheckClaims {
        #[arg(long)]
        file: PathBuf,
    },
    /// Render final/ and intermediate/ views and write .exactory/output-views.json
    Export,
    /// Print an example JSON payload for a research, problem, or review operation
    Example {
        /// Operation name (for example problem-statement or review-route)
        operation: Option<String>,
        /// List every available operation example name
        #[arg(long)]
        list: bool,
    },
}

#[derive(Debug, Args)]
pub struct ReviewProbeArgs {
    #[arg(long)]
    pub file: Option<PathBuf>,
    #[arg(long, alias = "live")]
    pub execute: bool,
    #[arg(long)]
    pub route_id: Option<String>,
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub provider: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long, required_unless_present = "check")]
    pub request_id: Option<String>,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Validate a file-mode probe payload in a dry-run workspace without mutating the store
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Args)]
pub struct ReviewRunArgs {
    #[arg(long)]
    pub file: Option<PathBuf>,
    #[arg(long, alias = "live")]
    pub execute: bool,
    #[arg(long)]
    pub assignment_id: Option<String>,
    #[arg(long)]
    pub id: Option<String>,
    #[arg(long)]
    pub provider: Option<String>,
    #[arg(long)]
    pub model: Option<String>,
    #[arg(long, required_unless_present = "check")]
    pub request_id: Option<String>,
    #[arg(long)]
    pub expected_revision: Option<u64>,
    /// Validate a file-mode review run payload in a dry-run workspace without mutating the store
    #[arg(long)]
    pub check: bool,
}

#[derive(Debug, Subcommand)]
pub enum ReviewCommand {
    /// Inspect or update the store-wide independent review call budget
    Budget {
        /// JSON file supplying max_calls, optional unlimited flag, and reason
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, conflicts_with = "unlimited")]
        max_calls: Option<u64>,
        #[arg(long, conflicts_with = "max_calls")]
        unlimited: bool,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Validate the budget update without mutating the store
        #[arg(long)]
        check: bool,
    },
    /// Register an immutable review model route
    Route {
        #[command(flatten)]
        mutation: ResearchJsonMutationArgs,
        /// Optional thinking level merged into configuration.thinking_level
        #[arg(long, value_name = "LEVEL")]
        thinking_level: Option<String>,
        /// Optional executable path merged into configuration.binary_path
        #[arg(long, value_name = "PATH")]
        binary_path: Option<PathBuf>,
    },
    /// Record or execute a live zero-tool route isolation probe
    Probe(Box<ReviewProbeArgs>),
    /// Assess verified, contaminated, or retired state for a route
    RouteAssess {
        #[arg(long)]
        route_id: String,
    },
    /// Build a blinded review packet without writing to the store
    StrategyPacket {
        #[arg(long)]
        dossier_id: Option<String>,
        #[arg(long)]
        role: String,
        #[arg(long)]
        reviewer_id: String,
        #[arg(long)]
        context_file: Option<PathBuf>,
        #[arg(long)]
        check: bool,
    },
    /// Create an immutable blind review assignment on a verified active route
    Assignment(ResearchJsonMutationArgs),
    /// Record or execute a live zero-tool blind review invocation
    Run(Box<ReviewRunArgs>),
    /// Record an imported (non-instrumented) review attempt
    Attempt(ResearchJsonMutationArgs),
    /// Record an immutable review output refusal against one of the 20 contract checks
    Refusal(ResearchJsonMutationArgs),
    /// Record a budgeted output correction after all completed attempts were refused
    OutputCorrection(ResearchJsonMutationArgs),
    /// Record a contamination, observation, or route_retired context event
    Context(ResearchJsonMutationArgs),
    /// Record a value_review (persisting review_output_refusal on contract error)
    ValueReview(ResearchJsonMutationArgs),
    /// Record an independent review_adjudication
    Adjudication(ResearchJsonMutationArgs),
    /// Inspect readiness, selected attempt, and obligations for an assignment
    State {
        #[arg(long)]
        assignment_id: String,
    },
    /// Request, upgrade, or release a durable review stop boundary
    Stop {
        #[arg(long)]
        file: PathBuf,
        #[arg(long, required_unless_present = "check")]
        request_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<u64>,
        #[arg(long)]
        check: bool,
    },
    /// Evaluate terminal or waiting series state for an assignment (exits 0, 3, or 4)
    Series {
        #[arg(long, alias = "assignment")]
        assignment_id: String,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProblemCommand {
    /// Initialize a local v2 open-problem workspace (.exactory/store-v2.json)
    Init {
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long, visible_alias = "input")]
        file: PathBuf,
        #[arg(long, required_unless_present = "check")]
        request_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Validate the initialization payload without creating directories or writing the store
        #[arg(long)]
        check: bool,
    },
    /// Register an additional math.* area before slate or result assignments begin
    Area(ResearchJsonMutationArgs),
    /// Record a forming call
    Forming(ResearchJsonMutationArgs),
    /// Record an outcome and disposition for a formed item
    FormOutcome(ResearchJsonMutationArgs),
    /// Append an immutable open-problem candidate
    Candidate(ResearchJsonMutationArgs),
    /// Transfer a candidate to a destination workspace
    CandidateTransfer(ResearchJsonMutationArgs),
    /// Record a candidate slate partitioning every current candidate
    Slate(ResearchJsonMutationArgs),
    /// Carry bar and slate objections from a foreign workspace at an exact revision
    ObjectionsCarry(ResearchJsonMutationArgs),
    /// Record an immutable problem statement and update current selection
    Statement(ResearchJsonMutationArgs),
    /// Record a solver or literature attempt on the current statement
    Attempt(ResearchJsonMutationArgs),
    /// Record an audited schema-2/v7 openness finding from a ready native_math assignment (pass --assignment-id, or --file with {"assignment_id": ...}; --check validates without writing)
    Openness {
        #[arg(long, required_unless_present = "file", conflicts_with = "file")]
        assignment_id: Option<String>,
        /// JSON file with {"assignment_id": "..."} (the shape printed by `research example problem-openness`)
        #[arg(long)]
        file: Option<PathBuf>,
        #[arg(long, required_unless_present = "check")]
        request_id: Option<String>,
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Validate in a scratch copy of the workspace without mutating the store
        #[arg(long)]
        check: bool,
    },
    /// Build and optionally export an openness review packet (openness-minimum-v3 by default) with gap forecast
    OpennessExport {
        /// Openness export spec (see `research example problem-openness-export`); optional with --preview, which then binds the current statement and reports every search as a gap
        #[arg(long, required_unless_present = "preview")]
        spec: Option<PathBuf>,
        #[arg(long)]
        destination: Option<PathBuf>,
        #[arg(long)]
        accept_gaps: bool,
        /// Render the openness packet without assignment_id or writing CAS artifacts
        #[arg(long)]
        preview: bool,
    },
    /// Record a v2 structured problem value case (accounts_version = 2)
    Value(ResearchJsonMutationArgs),
    /// Record a 13-item rubric self-assessment
    Assessment(ResearchJsonMutationArgs),
    /// Record a post, revise, or withdraw decision
    Decision(ResearchJsonMutationArgs),
    /// Record a verified publication under final/problem/exports/
    Posted(ResearchJsonMutationArgs),
    /// Record an external (gate-bypassed) problem post; statement_digest must match problem_statement.statement_digest (manifest.statement_digest), not manifest.files["statement.json"]
    PostExternal(ResearchJsonMutationArgs),
    /// Attach a sourced post-publication fact to an existing problem post
    PostFact(ResearchJsonMutationArgs),
    /// Record a closing problem report once no forms remain open
    Report(ResearchJsonMutationArgs),
    /// Record a post-slate search continuation step
    SearchStep(ResearchJsonMutationArgs),
    /// Record an immutable v8 problem lineage DAG node
    Lineage(ResearchJsonMutationArgs),
    /// Record a pre-publication factual correction or suspension against a statement
    ClaimCorrection(ResearchJsonMutationArgs),
    /// Record an immutable additive problem_lean_cashout proposal record
    Cashout(ResearchJsonMutationArgs),
    /// Record an immutable exactory-lean-first-audit-v1 review record
    LeanFirstAudit(ResearchJsonMutationArgs),
    /// Emit a read-only exactory-lean-cashout-bundle-v1 JSON bundle
    CashoutExport {
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Print compact canonical JSON
        #[arg(long)]
        json: bool,
    },
    /// Emit the read-only exactory-problem-admission-projection-v1 JSON projection
    Admission {
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Report current milestone, post readiness, and unresolved obligations as JSON. Exit status: 0 when ready is true, 1 when ready is false (including terminal problem_already_posted) or on error
    Readiness,
    /// Record provenance-backed UTF-8 citation metadata (title, authors, year) for an acquired work; export citations.json uses it in place of registry metadata
    CitationMetadata(ResearchJsonMutationArgs),
    /// Export the problem bundle under final/problem/exports/ (--kind problem requires readiness=true; --kind problem-override allows unready override exports)
    Export {
        #[arg(long)]
        destination: Option<PathBuf>,
        /// Export bundle kind ('problem' requires ready=true; 'problem-override' exports unready snapshots with readiness.json)
        #[arg(long, default_value = "problem")]
        kind: String,
    },
    /// Stage a post-review public-claim-links.json sidecar with local SHA-256 digests
    StageClaimLinks {
        /// Export directory emitted by exactory problem export
        #[arg(long)]
        export_dir: PathBuf,
        /// JSON file containing claim link input entries
        #[arg(long)]
        links_file: PathBuf,
        /// Output sidecar path (defaults to <export-dir>/public-claim-links.json)
        #[arg(long)]
        out: Option<PathBuf>,
        /// Verify linked_github local file bytes match raw.githubusercontent.com at the pinned commit
        #[arg(long)]
        verify_remote_raw: bool,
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
    /// Related paper identifiers linked by the server: arXiv ids or URLs (2401.12345v1, arxiv:..., https://arxiv.org/abs/...) and Zenodo DOIs or record URLs only (max 10). Journal DOIs belong in --citations-file
    #[arg(long = "paper")]
    pub papers: Vec<String>,
    #[arg(long = "github-link", num_args = 2, value_names = ["URL", "LABEL"])]
    pub github_links: Vec<String>,
    #[arg(long = "proof-github-link", num_args = 2, value_names = ["URL", "LABEL"])]
    pub proof_github_links: Vec<String>,
    /// Path to a staged public-claim-links.json sidecar verified against posted GitHub links
    #[arg(long)]
    pub claim_links: Option<PathBuf>,
    /// Path for a new durable submission receipt (defaults to XDG state directory). An existing receipt is reused only when it records rejected_rate_limited with no public_id
    #[arg(long)]
    pub receipt_file: Option<PathBuf>,
    /// Run the remote math render preflight only; write no receipt and send no creation request
    #[arg(long)]
    pub preflight_only: bool,
}

#[derive(Debug, Args)]
pub struct VerifyProblemArgs {
    /// Retained public mathematical problem ID
    pub problem_id: String,
    /// Durable submission receipt to verify
    #[arg(long)]
    pub receipt_file: PathBuf,
    /// Bind a reported public ID into an outcome_unknown receipt with null public_id before GET readback
    #[arg(long)]
    pub bind_public_id: bool,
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

#[derive(Debug, Subcommand)]
pub enum MathCommand {
    /// Initialize a native attack workspace (optional multi-level --from parent)
    Init {
        slug: String,
        #[arg(long = "from")]
        parent: Option<String>,
        #[arg(long)]
        check: bool,
    },
    /// Validate problem.json structure and digest
    CheckProblem { slug: String },
    /// Build openings.json from the strategy verdicts in preconditions.json
    ///
    /// Use a strategy map or an array of named strategies. Re-run plan after
    /// updating preconditions, then check the new order with rank.
    Plan {
        slug: String,
        #[arg(long)]
        check: bool,
    },
    /// Check that ranking.json ranks each opening exactly once and cites its support
    ///
    /// Run plan first. Give each strategy a reason and cite problem fields
    /// or declared costs. The top-ranked strategy opens the first journal move.
    Rank {
        slug: String,
        #[arg(long)]
        check: bool,
    },
    /// Show moves used and remaining, the current pass, and cash-out triggers
    ///
    /// The local limit is 24 moves across three passes of eight. Use next_move
    /// and current_pass for journal add. A null next_move means no move is
    /// available. When cashout_due is true, check cashout_triggers and run stall.
    Budget { slug: String },
    /// Prepare units/INVENTORY.md for stage 8 write-up when cash-out is due
    ///
    /// Review the journal and remaining obligations in the inventory before
    /// writing numbered units. Keep existing hand-written inventory notes.
    Stall {
        slug: String,
        #[arg(long)]
        check: bool,
    },
    /// Finalize an attack after verifying children and unit SHA-256 stamps
    Finish {
        slug: String,
        #[arg(long)]
        check: bool,
    },
    /// Inspect the native stage, budget, parent, ancestors, and direct children
    ///
    /// Use this read-only view to resume a native attack. For a managed
    /// objective, also run exactory math search status and search next.
    Status { slug: String },
    /// Audit native attacks, unit evidence, and local Markdown links without writing files
    ///
    /// Inspect every attack by default. The attack root must be inside the workspace.
    /// Markdown, evidence and original paths are workspace-relative.
    /// The default output is pretty JSON.
    ///
    /// Exit 0 for a complete audit without errors, 1 for errors or incomplete
    /// inspection, and 2 for invalid arguments.
    Audit {
        #[command(flatten)]
        args: MathAuditArgs,
    },
    /// Export a read-only exactory-lean-cashout-bundle-v1 JSON bundle for an attack
    CashoutExport {
        #[arg(long)]
        slug: String,
        /// Print compact canonical JSON
        #[arg(long)]
        json: bool,
    },
    /// Record a failed strategy in preconditions.json at the current move count
    ///
    /// The failure resets the consecutive failure count without refunding moves.
    /// Check the remaining openings and update ranking.json before continuing.
    Fail {
        slug: String,
        strategy: String,
        #[arg(long)]
        check: bool,
    },
    /// Validate units/<n>/unit.json and write units/<n>/check-unit.json
    ///
    /// The evidence field must be a JSON array of non-empty strings. Resolve
    /// paths relative to <attack-root>/<slug>, for example
    /// ["units/1/proof.md", "deterministic/step-1"].
    ///
    /// unit_sha256 hashes the exact unit.json metadata bytes. Each evidence_manifest
    /// entry records a file's path, byte size and SHA-256 of its evidence bytes.
    /// evidence_sha256 hashes the canonical manifest. Re-run check-unit after
    /// editing metadata or evidence. Use math audit for read-only inspection.
    CheckUnit {
        slug: String,
        unit: u64,
        /// Unsupported for check-unit
        #[arg(long)]
        check: bool,
    },
    /// Append validated moves to journal.jsonl
    Journal {
        #[command(subcommand)]
        action: MathJournalCommand,
    },
    /// Manage read-only tasks.json entries for an attack
    Task {
        #[command(subcommand)]
        action: MathTaskCommand,
    },
    /// Run a sanitized Lean or certificate deterministic step check
    Verify {
        #[command(subcommand)]
        action: MathVerifyCommand,
    },
    /// Manage an objective in .search/tree.json
    ///
    /// Run exactory math search help [COMMAND] for target IDs, flags and flat
    /// JSON fields. Pass the specification with --spec or its alias --file.
    Search {
        /// Inspect with status, guard-status, next, strategy-context, review-packet or audit.
        /// Plan with init, propose, review, admit, reassess, replan, focus or retreat.
        /// Execute with begin, run, amend-computation, amend-foundation, adopt, interpret or reconcile.
        /// Manage evidence with checkpoint, accept, invalidate or refresh.
        /// Control the session with pause, resume, side-interval, set-aside, handoff, hook-stop or end-objective.
        /// Publish with render, complete, deliver-attempt or deliver-closure.
        #[arg(verbatim_doc_comment)]
        command: String,
        /// Target proposal, node, run, checkpoint or acceptance ID
        target: Option<String>,
        /// Flat JSON specification, resolved from the current directory
        #[arg(long, visible_alias = "file", value_name = "FILE")]
        spec: Option<PathBuf>,
        /// Require the controller to be at this revision
        #[arg(long)]
        expected_revision: Option<u64>,
        /// Identify a mutation so retries can replay its result
        #[arg(long)]
        request_id: Option<String>,
        /// Print compact canonical JSON
        #[arg(long)]
        json: bool,
        /// Validate without committing for commands that support checks
        #[arg(long)]
        check: bool,
    },
    /// Print the installed math-solver skill directory path
    SkillDir,
}

#[derive(Debug, Args)]
pub struct MathAuditArgs {
    /// Select an attack and its descendants (repeatable, slug must match [a-z0-9][a-z0-9_-]*)
    #[arg(long = "slug", value_name = "SLUG")]
    pub slugs: Vec<String>,
    /// Include links from an additional Markdown file (repeatable)
    #[arg(long = "markdown", visible_alias = "index", value_name = "FILE")]
    pub markdown_files: Vec<String>,
    /// Compare listed evidence byte for byte with an original (repeatable)
    #[arg(long, num_args = 2, value_names = ["EVIDENCE_FILE", "ORIGINAL_FILE"])]
    pub source: Vec<String>,
    /// Compare listed evidence with a SHA-256 digest in 64 lowercase hex digits (repeatable)
    #[arg(long, num_args = 2, value_names = ["EVIDENCE_FILE", "SHA256"])]
    pub expect: Vec<String>,
    /// Print compact canonical JSON
    #[arg(long, conflicts_with = "human")]
    pub json: bool,
    /// Print a table, full SHA-256 digests and findings
    #[arg(long, conflicts_with = "json")]
    pub human: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum PluginHostArg {
    Claude,
    Codex,
    Antigravity,
}

impl PluginHostArg {
    #[must_use]
    pub const fn into_core(self) -> exactory_core::plugin::PluginHost {
        match self {
            Self::Claude => exactory_core::plugin::PluginHost::Claude,
            Self::Codex => exactory_core::plugin::PluginHost::Codex,
            Self::Antigravity => exactory_core::plugin::PluginHost::Antigravity,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HookEventArg {
    PreToolUse,
    PostToolUse,
    SessionStart,
    PreInvocation,
    Stop,
}

impl HookEventArg {
    #[must_use]
    pub const fn into_core(self) -> exactory_core::plugin::HookEvent {
        match self {
            Self::PreToolUse => exactory_core::plugin::HookEvent::PreToolUse,
            Self::PostToolUse => exactory_core::plugin::HookEvent::PostToolUse,
            Self::SessionStart => exactory_core::plugin::HookEvent::SessionStart,
            Self::PreInvocation => exactory_core::plugin::HookEvent::PreInvocation,
            Self::Stop => exactory_core::plugin::HookEvent::Stop,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum HookTargetArg {
    GuardAttackFiles,
    GuardExperimentExec,
    EnforceDecisionLog,
    EnforceUnitFlow,
    CheckReferencesEdit,
    RecordPaperAuthorship,
    RecordAttackActivity,
    SessionStart,
    ResumeAttack,
    FlushAdvisories,
    ContinueAutopilot,
    ContinueAttack,
}

impl HookTargetArg {
    #[must_use]
    pub const fn into_core(self) -> exactory_core::plugin::HookTarget {
        match self {
            Self::GuardAttackFiles => exactory_core::plugin::HookTarget::GuardAttackFiles,
            Self::GuardExperimentExec => exactory_core::plugin::HookTarget::GuardExperimentExec,
            Self::EnforceDecisionLog => exactory_core::plugin::HookTarget::EnforceDecisionLog,
            Self::EnforceUnitFlow => exactory_core::plugin::HookTarget::EnforceUnitFlow,
            Self::CheckReferencesEdit => exactory_core::plugin::HookTarget::CheckReferencesEdit,
            Self::RecordPaperAuthorship => exactory_core::plugin::HookTarget::RecordPaperAuthorship,
            Self::RecordAttackActivity => exactory_core::plugin::HookTarget::RecordAttackActivity,
            Self::SessionStart => exactory_core::plugin::HookTarget::SessionStart,
            Self::ResumeAttack => exactory_core::plugin::HookTarget::ResumeAttack,
            Self::FlushAdvisories => exactory_core::plugin::HookTarget::FlushAdvisories,
            Self::ContinueAutopilot => exactory_core::plugin::HookTarget::ContinueAutopilot,
            Self::ContinueAttack => exactory_core::plugin::HookTarget::ContinueAttack,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum PluginCommand {
    /// Handle one lifecycle hook payload from Claude Code, Codex, or Antigravity on stdin
    Hook {
        #[arg(long, value_enum)]
        host: PluginHostArg,
        #[arg(long, value_enum)]
        event: HookEventArg,
        #[arg(long)]
        plugin_root: Option<PathBuf>,
        #[arg(value_enum)]
        target: HookTargetArg,
    },
    /// Generate or verify host hook manifests and Codex skill wrappers
    Generate {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MathJournalCommand {
    /// Append the next validated move to journal.jsonl
    ///
    /// Use next_move and current_pass from budget. Stop when cashout_due
    /// is true. For a managed attack, match the reservation from search begin.
    Add {
        slug: String,
        /// JSON object with the 14 required move fields and optional literature_pivot_check
        #[arg(long = "json")]
        move_json: String,
        /// Original problem.json for a managed move that changes the problem.
        #[arg(long, value_name = "PATH")]
        problem_before: Option<PathBuf>,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum MathTaskCommand {
    /// Add a task item
    Add {
        slug: String,
        #[arg(required = true)]
        text: Vec<String>,
        #[arg(long)]
        check: bool,
    },
    /// Mark a task item completed by numeric ID
    Done {
        slug: String,
        id: u64,
        #[arg(long)]
        check: bool,
    },
    /// List recorded tasks
    List { slug: String },
}

#[derive(Debug, Subcommand)]
pub enum MathVerifyCommand {
    /// Build and check axioms for a Lean deterministic step directory
    Lean {
        slug: String,
        step_dir: String,
        #[arg(long)]
        check: bool,
    },
    /// Verify a single Lean definition or theorem declaration and issue a declaration receipt
    LeanDeclaration {
        slug: String,
        step_dir: String,
        #[arg(long)]
        module: String,
        #[arg(long)]
        declaration: String,
        #[arg(long)]
        check: bool,
    },
    /// Execute /bin/sh check.sh in a certificate deterministic step directory
    Certificate {
        slug: String,
        step_dir: String,
        #[arg(long)]
        check: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ZenodoEnvArg {
    Sandbox,
    Production,
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print non-secret configuration JSON
    Show,
    /// Print configuration, secret vault, and credentials file paths
    Path,
    /// Set top-level CLI defaults
    SetDefault {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        approval: Option<String>,
        #[arg(long)]
        update_mode: Option<String>,
        #[arg(long)]
        api_url: Option<String>,
    },
    /// Configure provider model, thinking level, base URL, or CLI binary path
    Provider {
        #[command(subcommand)]
        action: ProviderConfigCommand,
    },
    /// Manage per-agent default provider, model, thinking level, and approval mode
    Agent {
        #[command(subcommand)]
        action: AgentConfigCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProviderConfigCommand {
    /// Update defaults for a model provider
    Set {
        provider: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
        #[arg(long)]
        binary: Option<String>,
        #[arg(long)]
        api_version: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum AgentConfigCommand {
    /// List canonical and custom agent profiles with resolved defaults
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show resolved defaults for one agent profile as JSON
    Show { name: String },
    /// Configure an agent profile (interactive priority route editor when no flags are provided)
    Set {
        name: String,
        #[arg(long)]
        transport: Option<String>,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        thinking: Option<String>,
        #[arg(long)]
        approval: Option<String>,
    },
    /// Manage prioritized routes (Primary, Secondary, ...) for an agent profile
    Route {
        #[command(subcommand)]
        action: AgentRouteCommand,
    },
    /// Remove a saved agent profile override
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
pub enum AgentRouteCommand {
    /// List prioritized routes for an agent
    List {
        agent: String,
        #[arg(long)]
        json: bool,
    },
    /// Set a route at a priority slot (primary, secondary, tertiary, or 1, 2, 3, ...)
    Set {
        agent: String,
        #[arg(long)]
        priority: String,
        #[arg(long)]
        transport: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        model: String,
        #[arg(long, default_value = "medium")]
        thinking: String,
    },
    /// Append a fallback route after existing routes for an agent
    Add {
        agent: String,
        #[arg(long)]
        transport: String,
        #[arg(long)]
        provider: String,
        #[arg(long)]
        model: String,
        #[arg(long, default_value = "medium")]
        thinking: String,
    },
    /// Move a route from one priority slot to another
    Move {
        agent: String,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Remove the route at a priority slot
    Remove {
        agent: String,
        #[arg(long)]
        priority: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum KeysCommand {
    /// Show presence and source for known and stored keys (never prints secret values)
    List {
        #[arg(long)]
        json: bool,
    },
    /// Store a secret in the 0600 local vault using masked input or --stdin
    Set {
        /// Key name or alias (openai, anthropic, gemini, openrouter, custom, exactory, zenodo-sandbox, zenodo, crossref, openalex, ncbi)
        key: Option<String>,
        /// Read secret value from stdin instead of prompting interactively
        #[arg(long)]
        stdin: bool,
    },
    /// Remove a secret from the local vault (or credentials.json for exactory)
    Remove { key: String },
}

#[derive(Debug, Subcommand)]
pub enum ZenodoCommand {
    /// Display stored Zenodo metadata and token presence
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Run the interactive Zenodo token and metadata prompt
    Setup,
    /// Save default Zenodo metadata fields
    Set(Box<ZenodoSetArgs>),
    /// Save or remove Zenodo personal access tokens
    Token {
        #[command(subcommand)]
        action: ZenodoTokenCommand,
    },
    /// Test Zenodo sandbox and/or production token connectivity
    Verify {
        #[arg(long)]
        env: Option<String>,
        #[arg(long, default_value_t = 30)]
        timeout: u64,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct ZenodoSetArgs {
    #[arg(long = "env")]
    pub default_env: Option<ZenodoEnvArg>,
    #[arg(long)]
    pub sandbox_url: Option<String>,
    #[arg(long)]
    pub production_url: Option<String>,
    #[arg(long)]
    pub creator_name: Option<String>,
    #[arg(long)]
    pub creator_affiliation: Option<String>,
    #[arg(long)]
    pub creator_orcid: Option<String>,
    #[arg(long)]
    pub license: Option<String>,
    #[arg(long)]
    pub community: Option<String>,
    #[arg(long)]
    pub upload_type: Option<String>,
    #[arg(long)]
    pub access_right: Option<String>,
    #[arg(long = "keyword")]
    pub keywords: Option<Vec<String>>,
    #[arg(long)]
    pub contact_email: Option<String>,
    #[arg(long)]
    pub orcid: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum ZenodoTokenCommand {
    /// Save a Zenodo token using masked input or --stdin
    Set {
        env: ZenodoEnvArg,
        #[arg(long)]
        stdin: bool,
    },
    /// Remove a saved Zenodo token from the local vault
    Remove { env: ZenodoEnvArg },
}
