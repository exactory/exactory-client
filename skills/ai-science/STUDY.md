# The study workspace

Read the [research constitution](../../RESEARCH_CONSTITUTION.md) and the
[managed research workflow](../../docs/research-workflow.md).
`exactory lab init --dir PATH --slug SLUG` creates the study layer. In the
workspace, initialize a new draft with
`exactory draft init --title TITLE --category CATEGORY`.
Creating either layer leaves milestone gates pending. AI Science uses the
[shared tools](../../docs/research-tools.md) at any point; stage labels describe
milestone progress. Every path is relative to the workspace root.

```text
<workspace>/
├── .exactory/
│   ├── store-v2.json      authoritative common history and request receipts
│   ├── study.json         current study projection
│   ├── decisions.jsonl    projection of retained stage decisions
│   ├── draft.json         current draft projection
│   ├── deposit.json       projection of the observed deposit
│   ├── citation-check.json
│   ├── citation-cache.json
│   ├── derivation-check.json  exactory derive check report
│   ├── authorship.json    written_by_exactory record of the paper hook
│   ├── autopilot_count    advances of the Stop hook toward the safety cap
│   └── output-views.json  marker of the last render of final/ and intermediate/
├── context/               preserved human material and constraints
├── cohort/                source-linked notes and doctrine
├── idea/idea.md            full objective, branch hypotheses and prospective tests
├── experiment/
│   ├── code/  plots/
│   └── journal.jsonl      human search narrative linked to managed records
├── draft/                 manuscript sources and references.bib
├── evidence/claims.json   scoped claims with actual evidence and quantities
├── research/
│   ├── sources/objects/   immutable captured and pinned bytes
│   ├── probes/            exploratory programs, inputs, outputs and outcomes
│   ├── runs/              the pinned directories of the admitted runs
│   └── literature.md      cumulative human survey narrative
├── final/                 generated workspace summary
├── intermediate/          generated literature inventory
├── work/                  your own files (payload files, notes, scripts); you create it
└── learnings/iter_NNN.md   predictions, observations and next questions
```

The authoritative research history is in `.exactory/store-v2.json`.
Run `exactory research status --summary` and `exactory research next --summary`
for current work. Run `exactory research export` to refresh
`final/SUMMARY.md` and `intermediate/literature/inventory.md`. These files
summarize the record. They grant no reading, execution or review credit.
Older workspaces can have additional projections and indexes. Preserve them
and verify their revision before relying on them. Keep your own notes in
`work/` and leave generated views to the harness.

Respect the user's storage and commit policy. A durable checkpoint may use
a Git commit or an immutable snapshot, with a stable ID, exact statement,
evidence, verification status, unresolved obligations, and next hypothesis.
Research stored under a user-designated local-only directory stays local.

## Study state and decisions

Read `exactory lab state show` for the current stage, status, waiting
condition, loop settings, preparation policy and runtime in `.exactory/study.json`.

Stages are `initiate`, `cohort`, `literature`, `ideate`, `experiment`,
`write`, `evaluate`, `deposit`, `submit`, and `complete`. The workflow describes
milestone transitions and explicit returns. Managed
research can move from `initiate` directly to `literature`, leaving `cohort`
without a gate. Completing `literature` and entering `ideate` require
`direction`; entering `experiment` requires a current pending admission
through `execution`. An approved canonical round `investigate` or `pivot`
permits `evaluate` to return to `literature`. Enter unfinished work with
`--status pending`; a proposed `done` status checks the destination too.

Before writing the first LaTeX source, check `.exactory/draft.json` for
the correct title and category. For a new draft with no marker, run
`exactory draft init --title TITLE --category CATEGORY` from the study root.
An existing draft needs its original marker. If it is missing, inconsistent
or a link, preserve the workspace and recover the verified original before
continuing. The Rust CLI has no legacy adoption command. Neither a stage
change nor a research export reconstructs the marker. A later marker cannot
establish authorship of earlier sources.

Change state with `exactory lab state set`, and preserve actual decisions with
`exactory lab decide --stage STAGE --decision TEXT --why TEXT --evidence TEXT`.
These commands accept `--check` without writing the change. They take
neither a revision nor a request ID. For research mutations use the options
shown by the specific command's `--help`. Keep the original request ID and
payload when retrying a lost success. A successful check grants no credit.

Waiting and free-form operational status describe conditions, not research
completion. `loop.target`, `budget`, and `notes` record optional manuscript
measurement limits and user pacing; they do not replace research cycle accounts.

## Sources and cohort doctrine

`exactory cohort freeze` defines the cohort; managed collection enumerates it.
Actual `read` records and source inspections establish coverage. Any local
cohort inventory is a human view, not a ledger of authored completion booleans.
State each population call's depth and budget. Record the preset and effective
amounts, actual inspections, coverage, stopping reason and cost. Keep the selected
cohort abstract obligations, root/reference tiers, required
full readings, source units, dates, and availability gaps in the common records.

Preserve `cohort/doctrine.md` and notes as source-grounded synthesis. Record
searches and synthesis with the supported mutations at the depth the
current question needs. Managed status sets `preparation.advisory: true`;
`next` follows the current milestone. The `direction` gate lists its minimum
even before a cycle decision exists. The direction minimum includes the
scoped direct search, full readings of relevant/contradictory hits and roots,
applicable source-valid standards and a Grand Challenge record. Its decision
binds decisive content delivered to both reviewers and the passed `q1_venue`
assurances. Deliveries cover complete inspected ranges and every named image
asset with checked provenance, in each reviewer's own authenticated request.
Inventory, author notes and saved packets that the request did not carry supply no
source-content coverage; missing content keeps `direction_evidence_unassessed`. Other synthesis notes remain available throughout. The human survey
log points to those records and original evidence; it does not substitute for them.

## Depth plans and claim currency

The preparation policy is a preset of the research depth plan. `depth` records
changed defaults and their reason; consuming calls can state overrides and retain
their effective amounts. Saved work uses its recorded amounts. Research studies
can keep Version 6 or adopt Version 7 without changing a claim through adoption
alone. Verification retains Version 6; its adoption of Version 7 is out of
scope for this release, and a verification depth plan raises only its three
literature amounts (the CLI reference, "Depth plan").

Keep full dependency maps for audit. Claim currency follows objective, scope,
assumptions, plan, executions, supporting evidence and cited sources, inheritance,
validations, failures and authorizations. Unrelated global preparation,
configuration, constitution, foundation inventory and synthesis changes leave
the claim current. Validate historical digests against recorded inputs before
comparing claim projections. Managed per-record history reconstructs the original
revision's input snapshot; missing or unauthenticated inputs report
`claim_reassessment_required`. The
[workflow](../../docs/research-workflow.md#studies-in-progress) gives the
compatibility procedure.
Reconcile pending executions once under their frozen authority.

## Experiments, branches, and claims

A probe records exploratory calculations before or during any milestone. Its
pinned program, inputs, outputs, elapsed time and observations retain exploratory
provenance through later references or imports. Admitted runs supply prospective
test evidence under their exact contract. Independent support assessment decides
what further validation a claim needs.

Each prospective cycle names the complete objective and exact branch scope,
predecessor checkpoint, hypothesis, distinguishing test, failure signals,
evidence requirements, and resource limits. A managed launch uses its current
admission and exact binding. Record human journal entries with actual cycle,
admission, execution, assessment, and checkpoint IDs.

Keep invalid, negative, timed-out, interrupted, and unknown outcomes distinct.
Preserve original sealed result evidence and resource charges, including failed
branches. A working source variant may change while the complete history remains.

A quantitative claim ledger precedes the manuscript. Each entry states the claim,
actual immutable evidence reference, source/result locator, scope, assumptions,
units, population/denominator, interval, outcome, and comparison baseline where
applicable. Unknown and inapplicable dimensions retain reasons. Distinguish fitted
parameters, external inputs, derivations, and selection choices. A suggested
command is a reproduction instruction, not evidence that it ran. The manuscript
pin accepts a reference only when it is evidence of the current candidate, that
is, a reference that the selected assessment, or a retained branch's plan or
assessment, cites. Build the ledger before the result dossier is delivered and
run `exactory research check-claims --file FILE` on its `claim_evidence` array.
The command needs the candidate but not the readiness review. It lists every
reference outside the candidate with its claim id and changes nothing. A
reference enters the candidate through a new assessment that cites it and a
checkpoint of that assessment. After the readiness review this also costs a new
review, so run the check before the delivery. For each listed reference, cite a
candidate reference instead or record such an assessment. Then run the check
again, until it exits 0.

## Reviews and continuation

A result dossier delivers the selected assessed research candidate and actual
evidence to two independent assessors before writing. Each assesses support before
consequence in one response; the canonical findings derive compatible readiness.
Use the [decision protocol](../../docs/research-decisions.md) for exact delivery,
context verification and objection handling. A manuscript export later delivers
the exact paper and claim evidence for distinct blind reviews.
Original review JSON, provenance, digests, and receipts stay retained. The current
whole gate decides mechanical eligibility; a historical review does not. Before
the result delivery, run `check-claims` on the claim ledger (above), so that the
delivered candidate carries every reference that the manuscript will cite.

[LOOP.md](LOOP.md) governs development and manuscript iteration. The write skill's
[WORKSPACE.md](../write/WORKSPACE.md) describes the measurement protocol and the
learning files. On resume, read current status, the search tree, checkpoint
lineage, pending work, the current round admission of an active round
(`final/study/round-admissions/`), and user context before continuing. Preserve
unfinished source changes and all
managed history; a crash never authorizes erasing unmeasured work.
