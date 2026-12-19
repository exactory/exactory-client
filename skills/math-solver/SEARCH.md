# Mathematical search controller JSON contract

This is the v0.95.3 [managed command reference](#filesystem-service-and-cli).
Prefix `search` commands with `exactory math`. Follow [Stage 0](SKILL.md#stage-0-resume-the-original-objective)
before resuming native-only, managed, unmanaged neighboring or damaged records.
Only a fresh objective starts with `search init`. Every
new node starts with `search propose`, independent `search review`, and
`search admit`. Local native files preserve the mathematical walk but do not
replace the controller's original objective, accepted-evidence graph, or resource
accounts.

Read the [research constitution](../../RESEARCH_CONSTITUTION.md) and the
[managed research workflow](../../docs/research-workflow.md). New proposals use
schema version 3. Research proposals may use `foundation: null`; common preparation
is optional. The proposal delivery may specify `review_workspace: "."` or a
canonical ancestor (for example `".."`). For a foundationless objective the first
proposal records this association once as `review_workspace_recorded`, defaulting
to the common root derived from existing foundations or `.`. All subsequent
foundation references and explicit associations must agree. Observed native
assignments live in this stable common store. Existing objectives continue to
derive it from their foundations.

Historical work without a foundation and external checkpoints without a proposal
record the historical default `.` once on their first fresh scientific mutation,
including reviewed adoption.
Read-only status and packet export do not add native events. Native plan intents
and launch records use the same association rule; none of these records grant
proof credit or resources.
Recording a new association initializes only its shared review store; it does not
configure common preparation.

An optional foundation retains snapshot integrity, exact source bytes, original
objective correspondence and observed review provenance without recomputing an old
preparation report or comparing it with current research preparation. Verification
still requires a foundation and keeps the existing current preparation and exact
source claim-binding audits. The [native foundation contract](../../docs/research-cli.md#native-math-preparation)
defines the export and append-only `search amend-foundation`.

This orchestration gates the contract, openness, independent accepted results,
requested formal verification and closure. A user-specified proposition has no
value gate; problem value belongs to `math-conjecturer`. Native research objectives
require no Grand Challenge record. The shared search and read tools record depth
and coverage for the novelty study and its independent openness finding. See the
[remaining order conditions](SKILL.md#remaining-order-conditions) for the claim,
execution-authority and proof-dependency reasons for retained native ordering.

The current interface documented here includes reviewed admission, durable
pause and explicit resume, controlled deadlines, frozen input/result/delivery
identity audits, and the computation and interpretation contracts below. It does
not yet include immediate cancellation of an owned workload, full local
snapshot-byte or elapsed-time accounting, typed local-package or literature
receipts, or an automatic parent progress report. A status read never resumes a
paused objective. Local `finish`, a literature hit, a terminal run, and a native
journal `closes` flag are recorded facts, not root acceptance.

## Computation admission and mandatory interpretation

`exactory lab probe` is exploratory work in the common workspace under the common
budget and exploratory provenance, outside managed math execution, with no native
credit. Every computation whose result a recorded strategy decision, proof,
finite check, counterexample or acceptance relies on requires the native contract,
admission, accounting, interpretation and review below, even when run in the common
workspace. A probe cannot substitute for it. Every finite computation inside the
controller, including an exploratory diagnostic, uses this native contract.
The cash-out inventory lists every used probe with its id, question and elapsed time.

Native `inputs` imports resolve `outputs`, `stdout` and `stderr` through the
associated common workspace's recorded probe origins. Renaming a file, importing
JSON as a canonical `blob`, nesting its digest in another JSON artifact, or using
an `analytical` manifest with role `proof` does not remove that provenance.
`probe_origins_recorded` retains native `digest`, original `raw_digest` and known
`origins` in append-only `bindings`; even an initially unknown raw identity is
retained for later resolution. Fresh checkpoint, admission, strategy-decision,
computation-basis, acceptance and closure audits refuse exploratory credit with
`exploratory_evidence`. A `hypothesis` checkpoint can inventory the output without
credit; a later decision relying on it must pass the same fresh audit. Native
certificate or Lean evidence must have its actual admitted verification run and
a `proof_candidate` or `counterexample_candidate` interpretation. Historical
accepted imports and read-only audits retain their recorded meaning. Origin and
dependency checks run again under the common read transaction at commitment.
New moves and launches recheck the evidence of the strategy assessment they rely
on, including exploratory origins recorded after the assessment. This follows
both `checkpoint:` and `acceptance:` references, manifest
`conclusion.dependency_ids`, and the accepted dependencies' complete proof graph.

To use the output of a probe in a problem workspace as native certificate
evidence, verify it with an independent checker in a solver objective of its
own. The probe output stays out of
`basis.deduction_digest`, `preflight.inspected_evidence` and
`domain.encoding_digest` of the computation contract. A soundness text
written for the objective fills the first two, the uncertainty of the
contract names the probe, and the proposal of the role `research` keeps
`already_determined: false`. After the verification, acknowledge the move
with `journal add` before a local checkpoint: `begin` and the verification
alone give the checkpoint no journal prefix. The policy review of the
terminal result, whose subject digest is the `result_digest` of the run, is a
review apart from the result review of the checkpoint, so the path has four
reviews: the proposal, the input of the run, the policy of the verification
and the checkpoint. A manifest of the certificate that reaches
`search checkpoint` before `search interpret` of its run is refused with
`exploratory_evidence`; the code `interpretation_required` belongs to another
case, a new mathematical launch while a run awaits its interpretation. The
CLI command `search status` is a lightweight view. Use
`exactory math search audit --json` for a read-only controller audit.

The computation field introduced in proposal version 2 remains required in
version 3 alongside `foundation`. Analytical `task.kind: proof` uses
`computation: null`. Versions 1 and 2, their reviews, admissions, reservations,
and accepted results remain readable during replay. Fresh work requires the
applicable computation and strategy amendments; research foundations need no
amendment merely because common preparation changed. Historical replay grants no fresh
execution permission. New run reservations include `computation_digest`,
which is null only for analytical tasks. Historical reservations without that field
are accepted only for original version 1 admissions without amendments. This is
historical replay compatibility; there is no public arbitrary event API.

The closed, versioned computation contract is:

```text
ComputationContract = {
  schema_version: 1,
  domain: FiniteDomain,
  basis: Basis,
  preflight: {
    uncertainty: Text,
    inspected_evidence: [ArtifactDigest],
    already_determined: Boolean,
    cheapest_sufficient_check: Text,
    failure_signal: Text
  },
  verification_plan: {
    certificate_shape: Text,
    checker_method: Text,
    producer_seconds: PositiveInteger,
    checker_seconds: PositiveInteger,
    checker_cap_seconds: PositiveInteger,
    fallback: Text,
    max_input_bytes: PositiveInteger
  }
}
FiniteDomain = Scope(kind="case_ids"|"integer_interval") |
  {kind: "bounded_encoding", encoding_digest: ArtifactDigest,
   max_instances: PositiveInteger}
Basis common fields = {
  kind: "root_finite_scope"|"finite_residue"|"diagnostic"|"standalone"|"counterexample",
  deduction_digest: ArtifactDigest,
  dependencies: [{acceptance_id: AcceptanceID,
                  acceptance_digest: SHA256(Acceptance), claim_digest: SHA256(Claim)}],
  completeness_acceptance_id: AcceptanceID|null,
  bound_acceptance_id: AcceptanceID|null
}
finite_residue adds exactly {reduction_acceptance_id: AcceptanceID}.
```

Every non-null acceptance reference must occur in `dependencies`. Deduction,
encoding and inspected-evidence artifacts are nonempty immutable bytes imported
through the existing explicit `inputs` list. Bound acceptances pin their entire
accepted records and exact claims. Their transitive proof dependencies must remain
accepted, meet the proposal's proof policy and introduce no additional assumptions.
Admission and each launch audit the original immutable proof artifacts and reviews.

`root_finite_scope` requires an actual subdomain of the original finite root.
For `bounded_encoding`, the proposal claim supplies the finite scope compared
with the root; accepted completeness and bound evidence must establish that the
exact encoding covers that scope. Parameter inclusion alone is insufficient.
`finite_residue` requires an accepted proof of the exact root route's bridge,
including its pinned route content, with the target among its premises. The target
has an explicit finite scope. Every other unresolved premise also has an explicit
finite scope; an unresolved named or infinite tail is refused. Finite siblings
need not already be proved. A proposed route alone grants no computation basis.
Any accepted support used to remove a nonfinite premise must be within the
reviewed basis dependency closure. Other recorded acceptances cannot supply
implicit support. The same closure receives the claim, assumption, policy,
artifact and review audits before admission and launch.

`diagnostic` uses the proposal's reviewed necessity, outcome/action map and stopping
condition. `standalone` requires the existing standalone significance record and
its two independent proposal approvals. `counterexample` requires
`task.kind: counterexample_search`. These purposes may have null completeness and
bound references; a proof-producing bounded encoding always requires both. These
are recorded semantic reviews. The controller does not decide mathematical
relevance or encoding completeness by comparing prose.

The existing independent proposal review binds the entire computation contract.
Its scope finding must assess completeness for the exact claim and encoding, and
its necessity finding must assess preflight evidence, the cheapest sufficient
check, the existing outcome/action map and the proposed verification plan. No
duplicate computation review is required for an unchanged version 2 proposal.
`already_determined: true` refuses a producer. A separately admitted verification
role can still check exact existing inputs through its independent native
input-review contract; it cannot use a generic command to repeat production.

All plan durations and the byte allowance are positive integers. Expected checker
time cannot exceed `checker_cap_seconds`, and all durations remain within the
original node timeout allowance. Native checking is capped by the admitted checker
cap. Keep the reviewed input byte allowance and duration estimates explicit.
These declarations do not raise any admitted limit.

Only an admitted schema-1 finite proposal can receive this one-time amendment.

```text
exactory math search amend-computation NODE --spec amendment.json \
  --expected-revision REV --request-id REQUEST --json
amendment.json = {proposal_digest, computation: ComputationContract,
                  review: ResultReview,
                  inputs: [{path: RelativeAttackRootPath, digest: Digest,
                            kind: "artifact"|"blob"}]}
review subject = {node_id: NODE, proposal_digest, computation}
```

The original proposal digest binds task, claim, method, limits and account. A
finite structured claim retains its exact domain; a material scope change needs
a reviewed successor on the existing account. For historical textual domains,
the independent review must establish exact correspondence to the original task.
An amendment adds guarantees once and is immutable. It does not allocate resources,
resume a paused objective, edit the original proposal or review, change native
journals, or reinterpret historical output. Its pinned subject, review and basis
artifacts are audited before subsequent work. An identical request retry
reuses the receipt. No amendment spends a move or runs a producer.

Use `exactory math search amend-foundation NODE --spec foundation.json`
with the current revision and request ID for a reviewed foundation selection.
The file holds `{subject, review, inputs}`. Bind the exact subject
`{node_id, proposal_digest, previous_snapshot_digest, foundation, reason}`.
Use null for the previous snapshot only if none was selected. Preserve every
prior selection, claim, acceptance, limit and account. The
[foundation reference](../../docs/research-cli.md#native-math-preparation)
binds the pinned evidence for research and current preparation and claim for
verification.

Every actual terminal run with a computation digest needs explicit interpretation:

```text
exactory math search interpret RUN --spec interpretation.json \
  --expected-revision REV --request-id REQUEST --json
interpretation.json = {
  result_digest: Digest, computation_digest: Digest,
  outcome: Text|null, inconclusive_reason: Text|null,
  classification: "observation"|"audit_only"|"undecided"|
                  "proof_candidate"|"counterexample_candidate",
  root_decision: {kind: "undecided"|"proof_candidate"|"counterexample_candidate",
                  reason: Text},
  remaining_obligation_ids: [ObligationID], next_action: Text
}
```

Interpret each terminal computation exactly once. Require matching result and
effective computation digests and distinct existing remaining obligations.
Exactly one of `outcome` and `inconclusive_reason` is non-null. A declared outcome
and its next action must match the existing admitted necessity map. The immutable
interpretation additionally pins `run_id: RUN`. Actual result bytes, command argv,
stdout, stderr and declared output artifacts are audited; arbitrary stdout is not
parsed for a mathematical verdict. An explicit `UNKNOWN` outcome, inconclusive
interpretation, timeout, cancellation or other failed run cannot claim a theorem
candidate. Successful exit codes alone supply no proof acceptance.

A `proof_candidate` requires `finite_proof`. A `counterexample_candidate`
requires `counterexample_search`. A candidate root decision must match the
classification and have a non-standalone connection to the root. For a partial
or standalone candidate, leave `root_decision.kind` as `undecided` and explain
what remains open. A finite decision, diagnostic, incomplete command sequence
or audit-only observation cannot establish candidacy. Interpretation grants
no acceptance or execution authority.

After live-work ownership and required journal reconciliation, `next` returns
`{action:"interpret_run",run_id,node_id}` before another mathematical launch anywhere
in the objective. Renaming or admitting another node does not clear this gate.
Pause, unresolved native intents and live runs retain their existing precedence.
Journalling and reconciliation remain available, including before a retry.
Read-only status and next never create interpretations.

The existing event log carries the following typed service operations:

```text
amend-computation -> computation_amended: {subject, review, digest: SHA256(subject)}
interpret -> run_interpreted: {interpretation, digest: SHA256(interpretation)}
```

Replay stores them in `service.computation_amendments` keyed by node ID and
`service.run_interpretations` keyed by run ID. These are projections of the same
event log, not another task database, scheduler or event store.

## Mandatory strategy reassessment

After a recorded research signal, the next research move requires a reviewed
assessment of the current objective-wide context. Signals include checkpoints,
acceptances and their invalidation, acknowledged problem changes, journal failure
observations, terminal runs and their interpretations, native strategy failures,
and retreats. A changed residual-obligation set or admitted strategy inventory
also invalidates an existing assessment. These are planning signals. A hypothesis,
inconclusive run or reassessment grants no proof credit, budget renewal, or reset
of the nonprogress counter.

Run `search strategy-context --json` to obtain the current immutable context and
`context_digest`. It includes `evidence`, keyed by stable evidence IDs,
`strategies`, `remaining_obligation_ids`, and `planning_priorities` (selected
routes, obligation orders, deferred node IDs and route alternative orders).
The response also includes
`plan_bindings`, `native_eligibility` (each strategy's `eligible` and `defects`),
`stale_plan_node_ids`, `required`, `policy_enabled`, `upgrade_required`, and the
latest `assessment_id` and `assessment_digest`. This command is read-only. It
neither reserves work nor resumes a paused objective. `search status` reports
assessment freshness against recorded evidence. Use `strategy-context` to check
mutable native plans too. Relevant priority changes, a new side interval or
changes to a continuing plan invalidate the assessment. An ordinary successful
journal entry alone leaves it current.

Update relevant precondition answers from the current problem, preserving native
failure records. Run `plan` for the current problem and prepare a valid ranking
when needed. Study new methods and admit new scopes through their normal reviewed
proposals. Then prepare this closed record:

```text
reassess --spec FILE:
  {assessment: StrategyAssessment, review: ResultReview}
StrategyAssessment = {
  context_digest: SHA256(CurrentContext), author: Provenance,
  what_changed: Text, remaining_obligation_ids: [ObligationID],
  considered_failure_ids: [EvidenceID],
  assessments: [{node_id: NodeID, strategy: Text,
    disposition: "continue"|"revise"|"defer"|"retire",
    reason: Text, next_action: Text, evidence_ids: [EvidenceID],
    failure_resolutions: [{failure_id: EvidenceID, changed_input: Text,
                          evidence_ids: [EvidenceID]}]}],
  plan_bindings: {NodeID: {problem_digest: Digest, preconditions_digest: Digest,
                         openings_digest: Digest, ranking_digest: Digest}},
  strategy_order: [{node_id: NodeID, strategy: Text}],
  next_hypotheses: [{statement: Text, evidence_ids: [EvidenceID],
                     success_criterion: Text, failure_signal: Text}],
  no_new_hypothesis_reason: Text|null
}
```

Classify every current nonterminal admitted strategy exactly once, including
those no longer promising. Cite context evidence for every decision and hypothesis
when evidence exists. Preserve exactly the current residual obligations and
explicitly consider every retained native failure. `strategy_order` contains
exactly the continuing strategies, in the reviewed execution order.
Respect active-node exclusion until a legitimate transition releases that node.
Changes to route priorities or deferrals require fresh assessment.
The next review must consider those recorded priorities. Its global
strategy order governs new research subject to native prerequisites, readiness
and deferrals. An administrative replan that leaves those choices unchanged does
not invalidate it. `plan_bindings` contains
exactly the continuing nodes, using the digests returned by `strategy-context`.
Their native plans must be current, and each continuing strategy must be legal
under its studies, opening ranking and existing walk. The native problem digest
uses the harness's JSON encoding; copy it from the response rather than recomputing
it with the controller's blob encoding.

`revise`, `defer`, and `retire` exclude a strategy from new research without
deleting its history, obligations, accounts or local reporting. Record either
new hypotheses with checkable success and failure criteria, or a nonempty
`no_new_hypothesis_reason` and an empty hypothesis list. Continuing an existing
method requires an explicit justification against the current evidence; inventing
a new method for every signal is not required.

Native failures are retained from controlled receipts and node observations,
including the last failure output when available. Clearing a mutable note cannot
restore a natively failed strategy in the same node. A reviewed successor using
that method must address each related failure with a concrete changed input and
checkpoint, acceptance, journal or run evidence recorded after the failure.
Related failures include logical ancestors, the same resource-account lineage,
and nodes with the same claim. A new slug or sibling alone is insufficient.

Obtain a separate reviewer through the [observed native adapter](#observed-native-review-delivery). Give the reviewer the original
claim, full current context, previous assessments and retained failures, referenced
immutable evidence, proposed assessment, studies, and current plans. Ask whether
each disposition follows from what changed, whether any failed method is being
repeated without its obstruction being addressed, and whether the next hypotheses
can advance the residual claim. Use `ResultReview` with
`subject_digest = SHA256(StrategyAssessment)` and
`claim_digest = SHA256(Contract.original_claim)`. All five findings are required.
The reviewer must differ from both the assessment author and every current
admission author in actor and attestation IDs. The shared adapter also verifies the
actual invocation, delivered packet and inspected context boundary. These checks
do not decide mathematical relevance from prose. Previous scientific assessments
and failures are intended continuity evidence, and are included explicitly.

A review of a strategy assessment that returns `revise` or `reject` is not
submitted, because it cannot authorize the reassessment. Read its `reason` and
its `objections`. Revise the assessment or the work that it depends on: for
example, record the checkpoint that an objection asks for and have it accepted.
Then obtain a new review of the revised assessment, with a new packet under a
new assignment id. `search reassess` refuses such a review when it is
submitted, with `native_review_not_approved` in either form of a non-approval
([Observed native review delivery](#observed-native-review-delivery)).

Submit the reviewed record with the current revision and a unique request ID.
The service freezes the context, assessment, review and native plans, and records
an `assessment-000001` style ID with its predecessor. Replaying the original
request returns its original result and cannot clear later progress. A new request
that reuses a recorded review output is not a replay. The service builds the packet
again from the current context and compares it with the packet the reviewer
received. A packet that omits a later assessment or carries any other change is
refused with `review_packet_mismatch`. A strategy packet has no permitted
difference, and a refusal writes no native event. Read
`search next --json` again after submission. An old assessment or a new `replan`
alone cannot authorize execution.

`reassess_strategies` takes priority over new research. Pending execution,
reconciliation, journal acknowledgement, required interpretation, result
verification and acceptance, due local cash-out, and audited root completion
retain their existing priority. Reassessment itself requires pending work to be
reconciled and terminal computations interpreted. `begin` binds purpose, context,
assessment and plan digests. A generic producer rechecks them at reservation and
launch, so an old pending move cannot run another producer after a new result.
Input-reviewed certificate and Lean verification can finish evidence under their
existing contracts. A verification-purpose reservation cannot start a generic
producer. Changes to native planning files after review or reservation are refused
before producer execution.

New controllers enable this policy in their initialization transaction. Old
event histories retain their original replay semantics. The current service
previews the upgrade read-only and activates it with the first successful new
`begin` or `reassess`; rejected requests commit no upgrade prefix. Historical
journal observations are recovered from their frozen acknowledged bytes. New
producer calls check research freshness even while finishing a historical
reservation. Existing recovery and result verification remain available.

Follow the links in `SEARCH_TREE.md` to the generated lineage for each
node. These are [recoverable views](#locked-command-construction-and-recoverable-projections).
The event log remains authoritative.

## Metered execution and native integration

Use these public specs. `begin` derives the move number, walk, account,
purpose and digests from the current record. No caller counter grants credit.
For example, the first move may use

```json
{
  "strategy": "prove-the-barrier-first",
  "entry": "axiomatise-the-method-and-build-a-near-miss",
  "pass": 1,
  "trigger_features": ["shape.known_bounds", "shape.proof_shape"],
  "step_cites": []
}
```

```text
begin NODE --spec FILE:
  {strategy: Text, entry: Text, pass: Int[1,3],
   trigger_features: [Text], step_cites: [Text]}
reconcile:
  {} (ordinary recovery; omit --spec or supply an empty object)
run NODE --spec FILE:
  Common plus exactly one tagged variant below
Common = {kind: "command"|"certificate"|"lean", step_dir: RelativeStepName,
  artifacts: [{path: RelativeAttackRootPath, digest: Digest, role: ArtifactRole}],
  external_dependencies: [{path: AbsolutePath, digest: Digest}],
  environment: {NonsecretEnvironmentKey: String}, dependency_enumeration: Text,
  timeout_seconds: PositiveInt, expected_outputs: [RelativeOutputPath]}
command adds {argv: [Text]}
certificate adds {input_review: ResultReview, input_modes: [InputMode]}
lean adds {input_review: ResultReview, input_modes: [InputMode], requested_declaration: Text,
  requested_type: Text, toolchain_inventory_digest: Digest,
  inspection_source_digest: Digest}
InputMode = {path: RelativeAttackRootPath, mode: Int[0,511]}
```

For compatibility, a minimal `begin` can omit move and pass. The controller
derives both from the journal. Supply the projected pass for new work.
An explicit move or pass must match. The controller also derives the walk and
checks the current studies, admitted method, claim and resource limits. The
journal line must match the reservation's entry, pass, walk, triggers,
citations and prior journal bytes. Begin preserves the problem bytes under
the original problem digest. If the problem changes during that move, the
journal intent records both versions and the exact native line. Both versions
must validate and retain the admitted claim. The reservation keeps its
original digest. The intent and acknowledgment bind the updated digest.
Set `problem_changed` by comparing the digest with the previous row or plan.

Check the [native budget](SKILL.md#the-budget) before reserving. Use
`current_pass` for the next move. After 8 moves start pass 2 at zero, after
16 start pass 3 at zero, and after 24 report 3/3 and 8/8 with `next_move: null`.
Preserve valid historical early advances and forfeited slots. Count legacy
mismatches by effective slot. `legacy_pass_mismatch`, `historical_entry_unknown`
and `historical_trigger_missing` are compatibility diagnostics. Never rename
old vocabulary. Require the projected pass, settled trigger fields and current
catalogue dispatch for every new move.

Historical problem digests retain their original encoding. Preserve the
distinction between sorted, compact JSON with ASCII escapes and a hash of
the original file bytes. For a stale plan, update the affected preconditions
and run `plan` again while preserving the journal, walk and failure history.

Check local, current-account and objective capacity independently. Reserve one
move against both managed totals, then convert reserved to used exactly once
at journal acknowledgment. `exactory math journal add SLUG --json '<move>'`
must match the outstanding reservation, including walk and citations. Preserve
the 14 fields and optional `literature_pivot_check` in [the move loop](SKILL.md#the-move-loop).
Never reserve another move while one remains outstanding.

Append preserves every original journal byte, including whitespace, blank
lines, CRLF and unknown fields. Add only a needed separator and the new row
with its derived problem digest. Recover interrupted writes only against the
intent's exact before or after digest. Preserve historical charges and report
mismatches. Never infer receipts from line counts or retry an uncertain append.
For a historical reservation without a frozen preimage, supply the original
problem via `--problem-before PATH` where supported. A problem transition
cannot change the claim, reset a budget or authorize execution.

Generic commands require an admitted finite task and its reviewed necessity,
complete input domain, outcomes and stopping condition. An analytical proof
admission does not authorize arbitrary computation. The controller binds the
actual task and inputs but cannot infer arbitrary code's mathematical purpose
from filenames or labels. Domain completeness and semantic correspondence remain
independent review responsibilities. Generic success never creates certificate
or kernel verification status.

Exact absolute local argv elements, including argv[0], are mapped from declared
artifacts beneath the attack root into the captured build tree. A relative local
executable containing `/` is resolved from the declared step directory. An
executable selected from a local PATH entry is also mapped to its declared frozen
artifact. An undeclared absolute local path is refused before reservation. This mapping is not
a shell parser: paths embedded in source code or compound option strings remain
part of the reviewed semantic/dependency boundary, not an OS sandbox guarantee.
External dependencies remain an explicitly trusted read-only boundary.

Every run records the actual permission mode of each frozen artifact, in artifact
order, and restores that mode separately on its input/build copies. Special
permission bits are unsupported. Native `input_modes` also belongs to the reusable
input-review subject; changing source permissions requires a new input-bound
review. Generic runs derive modes at reservation. Pre/post execution checks cover
copied bytes and modes, and verification audits bind run modes to the reviewed
specification. No input is made executable merely because another file needs it.

Before native reservation, an independent `ResultReview` must approve exactly
`{node_id, task, spec_without_input_review}` and the node's claim digest. The
reviewer must differ from the proposal author. Native argv is derived, not caller
supplied: certificate uses `/bin/sh check.sh`; Lean uses the resolved installed
Lake executable for `build`, then `env lean axioms-check.lean`. The subject uses
logical project paths and freezes that protocol's generated source. A matching
claim digest alone does not establish correspondence. Changed source, environment,
dependency inventory or verifier source needs a new input-bound review. Unchanged
retries can reuse the review, with a fresh charged run reservation each time.

Legacy verify reads `verification-review.json`. Its `step.json` may declare
`environment`, `external_dependencies`, `dependency_enumeration`, and (for Lean)
must declare `theorem` and `requested_type`, with optional `file`. The review is
stored immutably outside its own snapshot. Native `result.json`, `inspection.log`
and generated `axioms-check.lean` are output metadata, not frozen source inputs.
This exclusion does not authorize omitting actual checker dependencies. All other
local project files outside caches must be enumerated. Native PATH and resolved
verifier binaries are pinned. Environment values may be empty strings, but never
contain NUL; credential-like keys and loader/Python injection variables are refused.
The executor supplies bounded thread settings and does not inherit credentials.

The default limits remain eight moves per pass, three passes, 24 moves overall,
24 command units, 300 seconds per workload and one compute worker. Native and
generic paths share the same current-account transaction checks. A certificate or
generic workload reserves one command unit. A Lean workload reserves two units
atomically under one run ID. Build and inspection share one wall-time deadline.
A durably failed build releases only the inspection unit proven never started.
Uncertain crashes retain all reserved charges and prevent replacement. Rejected
preflight spends nothing. `len(runs)` counts workloads, not consumed command units.

The closed execution operation payloads are:

```text
move_reserved: {reservation: MoveReservation}
MoveReservation = {id, node_id, account_id, move, pass, strategy, entry, walk,
  trigger_features, step_cites, problem_digest, journal_prefix_digest,
  purpose: "research"|"verification", strategy_context_digest,
  assessment_digest: Digest|null, planning_digest}
journal_intended: {reservation_id, before_digest, after_digest, problem_digest,
  journal_line: NativeJournalLine,
  problem_transition?: {before: NativeProblem, after: NativeProblem,
    line: NativeJournalLine}}
journal_acknowledged: {node_id, move, reservation_id,
  journal_prefix_digest, problem_digest}
run_reserved: {run: RunReservation}
RunReservation = {id, node_id, account_id, reservation_id, kind, input_digest,
  spec_digest, task, computation_digest, strategy_context_digest,
  cwd, snapshot_root, output_root, commands, timeout_seconds,
  environment, threads, expected_outputs, dependency_enumeration,
  executable_bindings, reserved_units, token, requested_declaration,
  requested_type_digest, toolchain_digest, toolchain_inventory_digest,
  inspection_source_digest, publication_prestate, input_modes: [InputMode]}
executable_bindings = [{path: AbsolutePath, digest: Digest}]
publication_prestate = [{path: RelativeAttackRootPath, digest: Digest|null}]
run_launched: {run_id, token, identity: {pid, process_group, start_identity, token}}
run_finished: {run_id, token, status: "terminal"|"indeterminate",
  started_units, charged_units, result_digest, termination,
  legacy_result: PathDigest|null, legacy_inspection: PathDigest|null,
  outputs: [PathDigest], inspection: Inspection|null}
PathDigest = {path, digest}
Inspection = {printed_type_digest, source_digest,
  declaration_axioms: [Text], correspondence_axioms: [Text]}
```

New service operations always include the strategy fields above. Historical
move reservations can omit the four fields from `purpose` through
`planning_digest` together, historical run reservations can omit
`strategy_context_digest`, and historical journal intents can omit `journal_line`.
These legacy shapes preserve original replay; they provide no public bypass for
new research. A present journal line is checked against the reserved entry and
the frozen appended bytes, and must equal the transition line when one exists.

The authoritative run adds `status: reserved`, `identity: null`, zero started and
charged units, and null result/termination on reservation, then retains lifecycle
facts. Native-only metadata is null for generic runs. Existing frozen-input and
terminal verification result formats below are unchanged. A generic result is
`{schema_version: 1, kind: "command", run_id, claim_digest, input_digest, commands}`;
it is execution evidence only. Each command retains exact argv, exit code and
immutable stdout/stderr digests. Streams and each expected output are bounded to
1 MiB. Expected outputs are written beneath `EXACTORY_OUTPUT_DIR`, separately from
the build directory.

The executor creates immutable input and separate working/build and output
directories beneath `.search/runs/RUN`. A launcher acquires its ownership lock,
persists PID/process-group/start identity and a random token, then waits on a pipe.
The controller durably acknowledges that identity before sending the token that
permits mathematical execution. Every attempted command gets a durable started
marker. The launcher records bounded outputs and a terminal token-bound receipt.
Reconciliation commits that original result exactly once. No marker means an
uncertain charged run, not permission to retry. Recovery does not signal an
uncertain PID and never reruns the job. Timeouts terminate only an owned live
child process group; uncertain descendants block replacement.

Shared external dependencies remain an explicitly trusted read-only boundary,
not an OS-hermetic sandbox. Installed Lean files have a content-addressed
provenance inventory `{root: AbsolutePath, files: [{path: RelativePath, digest}]}`.
Exact membership and hashes are checked before launch, between the two commands,
after execution and during full acceptance/completion audits. The existing pinned
installation is resolved without downloading or asking elan to select another
toolchain. The controller does not install software or change trust settings.

Lean inspection captures the complete original printed type between unique
delimiters. It generates the named `exactory_correspondence` theorem of the
requested source type and records both that theorem's and the original theorem's
axioms. A successful expected-type assignment can insert coercions; checking only
the original theorem misses their dependencies. Both axiom records must satisfy
policy. The requested type digest remains in the existing terminal record; the
complete printed type, generated source and both axiom lists remain run provenance.
Pretty-printed text equality is not a general type-equivalence proof.

Native results and the complete Lean inspection stdout are published once at
their recorded project paths. Recovery checks the pinned previous or exact target
bytes before writing; intervening edits cause `recovery_conflict`. Final checked
packages must include the exact accepted result and inspection versions as well
as accepted input versions across the manifest closure. A refreshed package cannot
substitute another run's plausible result. Conflicting accepted path versions are
reported explicitly.

Native non-journal operations use `native_intended` with exactly
`{id,node_id,command,args_digest,pre_digest,output_paths,ownership_digest,strategy}`.
`strategy` is the failed method for `fail` and null for other commands; historical
intents may omit it. The pinned pre/post
snapshot blob is `{files:[{path,digest}]}` and the args blob contains the original
native command arguments. Native success writes a
durable receipt before acknowledgement. `native_acknowledged` is exactly
`{id,outcome:"succeeded"|"unchanged",post_digest}` or
`{id,outcome:"failed",post_digest,diagnostics:[Text]}`. A caught validation failure
may record permitted changes such as removing a stale unit stamp without claiming
success. Missing receipts are not inferred from file presence or absence. A
conflict preserves the user's files and reports the original intent and command.
Unresolved native intents block new research mutations. Reconcile does not replay
an unknown native operation or duplicate a prior acknowledgement.

Ordinary `reconcile` also repairs an admitted node that an earlier release left
without an initialization effect and without `journal.jsonl`. It records the missing
`initialize_workspace` effect, whose snapshot lists only the absent skeleton files.
If such a node has a recorded move, the missing journal held research history, and
reconcile refuses with `recovery_conflict`
(`Missing journal has recorded moves; restore it before reconciliation`). A node
whose journal exists, including one repaired by hand or populated, receives no new
effect, and a node imported by adoption is not touched. The repaired node's native
observations are recorded by a later reconciliation, after its files exist.

Before recording the intent, the synchronous native invocation exclusively locks
its fresh `native/ID.lock` file and retains that descriptor through all native
writes and acknowledgement. Its immutable ownership blob is
`{id,pid,start_identity,device,inode}`. The lock file is never unlinked or recreated
by the protocol. The invocation closes its descriptor on stack termination;
process death also releases OS ownership. Reconciliation must acquire that exact
recorded lock before acknowledging a terminated invocation. A stored PID alone
is not proof of liveness or death. A live lock, a missing lock, or replaced ownership
evidence blocks reconciliation, even when a receipt exists. Only the owning
invocation can acknowledge its own durable receipt while retaining the lock.
With no receipt, an acquired original lock and exact unchanged pre-state permit
an unchanged acknowledgement; changed state remains ambiguous.

An ambiguous changed state returns `recovery_conflict` with `intent_id`,
`original_command`, the pinned `original_args`, and exact absolute
`conflicting_paths`. Stop at operator handoff. Preserve those files, the intent,
its argument/pre-state/ownership blobs, the original lock file, and any receipt.
This release provides no replay or automatic overwrite for an ambiguous native
effect. Do not rerun the uncertain command, edit controller records, infer success
from matching output bytes, or restore files merely to make reconciliation pass.
An operator must inspect the preserved evidence and determine a supported repair
before work continues. Ordinary reconciliation only consumes an existing valid
receipt, or acknowledges the exact unchanged pre-state after acquiring its lock.
Within a managed objective, use reviewed proposal, review and admission for
native children. Managed journal and verification writes require a current
reservation. Standalone native inspection needs no controller. Preserve
`parent.json` ancestry separately from logical lineage.

For either kind of attack, [plan and rank](SKILL.md#stage-4-precondition-scan)
against complete problem fields and `preconditions.json` in strategy-map or
named `strategies` array form. `fail` preserves the form and answers, stamps
`failed_after_move` and regenerates openings. Keep the walk when updating a
stale plan. Respect [study freshness](STUDY.md#study-freshness) at each boundary.

Native observations retain cash-out stages, actual local finish, failure and
stagnation facts. Exact controlled producer receipts/results request verification,
snapshot or acceptance without conferring proof credit. The observations are
scoped to the node that produced the work. The acknowledgment of a journal or
native command is recorded alone; the facts of the producing node are then
observed in a separate event (`integration.refresh_producers`). When that
observation fails, the acknowledgment stays recorded, and the command returns
`recovery_required` with the node IDs to refresh under `node_ids` and the
`reason`; `search refresh` with those IDs completes the observation. A
checkpoint or an acceptance whose origin is a journal move observes its origin
node in its own event, and one whose origin is an external result observes no
node. Ordinary `reconcile` observes, in a separate event, the producers of the
acknowledgments it recorded and of the runs that became terminal. Stop observes
every admitted node ([Hook lifecycle](#hook-lifecycle-and-supported-host-boundary)),
and `search refresh` observes a named batch
([Filesystem service and CLI](#filesystem-service-and-cli)). A same-claim historical checkpoint with
another move, run or input snapshot cannot advance the current result frontier.
Begin may service an exact verification frontier, but not a snapshot/acceptance
frontier. Local finish is separate from root proof closure. Bounded read-only
status adds `process_observations` with live, terminal, pending_reconciliation or
indeterminate per run. A recorded active/launched state is not proof of liveness;
only current launcher ownership establishes live. Evidence freshness remains
unchecked unless an explicit full audit has succeeded.

## Pure model and storage integration

The controller replays `.search/tree.json`. Historical event policy v1 and
v2 retain their original bytes, results, review bindings and accounting.
Current operations record the observations needed for deterministic replay.
Reading history never inspects live evidence as part of the reducer. Explicit
audit and fresh reliance compare actual files and attestations separately.
Never inject events or edit the tree. Stored event and receipt schemas are
internal. For public inputs use [the command table](#filesystem-service-and-cli).

Digests use `SHA256(canonical_bytes(record))`. Canonical JSON is sorted-key,
compact, UTF-8, finite JSON, with Unicode preserved. Records are inline in the
event for pure replay and include their input digest. The service also stores and
checks the corresponding immutable blobs. Pure validation checks bindings; it
does not claim that an artifact or attestation has been externally authenticated.

All record shapes below are closed. All listed fields are required, including
nullable fields. Unknown fields and enum values are errors. Text must be nonempty
unless stated otherwise. Lists of IDs/text must be unique. Integer allowances do
not accept booleans.

## Contract, claims, and scopes

Contract fields:

```text
schema_version: 1
original_claim: Claim
assumption_ids: [ID]
root_obligation: "obligation-000001"
root_attack_slug: Slug
requested_outcome: "proof" | "decision"
proof_policy: "reviewed" | "certificate" | "lean-kernel"
required_deliverables: [Text]
resource_policy: {
  max_total_moves: PositiveInteger | null,
  max_total_runs: PositiveInteger | null,
  max_workers: PositiveInteger
}
```

The original claim's assumptions and proof policy must match the contract. The
first root obligation is fixed; proposals never edit it. The service assigns
`objective_id` when it initializes this contract. The reducer accepts a nonempty
objective ID supplied by that service. Slugs use `[a-z0-9][a-z0-9_-]*`.

Claim fields are `statement: Text`, `quantifiers: [Text]` (a JSON array of strings), `assumption_ids: [ID]`,
`proof_policy: Policy`, and `scope: Scope`. Assumptions name contract assumptions
or already declared obligations. An added assumption is explicit in the claim;
it does not discharge an unconditional target.

Choose one of these scope shapes.

```text
{"kind": "named", "name": "general quantified obligation"}
{"kind": "case_ids", "case_ids": ["case-a", "case-b"]}
{"kind": "integer_interval", "lower": 5, "upper": 15,
 "lower_inclusive": true, "upper_inclusive": true}
```

Case lists are nonempty. Integer intervals must contain at least one integer,
including after applying endpoint flags. Infinite domains use named quantified
obligations. No symbolic set parser or inference from prose is provided.

## Proposal

```text
schema_version: 3 (versions 1 and 2 are historical replay)
author: Provenance
category: "main" | "coverage" | "standalone"
relationship: "main" | "prerequisite" | "coverage" | "alternative" |
              "continuation" | "standalone"
slug: Slug
role: "research" | "verification"
claim: Claim
target_obligation: ObligationRef | null
logical_parent: NodeID | null
native_parent: NodeID | null
anchor: {kind: "objective", digest: ContractDigest} |
        {kind: "checkpoint", checkpoint_id: CheckpointID, digest: CheckpointDigest}
inherited_evidence: [SHA256]
inherited_assumption_ids: [ID]
hypothesis: Text
method: Text
applicability: Text
success_criterion: Text
failure_criterion: Text
parent_effect: Text
studies: {
  problem: SHA256, novelty: SHA256,
  strategies: [{method: Text, digest: SHA256}]
}
contribution: {
  route: RouteRef | null, deduction: Text, necessity: Necessity | null,
  coverage: Coverage | null, standalone: Standalone | null
}
task: {
  kind: "proof" | "finite_decision" | "finite_proof" | "counterexample_search",
  purpose: Text, input_domain: Text
}
computation: ComputationContract | null  (required in versions 2 and 3; absent in version 1)
foundation: FoundationReference | null  (required field in version 3; null only for research)
limits: {
  max_moves: Integer[1,24], max_runs: PositiveInteger,
  timeout_seconds: PositiveInteger, workers: PositiveInteger
}
account: {
  mode: "new" | "inherit" | "renew", account_id: AccountID | null,
  basis_checkpoint_id: CheckpointID | null,
  basis_checkpoint_digest: SHA256 | null, justification: Text
}
equivalent_node_ids: [NodeID]
checkpoint_criteria: [CheckpointCriterion]
retreat_criteria: [RetreatCriterion]
decomposition: Decomposition
```

Use the flat proposal. Include applicable `inputs` and `review_workspace`
as delivery fields. Preserve historical proposal envelopes for replay.
`propose` and `admit` verify the actual nonempty immutable problem, novelty and
strategy study files against the supplied digests. `begin` requires a matching
claim, admitted method, current plan and nonempty selected strategy study.
`run` audits studies, foundation, assessment, inputs and dependencies again.

The normal template supplies 24 moves, 24 runs, 300 seconds, and one worker. Worker
counts cannot exceed the contract. Eight moves per pass, three passes, and the
24-move local cap remain mandatory in the execution integration. A continuation
retains its predecessor's admission category and exact account. A native parent
is a controller node ID whose node must be unfinished and not itself a native
child; generated lineage resolves its display slug without rewriting native files.

A direct attack on the original objective can use `route: null`; its claim must
match the original obligation exactly. Other main/coverage targets require a
proposed route connected to the root. Route admission is not bridge acceptance.
Standalone admission requires `target_obligation: null`, no root route, and no
root decomposition. Its immutable `claim_digest` is the standalone claim identity
bound into its node. It creates no root coverage.

The objective anchor applies to an initial attempt with no inherited evidence.
A logical successor must bind an existing checkpoint, and inherited evidence must
be contained in that checkpoint's `evidence_digests`. Hypothesis anchors preserve
lineage but do not create proof or budget credit. A selected method needs its own
strategy-study entry. All text assessments are inspected by independent reviewers;
nonempty text is a structural requirement, not mathematical certification.

Necessity fields:

```text
obligation_id: ObligationRef | null
omission_consequence: Text
domain_justification: Text
outcomes: [{outcome: Text, next_action: Text}, ...]
stopping_condition: Text
```

All finite task kinds require this record. It must bind the targeted obligation;
only a standalone task uses null to bind its own prospective claim. The outcomes
must contain at least two distinct alternatives, with explicit next actions.
Independent review assesses whether the omission really blocks progression,
whether the finite domain suffices, and whether the outcomes and stopping rule
cover the stated decision. A generic strategy/checker disclaimer is insufficient.
Finite-decision admission itself never closes an obligation. Execution
guards bind every run to this admitted purpose, domain, and allowance.

Coverage fields are `parent_obligation: ObligationRef`, `scope: Scope`,
`partition_route: RouteRef`, and `subset_deduction: Text`. Only coverage proposals
carry this record. The subset must equal the target scope and stay within the
parent's finite interval or explicit cases. Named subsets require exact named
scope identity. The target must be a premise of the declared parent route. Full
partition exhaustiveness and bridge proof remain acceptance obligations.

Standalone fields are `prospective_theorem: Text`, `primary_sources: [SHA256]`,
`strongest_known_result: Text`, `mathematical_contribution: Text`, and
`significance: Text`. Primary sources are nonempty pinned study/source digests.
Only standalone proposals carry this record.

## Reviewed decomposition and criteria

```text
Decomposition = {
  obligations: [{key: Slug, claim: Claim}],
  routes: [{
    key: Slug, conclusion: ObligationRef, premises: [ObligationRef],
    bridge: ObligationRef, alternative_order: [NodeID]
  }]
}
```

`new:<key>` references another entry in the same proposal, separately within the
obligation or route namespace. Other references are stable IDs already in state.
New stable IDs are assigned only at admission. Repeated structurally equivalent
obligations reuse the existing identity. Route premises are ordered and nonempty;
premises and bridge are distinct. Cycles, dangling references, and targets that
cannot reach the root are rejected. `alternative_order` names already admitted
nodes targeting the route conclusion. Later replan events own order amendments.

Every checkpoint criterion has `kind`, `criterion_id`, and `explanation`, plus
exactly the fields in the table. The list is nonempty and criterion IDs are unique.

| Kind | Additional fields |
| --- | --- |
| `accepted_obligation` | `obligation_id: ObligationRef` |
| `accepted_case_set` | `obligation_id: ObligationRef`, `case_ids: [Text]` (nonempty) |
| `accepted_standalone_claim` | None; only a standalone proposal may declare this criterion |
| `verified_reduction` | `obligation_id: ObligationRef` |
| `verified_obstruction` | `route_id: RouteRef` |
| `verified_strategy_obstruction` | `obligation_id: ObligationRef`, resolving to the proposal's target obligation |
| `hypothesis_recorded` | None |

A standalone proposal has no target obligation, so it cannot declare
`verified_strategy_obstruction`.

Retreat criteria are nonempty and have exactly `kind` and the corresponding field:

| Kind | Additional field |
| --- | --- |
| `strategy_failure` | `strategy_id: Text`, matching a studied method |
| `move_limit` | `threshold: PositiveInteger` |
| `run_limit` | `threshold: PositiveInteger` |
| `stagnation_window` | `threshold: PositiveInteger` |
| `method_prerequisite_failed` | `obligation_id: ObligationRef` |

The controller evaluates these declared criteria against observed facts.

## Review and provenance

For `exactory math search review --spec FILE`, submit a flat object with
`target_id`, `kind` (`proposal`, `result` or `recovery`), `decision`,
`reviewer` with `id` and `attestation_id`, and the applicable `findings`,
`blocking_objections` and `workspace`. Never nest this submission under
`review`. Keep the following reviewer evidence distinct from the command
envelope. It describes the approval bound to the subject.

```text
Provenance = {source: "host" | "operator", actor_id: Text, attestation_id: Text}
Review = {
  schema_version: 1, subject_digest: SHA256, claim_digest: SHA256,
  reviewer: Provenance, decision: "approve" | "revise" | "reject",
  findings: {
    root_connection: String, mathematical_substance: String,
    assumptions: String, scope: String, equivalence: String,
    necessity: String, novelty: String, significance: String, renewal_basis: String
  },
  unresolved_objections: [{blocking: Boolean, description: Text}]
}
```

The subject digest covers the full immutable proposal, including studies, task,
limits, and decomposition; the claim digest covers its exact claim. Reviews never
occur inside their own hashed subject. The author and reviewers must have distinct
actor IDs and attestation IDs. Two reviewers of one proposal must also differ in
both fields. Historical host/operator records retain their original provenance.
New independent reviews use the observed assignment described below; a declared
name or an imported assertion cannot establish independent delivery.
`source: "model"` is not accepted.

All reviews used for admission must approve and have no unresolved blocking
objection. Main and coverage need one independent approval. Standalone needs two.
All require nonempty mathematical-substance, assumptions, scope, and equivalence
findings; main/coverage also require root connection, standalone requires novelty
and significance, finite tasks require necessity, and renewal requires renewal
basis. Inapplicable findings use empty strings. Admission reviews cannot be added
or changed after admission. A revise/reject outcome needs a revised proposal and
new bound reviews; it cannot be hidden by adding an optimistic review.

### Observed native review delivery

Proposal `Review` and recovery-review shapes remain unchanged. `ResultReview`
version 2 adds the openness finding; new acceptance requires this version.
New approvals use `source: "host"`, the actual shared reviewer ID as `actor_id`,
and `attestation_id: "review-assignment:ASSIGNMENT_ID"`. Choose the assignment ID
before exporting the packet. The service binds that exact assignment's observed
output, root, objective, subject, claim, contract and evidence. It rejects an
author-edited output or an unverified, changed or contaminated reviewer context.
No research intent, strategy dossier, bar or value record is required here.

For an existing proposal or checkpoint use `search review-packet ID --json`.
For objective closure omit both ID and spec. Check `packet_sha256` and
`subject_envelope` against the selected target. A checkpoint also has
`checkpoint_sha256`. Deliver verified [analytical attachments](#analytical-checkpoints-and-acceptance)
when present. Keep the operator summary out of blind delivery.

For an exact prospective subject use `search review-packet --spec FILE --json`
without a positional ID. For example, a reassessment uses `kind: "result"`,
the assessment excluding its review, and the original claim digest. The
exporter checks supplementary inputs and returns the bound packet. Submission
rebuilds the packet against the current context and rejects any changed
assessment, omitted evidence or stale subject. The prospective spec is

```text
review-packet --spec FILE:
{kind: "proposal"|"result"|"recovery", subject: ExactNativeSubject,
 claim_digest: SHA256|null,
 reviewer: {source: "host", actor_id: ReviewerID,
            attestation_id: "review-assignment:ASSIGNMENT_ID"},
 inputs: [Input], openness?: OpennessMinimum}
```

Use `proposal` for a proposal `Review`; use `result` for a `ResultReview`,
including strategy reassessment, amendments, verifier input/policy, acceptance
and closure; use `recovery` for the original recovery review without a claim
digest. Recovery alone uses `claim_digest: null`. `subject` is exactly the native
record whose canonical hash the existing review contract requires, excluding its
review. Supply any as-yet uncommitted referenced native files through `inputs`.
Every file pinned in `inputs` reaches the packet by its exact digest, also when no
exported record references it. The exporter lists each as `{kind, digest, artifact}`
in `scientific_context.supplementary_inputs` (`schema_version` 1), where `artifact`
is the descriptor of its evidence entry, and delivers its bytes as evidence. The
export checks each digest under the rule of its `kind`, raw bytes for `artifact`
and strict canonical JSON for `blob`, and refuses a pinned file that does not
match (`digest_mismatch`).
When the review returns, the controller checks that list against the packet's
evidence (`review_packet_mismatch`) and does not import the files again. The
delivery gives the reviewer the bytes and gives no proof credit. A packet exported
without `inputs` keeps its earlier form.
The exporter captures typed verifier inputs, adoption/recovery snapshots, and
strategy context and plans under their existing exact-byte contracts.
An adoption allowance whose subject contains `proposal_digest` and
`snapshot_digest` needs those exact unpublished blobs and their referenced
artifacts in `inputs`; a digest alone cannot supply their contents.

For a resolved openness review, supply `openness: OpennessMinimum` below. The
exporter delivers it as `scientific_context.openness_minimum`, together with the
exact common search/reading records and their captured responses and source
bundles. The reviewer returns that same declaration as `findings.openness.minimum`
and binds its search and reading digests in `findings.openness.evidence`. The
records must exist in this objective's associated common review store; copying a
record from another workspace does not establish that association.
`OpennessMinimum` has no delivery priority of full texts, and a text route never
withholds a body of this packet by priority. It still omits binary originals,
which a text route never carries. A problem record exports its openness packet
with `exactory problem openness-export --spec openness.json`.

### Isolated same-family subagent reviews

When an external cross-family route is unavailable and workspace policy uses an
isolated same-family subagent for native `math-solver` review, submit
`search review` with `reviewer.attestation_id: "isolated-same-family:<id>"` and
`reviewer.isolated_subagent`:

```text
reviewer.isolated_subagent = {
  host: "codex" | "claude" | "antigravity",
  model_family: Text,
  subagent_id: Text,
  blind_packet_sha256: SHA256,
  artifact_path: RelativeWorkspacePath,
  artifact_sha256: SHA256,
  author_context_excluded: true
}
```

The JSON file at `artifact_path` (confined inside the workspace, with no
symlinks, verified against `artifact_sha256`) must be a strict JSON object with
these required bindings:

```text
IsolatedRefereeArtifact = {
  decision: "approve" | "revise" | "reject",
  target_id: TargetID,
  packet_sha256: SHA256,
  reviewer_id: ActorID,
  subagent_id: Text,
  blocking_objections: [Text],
  objective_id?: ObjectiveID,      // required for checkpoint targets
  contract_digest?: SHA256,        // required for checkpoint targets
  classification?: "analytical" | "computational",
  findings?: {openness?: {outcome: "supported_open"|"already_solved"|"unresolved",
                          minimum?: OpennessMinimum, evidence?: [SHA256],
                          searched_at?: Text, statement_digest?: SHA256,
                          coverage?: Text, reason?: Text}}
}
```

Example checkpoint artifact (`work/reviews/ckpt-01.json`) and submission:

```json
{
  "decision": "approve",
  "target_id": "checkpoint-000001",
  "objective_id": "objective-000001",
  "contract_digest": "<64-hex-contract-digest>",
  "packet_sha256": "<64-hex-packet-sha256>",
  "reviewer_id": "sub-ckpt-1",
  "subagent_id": "conv-ckpt-1",
  "blocking_objections": [],
  "findings": {"openness": {"outcome": "supported_open"}}
}
```

```json
{
  "target_id": "checkpoint-000001",
  "kind": "result",
  "decision": "approve",
  "blocking_objections": [],
  "reviewer": {
    "id": "sub-ckpt-1",
    "attestation_id": "isolated-same-family:ckpt-1",
    "isolated_subagent": {
      "host": "antigravity",
      "model_family": "google",
      "subagent_id": "conv-ckpt-1",
      "blind_packet_sha256": "<64-hex-packet-sha256>",
      "artifact_path": "work/reviews/ckpt-01.json",
      "artifact_sha256": "<64-hex-artifact-sha256>",
      "author_context_excluded": true
    }
  },
  "findings": {"openness": {"outcome": "supported_open"}}
}
```

The controller verifies the confined workspace artifact bytes against
`artifact_sha256`, checks the referee envelope against `target_id`,
`blind_packet_sha256`, `reviewer_id`, `subagent_id`, `decision`,
`blocking_objections`, checkpoint `objective_id` and `contract_digest`,
`findings.openness`, and (when `minimum` is present on either side)
bidirectionally binds `findings.openness` (`minimum`, required `evidence`,
required strict `YYYY-MM-DD` `searched_at`, `statement_digest`, `coverage`,
`reason`) to the referee output and validates it on the store side against the
associated workspace store (resolved via one authoritative lookup that rejects
conflicting `--workspace-root` and `spec.workspace` paths with
`workspace_conflict`, falling back to ancestor discovery) at review, accept,
complete (including contributing route and proposal reviews), audit (across all
active contributing reviews on open and closed objectives), and Option B
delivery. It refuses artifact reuse across reviews and requires distinct `subagent_id`
values on standalone proposals. Stored reviews carry
`standing: "isolated_same_family_review"`,
`independence_standing: "single_family_degraded"`,
`performer_independence: "isolated_same_family"`, and no instrumented
`isolation_assurance_tier`.

`search status` exposes `review_standings` with counts by provenance
(`verified_assignment`, `isolated_same_family_review`,
`local_unattested_review`), per-independence counts, `closure_review_standing`
(including derived `openness_minimum_standing`: `store_validated_current`,
`stale_against_live_store`, `store_validated_at_admission_store_unavailable`,
`unvalidated_historical_minimum`, or `omitted`), and
`supporting_reviews_standing` separately. `SEARCH_TREE.md` and
`final/math/SUMMARY.md` render
`## Review Standing` and `## Acceptances` with explicit non-instrumented
subagent provenance (`host`, `model_family`, `subagent_id`). Calling
`search review-packet` without a positional target or spec exports the objective
packet with `target_id` and `subject_envelope.target_id` normalized to
`objective_id`. Isolated same-family lineage is never conflated with observed
external-route attestations and is refused by `search deliver-attempt` and
`search deliver-closure` (`isolated_same_family_delivery_unsupported`).

Before it writes the packet, `review-packet` checks the declaration against the
records of that store, in this order: the minimum's schema (`invalid_record`);
`statement` equal to the statement of the claim that `claim_digest` names
(`openness_statement_mismatch`); every material search of the declared
formulations bound (`openness_search_stale`, details `search_ids`); every entry
of `reading_digests` the digest of a `reading` record
(`openness_evidence_mismatch`, details `reading_digests`); each binding, in the
order of `searches`, with a `search_digest` that names a `literature_search`
record (`openness_search_missing`, details `formulation` and `search_digest`),
a formulation that is the statement or a declared neighbour
(`openness_search_missing`, details `formulation`, `search_id` and
`search_digest`) and a search that addresses it, that is, its `question` is the
formulation's exact text or that text is one of its `queries`
(`openness_statement_mismatch`, the same details); and every formulation bound
(`openness_search_missing`, details `formulations`). When `claim_digest` names
no claim of the subject or the native state, the export refuses with
`claim_mismatch` before these checks. A `recovery` spec has no claim digest, so
it cannot carry `openness`. A refused export writes no evidence object. After
the repair, export again under the same assignment id. `accept` and `complete`
make the same checks again on the returned minimum, with the evidence checks of
[Checkpoints and accepted results](#checkpoints-and-accepted-results).

The reviewer reads the whole packet. Its reading units are the captured
responses of the bound searches, the extracted full texts of the originals that
the bound readings pin, and the bound search and reading records, each record as
its exact JSON text. On a text route (`claude_cli_v1` with an input limit of
1,300,000 characters, `codex_cli_v1` and `codex_cli_framed_v1` with 1,048,576)
`exactory review assignment` first asks the admission of the protocol
`exactory-openness-reading-math-v2` (since 0.93.0). A packet that it admits
is a reading chain under math v2, whatever its size: the chain has a stored
capacity plan, takes over the reading turns of earlier chains of the same
reviewer that still verify, and takes its final in one request. A packet that
math v2 refuses stays a single turn only when those units together are at
most 120,000 characters and the fitted request carries each of them complete
within the limit; in every other case it starts a reading chain under the
protocol `exactory-openness-reading-math-v1`, the math form of the chain that
a problem openness review uses. On a route without a local input limit the
packet stays a single turn. The receipt of the assignment states the choice
in `protocol_selection`. The rest of this paragraph describes the chain under
math v1; the
[CLI reference](../../docs/research-cli.md#problem-creation) states what a
chain under math v2 holds.
It records `reading_chain:
{first_assignment_id, turn}` on the assignment, which becomes reading turn 1,
and builds that turn. Each reading turn delivers at most 120,000 characters of
new unit text, whole units or consecutive parts of a longer body, in this order:
the captured responses in the order of `minimum.searches` and then of each
search record's `responses`, the full texts by version id and text digest, the
search records in the order of the minimum, and the reading records by record
id. The native subject, a checkpoint or the closure subject, stays the subject
of the review, and the chain delivers no statement record. The reviewer returns
notes and verbatim excerpts, which the harness checks against the bound bodies,
and can request bounded passages. Every turn is a fresh input, and a compact
reading record carries the earlier turns. The packet must carry every response
body, full text and record as evidence. A missing one refuses the assignment
with `openness_reading_incomplete`, and a capture recorded after the export
never enlarges the chain. The [CLI reference](../../docs/research-cli.md#problem-creation)
describes the turn packets, the reading record, the excerpt and passage rules,
the final turn and the refusal codes.

```sh
exactory math --attack-root attack search review-packet --spec native-review.json --json
```

Use the associated review workspace and the exact exported packet for
the shared commands. Packet export is read-only and records no approval.
For common-store delivery retain the immutable `native_packet` artifact
reference with its checked raw identities. Confirm the canonical digest
and resolve shared probe origins before relying on normalized evidence.
If original bytes cannot be recovered, supply the original artifact.

Register and actually probe a supported reviewer route using
[the shared route instructions](../../docs/research-decisions.md#commands-and-shared-state).
Create this assignment with the returned `native_packet` reference:

```text
{id: ASSIGNMENT_ID, route_id: VerifiedRouteID, dossier_id: null,
 role: "native_math", reviewer_id: ReviewerID, author_id: ActualAuthorID,
 context: {native_packet: ArtifactRef}}
```

`author_id` names the author of the reviewed work. When the workspace is a
problem record, it names one of the authors that `exactory problem init` recorded, also
when the session that wrote the proposal or the result has another name.
Another value is refused with `problem_author_unknown`, and the details of the
refusal list those authors under `authors`.

Use `exactory review assignment --workspace WORKSPACE --file assignment.json`
and `exactory review run --execute --workspace WORKSPACE --assignment-id ASSIGNMENT_ID --id ATTEMPT_ID`,
each with its current `--expected-revision` and unique `--request-id`.
Use file mode for recorded review data. Live invocations are real
reviewer calls and must remain within the user's authorized resources. Read the
retained observed output and submit it unchanged in the appropriate native
command. On the Claude route that output can be the last object of an answer
whose earlier objects were withdrawn. Each withdrawn object is followed by a line
that is exactly `RETRACTED`. The whole original text stays in the response under
`execution.result_text` with `self_corrected: true`. Submit the retained output,
not the raw text. An answer with a second object and no marker, or with prose
between the blocks, is a failed attempt on every route. For native verification,
save that exact input `ResultReview` as `verification-review.json`. The shared
runner retains rejected result/recovery responses, but they cannot be converted
into approve-only native records.

For stored targets, record the bound decision through `search review`.
A `revise` or `reject` decision preserves the reason and objections. It grants
no approval. For prospective work requiring an approved review, keep the
refusal and address the objections before resubmitting. Export a changed
subject in a fresh packet and obtain a new assignment.

In a reading chain, check `exactory review series --workspace WORKSPACE
--assignment-id ASSIGNMENT_ID` for the current state and outstanding work.
Keep the reviewer, route, author and packet fixed. Each subsequent turn
binds the prior assignment in `context.prior_assignment_id`. The previous
turn must be ready and have a valid reading answer. Retain verified excerpts
and passage requests until every unit has been read. The final turn uses
the native packet with the reading record of the
earlier turns, on the prompt of the final turn. Only as far as its request
needs to fit the route limit, the final turn withholds bodies that reading
turns delivered complete (full texts largest first, then captured responses,
reading records and search records), then the notes of the earliest turns, and
never an excerpt or a passage. The final turn returns the `ResultReview`, or a
reading answer with at least one passage request while the passage allowance
has characters left. A further final turn, assigned in the same way, then
delivers those passages. At least one request of such an answer must deliver
characters. An answer whose requests all have an absent anchor, name no single
stored body, or exceed the remaining allowance is refused with
`invalid_reading_response`. Inspect `exactory review state --assignment-id ID`
and the outstanding work in `exactory review series --assignment-id ID`.
The series command reports `done` (exit 0), `stop` or `handoff` (3), or `wait`
(4). Use `exactory review run --execute` for an authorized live call. Never
replace an uncertain call automatically. Preserve the packet, evidence,
objections, verified turns and route limits. A stopped review cannot authorize
acceptance, completion, set-aside or termination.

A packet without an openness minimum that does not fit one input of a text
route with a local input limit is delivered as a series of fresh-input turns
under the [version 2 review parts protocol](../../docs/research-cli.md#reviews-in-fresh-parts).
`exactory review assignment` records `review_parts` on the first turn.
Each later assignment names `context.prior_assignment_id` and the final
turn returns the
native output. Its `attestation_id` names the
first turn as well. `accept` and `complete` find the final turn of the series,
verify the whole series and store its receipts as `reading_turns` with empty
unit lists; the supplied native packet must equal the series' logical packet
(`review_packet_mismatch`), and an incomplete series is refused with
`review_parts_incomplete`. A packet with an openness minimum keeps its reading
chain.

The packet retains the original objective and proof policy, exact subject,
required scientific context, previous relevant strategy assessments and failures,
and immutable evidence closure. Missing content references are explicit;
reviewers must not approve obligations they cannot inspect. The original native
scientific checks remain required. Selected certificate/Lean executables have
explicit path, digest and size in `execution_provenance`; their machine code is
not presented as scientific text. The native executor still verifies their bytes
and the complete typed toolchain inventory. Unsupported binary scientific input
requires a supported exact-byte delivery mechanism, and is never silently turned
into executable provenance.

When a native command binds a review, the service builds the packet again from the
current state. It compares that packet with the packet the reviewer received, as
canonical JSON bytes, so `1`, `true` and `1.0` differ. One difference is permitted,
for a proposal review only. The proposal must be `standalone` in category and
relationship, anchored to the objective, with `account.mode: new`. It must have no
`native_parent`, no `logical_parent`, empty `equivalent_node_ids`,
`inherited_evidence`, `inherited_assumption_ids` and claim `assumption_ids`, and
no computation `dependencies`. For such a proposal, a node with a different claim
can have moved from `admitted`, `active`, `waiting` or `result_ready` to `finished`
since the export. The service restores that node's earlier status and the strategy
inventory derived from it. The rest of the packet must then match exactly: the
evidence closure, the reviewer, the subject and every other field. Strategy,
result, recovery and root-closure packets have no permitted difference, and a new
strategy assessment still invalidates an earlier proposal packet. The permitted
differences are recorded as `context_drift: [{path, from, to}]` in the
`review_recorded` event beside the unchanged review and its digest.
`search review`, `reassess`, `accept` and `complete` build and compare the
packet at every binding, also for an output that already has a binding. The
other commands that bind a review compare the packet only for a review that no
event records yet. A retry
of the same request returns its original event, and a refused binding writes no
event. A review exported before a strategy reassessment, or before moves of its
own node, stays refused. The reassessment changes `previous_assessments`, and
moves can change evidence and plans.

Pure event replay preserves historical records without contacting a reviewer.
Missing old runtime metadata means historical independence is unknown, not that
contamination has been proved. Old proposed reviews alone cannot authorize a new
admission. Already admitted work and accepted evidence retain their history and
native validity rules. Instrumented reviews are rechecked whenever current work
relies on them; later contamination blocks their current use without rewriting
the old event. Shared reviewer state remains locked through a native commit and
through the final audit at actual process authorization.

## Derived state and stable accounts

The controller derives the objective, obligations, routes, nodes, reviews,
accounts, checkpoints, acceptances, runs, control state and totals from the
committed history. Use `search status` to inspect the revision and standings.

Collection keys are assigned in stable creation order: `proposal-000001`,
`review-000001`, `route-000001`, `node-000001`, `account-000001`, and so on.
`next_ids` also reserves counters for checkpoint, acceptance, and run IDs.
Failed transitions consume no IDs in the input state. Slugs are never identities.

An obligation has `id`, `schema_version`, `claim`, `claim_digest`, `proposal_id`
(null for the root), and `status` (initially `open`). A route has `id`,
`schema_version`, `conclusion`, `premises`, `bridge`, `proposal_id`,
`proposal_digest`, `review_ids`, `alternative_order`, and `status` (initially
`hypothesis`). All route references are normalized stable IDs.

Proposal wrappers have `id`, `schema_version`, `record`, `digest`, and `status`
(`proposed` or `admitted`). Review wrappers have `id`, `schema_version`,
`proposal_id`, `record`, and `digest`. A wrapper whose binding recorded the
permitted difference also has `context_drift`; other wrappers have no such field.

A node has `id`, `schema_version`, `attack_slug`, `obligation_id`, `claim`,
`claim_digest`, `role`, `category`, `relationship`, `logical_predecessor`,
`native_parent`, `checkpoint_id`, `proposal_id`, `account_id`, `status`, `route_id`,
`checkpoint_criteria`, `retreat_criteria`, and `admission`. Node `status` starts
`admitted`; later lifecycle transitions are `active`, `waiting`, `result_ready`,
`retreated`, and `finished`. `admission` has exactly `proposal_digest`, `review_ids`,
`contribution`, `studies`, `task`, and `limits`. Contribution remains the original
review-bound record, with proposal-local references where originally supplied;
the node, graph, and criteria contain the resolved stable references.

Account fields:

```text
id, schema_version, owner_obligation, owner_claim_digest, lineage_owner,
predecessor_account_id, max_moves, max_runs,
used_moves, used_runs, reserved_moves, reserved_runs,
historical_usage, historical_moves, historical_runs,
renewal_basis, renewal_basis_digest
```

`used_*` and `reserved_*` are nonnegative cumulative counters within that account's
allowance, with no reset on continuation. Historical totals carry earlier account
segments in the same lineage. `historical_usage` is `known` or `unknown`; unknown
`historical_moves` and `historical_runs` are null, not zero. `lineage_owner` remains
the first account ID, and renewal preserves its predecessor's counters.

`account.mode: new` has null account and checkpoint bindings. It still reuses an
account if a target, structurally equivalent claim, or declared equivalent node
already has one. This implicit discovery resolves the matching node's account
lineage to its unique current segment, even when a reviewed renewal targets a
different obligation and only the historical node matches the new proposal.
It preserves the current segment's used/reserved counters and inherited history;
it does not create another allowance. Explicit selection of that current segment
is related to historical targets in the same lineage. Explicit selection of the
historical segment itself is still rejected. `inherit` requires an account and
null checkpoint bindings.
It cannot increase that account's limits. Only the unique current segment of a
lineage can receive new admissions or resource reservations. Explicitly choosing a
superseded account fails with `account_superseded`, even if it has unused allowance.
Continuation uses the exact predecessor account, which must still be current;
it cannot switch to a different segment. Structural identity normalizes assumption
order, case-set order, and
equivalent integer endpoint representations; general semantic equivalence is a
required review finding. A copied obligation or renamed directory grants no credit.

`renew` requires an existing account, a checkpoint ID and its digest, and the
independent renewal finding. Its selected account must be the current segment, and
the method must differ from prior methods throughout that account lineage. The
attempt cannot be a continuation or declared equivalent copy, and pending
reservations anywhere in the lineage must first be reconciled. The next segment
retains the current segment's historical totals plus its cumulative usage, so no
intermediate allowance segment can disappear from the new history.
Qualifying progress is an existing
checkpoint whose `kind` is `proof`, `reduction`, or `obstruction`, joined to an
internal acceptance with matching `checkpoint_id`, matching `checkpoint_digest`,
and `status: accepted`. A `hypothesis` never qualifies. Exact external results may
use `origin.kind: external_result`, without any fabricated journal move. The
review must explain how the evidence addresses the earlier obstruction. A lineage
cannot reuse the same checkpoint to renew repeatedly, including a copy whose only
change is its controller ID. New accounts receive a
finite local allowance and retain historical usage, including unknown history.

`qualifying_progress(state, checkpoint_id, expected_digest)`,
`require_current_account(state, account_id)`, and `remaining_allowance(account)`
are pure admission helpers. `require_current_account` returns the existing current
account without modifying state, rejects a superseded segment with
`account_superseded`, and rejects an ambiguous lineage with `corrupt_state`.
`remaining_allowance` returns
`{"moves": remaining, "runs": remaining}` and raises `usage_unknown` for an
unknown account without reviewed renewal. A renewal basis must remain accepted
when it supports subsequent admission. The service must freshness-audit the
checkpoint's complete dependency closure before consumption and invalidate stale
acceptance status. A public `verified: true` flag never establishes this fact.

Before reserving a move or run, the controller checks the node's current
account under lock and then checks the remaining allowance. An earlier
admission can retain a historical
account with unused allowance after renewal. New work must not charge that account
after its usage has been inherited. This guard applies to new admissions and new
resource reservations only. Reconciliation retains its original reservation and
account IDs, charges previously reserved work consistently, and never launches
replacement work as part of reconciliation. Reading or accepting valid immutable
evidence from an older segment remains allowed and does not require a rerun.

`totals` starts with zero `used_moves`, `used_runs`, `reserved_moves`, and
`reserved_runs`, and `historical_usage: known`. Adoption must mark unknown imported
objective history `unknown`. Under an objective-wide finite cap, unknown history
blocks admission even if an account has a reviewed renewal. It cannot establish
remaining global capacity. Renewals do not reset objective totals.

`control.nonprogress_replans` starts at zero. Three rounds without qualifying
progress block further admission with `replan_limit`. Verified progress resets
the counter. Initially proof is `open`, execution is `needs_replan` and
publication status is an empty list. Admission
never changes a proof status or creates an acceptance.

## Checkpoints and accepted results

Checkpoint and acceptance events are internal reducer events. The public service
constructs them after validating their required artifacts and provenance.
It must never expose arbitrary event injection or accept a public verification
flag in place of those checks. Pure replay checks bindings and logical sufficiency;
it neither authenticates a person nor opens an evidence file.

### Analytical checkpoints and acceptance

Use a flat `checkpoint NODE` spec for a local result. The origin must match
the acknowledged journal move and exact prefix digest. Omitting `claim`
selects the admitted obligation claim. Replace the illustrative identifiers,
sizes and hashes with those from the record.

```json
{
  "kind": "obstruction",
  "obligation_id": "obligation-000001",
  "origin": {
    "kind": "journal_move",
    "node_id": "node-000001",
    "move": 24,
    "journal_prefix_digest": "243e3cbba65c30ca5edc776b19111b38ebf9037d4820867359eae855a3a705c2"
  },
  "classification": "analytical",
  "standard": "reviewed",
  "intended_outcome": "obstruction",
  "dependency_ids": [],
  "analytical_artifacts": [{
    "path": "proof/obstruction-revised.md",
    "size": 10602,
    "sha256": "458d70227d8e2e77560bb6dcac7415add8b15c64cf1bcdc9b4114b3e7a75d3aa"
  }],
  "evidence_digests": [
    "458d70227d8e2e77560bb6dcac7415add8b15c64cf1bcdc9b4114b3e7a75d3aa"
  ]
}
```

`analytical_artifacts` is a nonempty array of local analytical references
(`AnalyticalArtifactRef`). Each `{path, size, sha256}` describes a regular
file under `<attack-root>/<owning-node-slug>/`, its byte count and its raw
SHA-256. A nodeless external result needs an explicit external origin and
designated workspace evidence. Reject absolute or escaping paths, symlinks,
special files, sealed outputs and internal metadata. Cover `evidence_digests`
one-to-one with the exact hashes. A common-store `ArtifactRef` has an
additional `media_type`. A unit manifest uses `size_bytes` and has its own
aggregate digest. Neither is a local checkpoint reference.

Deterministic `evidence_artifacts` use `StepEvidencePointer` fields
`step_dir`, `result_sha256`, `log_sha256` and optional `receipt_sha256`.
Compatibility inputs allow a homogeneous array of local triples there,
`evidence_pointers` as an alias, or `evidence_digest` for one digest.
Never combine aliases, mix families, add extra keys to a triple, duplicate
entries or supply a candidate, `result_candidate` or verified receipt.
The controller binds the exact claim, origin, interpretation, dependencies
and any reduction route, ordered premises and implication before review.

Export `exactory math search review-packet CHECKPOINT --json`. The immutable
`packet`, `packet_sha256`, `checkpoint_sha256` and `subject_envelope` are
accompanied by `analytical_evidence`. Each attachment has `path`, `size`,
`sha256`, `encoding` and `data`. For `encoding: "utf8"`, `data` holds the
exact proof text. Decode losslessly and compare the bytes to the bound hashes.
Deliver those verified bytes to the blind reviewer. Exclude absolute paths,
producer context and the operator's `summary`.

After the latest unblocked, independent approval, run `search accept CHECKPOINT`
with the exact candidate fields. For this example the file contains

```json
{"classification":"analytical","outcome":"obstruction","standard":"reviewed","dependency_ids":[]}
```

The controller rechecks live bytes at checkpoint, packet export, review,
acceptance, audit, completion and delivery. Acceptance requires current
dependencies, policy, claim identity and reviewer standing. It records
`verified_analytical_evidence` with `schema_version: 1`, `checkpoint_sha256`,
`claim_identity` and `entries`, mutually exclusive with `verified_step_evidence`.
An accepted obstruction leaves the root open for other strategies. A reduction
still needs its premises. Analytical acceptance supplies no certificate, Lean
or external attestation. Isolated same-family delivery restrictions still apply.

**Legacy v2 digest-only locator.** Only for an already reviewed analytical
candidate without explicit step pointers, add `analytical_artifacts` to the
acceptance spec to locate the original bytes. Cover exactly the reviewed
digests with unchanged claim, outcome, dependencies and valid approval.
The acceptance retains the verified locator. Preserve the checkpoint,
review and packet digests. Never infer paths from prose or reclassify failed
deterministic results. A v1 record without a reviewed candidate requires
a fresh checkpoint (`legacy_checkpoint_recheckpoint_required`).

### Checkpoint input and stored review records

Pass these fields at the top level of the checkpoint spec. Include only the
optional fields that apply to the claim, evidence and proof policy.

```text
kind: "proof" | "reduction" | "obstruction" | "hypothesis"
obligation_id: ObligationID
origin: JournalOrigin | ExternalOrigin
evidence_digests: [SHA256]
claim: Claim                                    # defaults to obligation claim
analytical_artifacts: [AnalyticalArtifactRef]    # local analytical evidence
evidence_artifacts: [StepEvidencePointer]        # deterministic evidence
supersedes_checkpoint_id: CheckpointID           # explicit revision
intended_outcome: "proof" | "counterexample" | "reduction" | "obstruction"
classification: "analytical" | "computational"
standard: "reviewed" | "certificate" | "lean-kernel"
dependency_ids: [AcceptanceID]
route_id: RouteID                               # required for reduction
premise_obligation_ids: [ObligationID]           # must match the chosen route
formal_target: FormalTarget                      # required for lean-kernel
FormalTarget = {
  module: Text, declaration: Text, proposition: Text,
  claim_statement: Text, assumption_ids: [ID],
  outcome?: Text, premise_targets?: [PremiseTarget]
}
PremiseTarget = {
  obligation_id: ObligationID, claim_statement: Text,
  assumption_ids: [ID], proposition: Text
}
```

Evidence is nonempty except for hypotheses. The reducer adds its stable `id` and,
under v2 policy, binds an immutable `result_candidate` object (covering `outcome`,
`claim_identity`, `classification`, `standard`, `dependency_ids`, and for reductions
`route_id`, `premise_obligation_ids`, and `route_implication_digest`) to the stored
checkpoint before referee review. All later bindings use the canonical digest of this
complete stored record, including `id`. The pending status is immutable snapshot metadata.
Acceptance is represented separately and never edits the checkpoint.

```text
JournalOrigin = {
  kind: "journal_move", node_id: NodeID, move: Integer[1,24],
  journal_prefix_digest: SHA256
}
ExternalOrigin = {kind: "external_result", citation: Text}
               | {kind: "external_result", source_id: ID}
```

For an external result without a node, supply a nonempty `origin.citation`
or `origin.source_id`. Bind the exact source, statement, assumptions and
study bytes as evidence. Do not invent a journal move. Keep the review
separate from its subject.

When a local origin cites a milestone, use the producer's declared criterion. An
`accepted_standalone_claim` milestone permits a proof checkpoint for the exact
admitted standalone producer claim, without installing a controller obligation.
It is satisfied only by an accepted proof with `obligation_id: null` whose
dependencies and proof policy remain valid. Its acceptance cannot target a root
obligation, even if the standalone claim happens to match that obligation. It
provides no root coverage or renewal credit and leaves root closure unchanged.
Existing journal, evidence, and independent result review checks still apply.
Previously admitted milestones remain immutable; this criterion requires a
reviewed proposal and does not authorize rewriting earlier admissions.

For the other milestone kinds,
`accepted_obligation`, `accepted_case_set`, or `verified_reduction`, the checkpoint
claim must equal the named milestone obligation. For `verified_obstruction` or
`hypothesis_recorded`, it must equal the producer's admitted claim. Permitted
checkpoint kinds are respectively proof, proof, reduction, obstruction, and
hypothesis. For `verified_strategy_obstruction`, the checkpoint kind must be
obstruction and the claim must equal the producer's admitted claim, which is the
claim of the named obligation because that obligation is the producer's target.
This permits a reviewed, predeclared intermediate output but forbids
arbitrary cross-node claim capture. The service additionally checks that the
pinned journal prefix really belongs to this producer, the move was properly
reserved and journalled, and the admitted milestone corresponds to the actual
result snapshot. A matching integer move number alone is not that check.

The derived `AcceptanceInput` has these fields (recorded version 1 omits
`claims_openness`). When the review came from a reading chain, the stored record
also carries the derived `reading_turns`, described with the stored acceptance
fields below, which callers never submit:

```text
schema_version: 2
checkpoint_id: CheckpointID
checkpoint_digest: SHA256(StoredCheckpoint)
obligation_id: ObligationID | null
outcome: "proof" | "counterexample" | "reduction" | "obstruction"
classification: "analytical" | "computational"
standard: "reviewed" | "certificate" | "lean-kernel"
dependency_ids: [AcceptanceID]
route_bindings: [RouteBinding]
review: ResultReview
audit: ResultAudit
claims_openness: Boolean
```

The target claim, quantifiers, scope, proof policy, and assumption context must
match the checkpoint structurally. Implications require their own exact target
and bridge. Null target is permitted only for an admitted standalone local
producer with an exact matching claim. Hypotheses and no-hit outcomes cannot be
accepted. A proof checkpoint permits `outcome: proof` or `outcome: counterexample`; an
obstruction checkpoint permits only `outcome: obstruction`; a reduction
checkpoint permits only `outcome: reduction` bound to its declared `route_id`
(a direct proof of an obligation uses a `proof` checkpoint). Only
`outcome: proof` can supply a premise or bridge. A reduction label by itself
does not imply its conclusion.

```text
ResultReview = {
  schema_version: 2,
  subject_digest: SHA256(StoredCheckpoint), claim_digest: SHA256(Claim),
  reviewer: Provenance, decision: "approve",
  findings: {statement: Text, assumptions: Text, scope: Text,
             dependencies: Text, policy: Text,
             openness: {outcome: "supported_open"|"already_solved"|"unresolved",
                        statement_digest: SHA256(Claim), evidence: [SHA256],
                        searched_at: "YYYY-MM-DD", coverage: Text, reason: Text,
                        minimum?: OpennessMinimum}}
}
OpennessMinimum = {
  schema_version: 1, statement: Text, neighbours: [Text],
  searches: [{formulation: Text, search_digest: SHA256(LiteratureSearch)}],
  reading_digests: [SHA256(Reading)], settling_work_id: WorkID|null,
  duplicate_resolutions?: [{search_digest: SHA256(LiteratureSearch),
                            work_id: WorkID, canonical_work_id: WorkID}]
}
ResultAudit = {
  subject_digest: SHA256(StoredCheckpoint), dependency_ids: [AcceptanceID],
  evidence_digests: [SHA256], provenance: Provenance
}
RouteBinding = {
  route_id: RouteID, route_digest: SHA256(CurrentRoute),
  case_obligation_ids: [ObligationID], shared_prerequisite_ids: [ObligationID],
  discharged_assumption_ids: [ObligationID]
}
```

Review is distinct from proposal review and binds the full stored checkpoint
and exact claim. A local producer cannot supply its own result review. The audit
lists must exactly match the acceptance dependencies and checkpoint evidence.
The service supplies an audit only after checking freshness of the complete
transitive immutable dependency closure, manifest completeness, actual proof
policy checks, and the pinned review. It classifies computational claims from
their actual evidence; callers cannot relabel a computation as analytical.

All findings are nonempty. A fresh `supported_open` or `already_solved` finding,
including the final root review, requires `minimum`. Its `statement` equals the
exact claim statement; `neighbours` declares the distinct neighbouring formulations
from the novelty study. Each formulation needs at least one bound common
`literature_search` record that addresses it: its `question` is the formulation's
exact text, character for character, or that text is one of its `queries`. A new
search record can reuse the captured responses of an earlier search and carry the
new `question`, without a new capture. `review-packet` makes the declaration
checks of [Observed native review delivery](#observed-native-review-delivery) at
export, and `accept` and `complete` make them again, with the evidence checks
below. Every query needs recorded `coverage` of kind `complete`, `top_k` or
`bounded_unordered` with `inspected_count`, and the search's `captured_at` date
cannot follow `searched_at`. Integrity errors, unspecified coverage or search
`gaps` prevent a resolved finding. Bounded coverage is explicit evidence, not a
claim of exhaustive enumeration; the reviewer judges its scientific sufficiency.

Every `relevant` or `contradictory` result needs complete `fulltext` coverage using
the exact common `reading` records named in `reading_digests`. A settling source
must be one of those results; `already_solved` names it in `settling_work_id`.
`supported_open` sets that field to null. `potentially_relevant` and `unresolved`
results, unavailable required source units and active or stale deferrals remain
gaps. Every search/reading digest must occur in both `evidence` and the observed
packet. The packet includes the records' captured source bytes, even if identical
record bytes were imported as a native artifact. A proof manifest alone cannot
meet this minimum.

Fresh resolved findings must also bind any other material common search for the
same declared formulations, including later relevant or contradictory results.
An older search's unresolved or potentially relevant hit can be cleared by a
bound, no-earlier search of the same queries with an explicit `resolved` entry and
resolved disposition for that work. `out_of_scope` removes that uncertain hit's
reading obligation. `relevant` and `contradictory` require its pinned full reading.
Every `duplicate` disposition needs a `duplicate_resolutions` entry binding the
exact search and duplicate work to a distinct `canonical_work_id`; that source
must be `relevant` or `contradictory` in the same search and fully read. Missing
bindings, a nondecisive canonical source or incomplete canonical reading produce
`openness_reading_gap`. Earlier decisive judgments retain their reading
obligations. A later bound
search with complete recorded coverage of those queries can replace an earlier
coverage/integrity gap. Retain both records; a past gap does not permanently block
completed research.
Record material new settling evidence as a native checkpoint and obtain a new
observed final review. This checks the statement's evidence without requiring
unrelated common preparation. Missing requirements produce
`openness_minimum_required`, `openness_statement_mismatch`,
`openness_search_missing`, `openness_search_gap`, `openness_search_date`,
`openness_reading_gap`, `openness_evidence_mismatch`, `openness_settling_source` or
`openness_search_stale`. Independent review still judges relevance, completeness
of the declared neighbours, and the mathematical reasoning.

`search accept` derives `claims_openness` from the review finding. Only
`supported_open` sets it to true. An `unresolved` finding may support a proof
without a claim of openness. It leaves the objective's openness milestone and
root closure pending, including for requests to prove or disprove a proposition.
`already_solved` records the settling source and preserves requested formal
verification and every other deliverable. Recorded acceptances using the original
unversioned five-finding result review (version 1) replay unchanged. Other review
uses can still read that original form; proposal and recovery records are unchanged.

A reviewed analytical bridge retains analytical standing. Every computational
claim in their dependency closure must meet certificate policy. Lean-kernel
requirements apply to all contributing claims and bridges, including dependencies
whose local claim requested a weaker policy. Local stronger requirements also
remain binding when a parent requests a weaker policy. The service must check
the real checker/completeness review or requested Lean declaration, build,
inspection and permitted axioms before emitting the corresponding standard.

Dependencies must already be accepted proofs, must remain usable, and cannot
refer back to the same checkpoint or drop extra assumptions. Graph propagation
uses all premises AND an explicitly accepted bridge; alternative routes are OR.
A route binding must be supplied by the exact bridge's proof acceptance and
must pin that route. The stored acceptance adds `route_content_digests`, which
hash each bound route excluding mutable status and alternative order. Reordering
work does not change an accepted theorem.

Case and common-prerequisite lists are disjoint subsets of the route premises.
When cases are listed, together they must name every premise. Every admitted
coverage node must be explicitly listed as a case by its bridge. The service's
independent scope review must distinguish whole cases from scalar components;
the controller does not infer that distinction from prose. Each case scope must
be inside the finite parent scope. Interval unions use endpoint-aware interval
operations, not integer enumeration, and overlap is counted once. Missing cases,
an unproved common prerequisite, a dropped assumption, or an insufficient bridge
policy prevents the affected coverage. Named infinite domains have no finite
fraction and require their quantified bridge or tail obligations.

Discharged assumptions are explicit route premises with proofs under the parent
assumption context. An assumption cannot discharge itself. More complicated
conditional chains must expose the necessary intermediate obligations. A
conditional theorem proves its stated implication, not its consequent without
the hypothesis. Direct proofs of the exact root need no artificial bridge.

Stored acceptances add `id`, `status: accepted | invalidated`,
`route_content_digests: {RouteID: SHA256}`, `progress_key: SHA256`, and
`progress_eligible: Boolean`. The latter fields are derived, never caller inputs.
Progress identity normalizes the exact claim and checkpoint kind; acceptance
additionally distinguishes proof from nonclosing reduction. A previously accepted
mathematical result cannot regain progress credit by changing its checkpoint ID,
origin bookkeeping, next hypothesis, evidence bytes, or run-manifest metadata.
Historical invalidation does not grant a fresh research allowance either.
New accepted claims/reductions/obstructions can qualify. Semantic duplication
still requires the admission/result review boundary.

An acceptance whose review came from a reading chain also stores `reading_turns:
[{assignment_id, attempt_id, delivered_units: [{kind, <identity>}],
delivered_parts?: [{kind, <identity>, part, parts, start, end, characters}]}]`,
one entry per turn of the chain, the final turn included: the units whose whole
body, and the parts whose exact slice, the actual recorded request of that turn
delivered complete. `accept` derives it from the verified chain, adds it to the
stored `AcceptanceInput` and recomputes the acceptance digest. Omit
`reading_turns` from the public spec. A review of a
single turn stores no receipts. Every audit of a recorded acceptance or closure,
in `search audit`, before `accept`, `complete`
and `reassess`, and in the dependency audits, follows the chain again, verifies
every turn and requires the recorded receipts to equal the receipts verified
now. A chain that no longer verifies is `review_context_unverified`, and
`details.cause` holds the code of the chain check that failed:
`review_context_unverified` for a turn that is not ready,
`review_source_continuation_fork` for a turn with two live continuations,
`invalid_reading_response` for a turn output that fails its check, or
`openness_reading_incomplete`. A receipt that differs is
`openness_reading_incomplete` itself ("The recorded reading turns changed").
Either failure makes the acceptance fail that audit. The scientific checks of
the review, `audit_minimum` included, are unchanged.

`qualifying_progress` checks the full checkpoint digest, accepted status and
derived `progress_eligible` flag. Renewal identity
for complete checkpoints uses normalized claim plus kind, preventing copy-based
renewal even if a new acceptance is requested. Replan progress keys are consumed
at most once. Valid old proofs remain reusable even when they confer no new budget.

Pure proof functions are:

```text
acceptance_closure(state, acceptance_id, policy) -> set[AcceptanceID] | None
obligation_support(state, obligation_id, policy=None) -> set[AcceptanceID] | None
root_support(state) -> {outcome: "proof" | "counterexample", acceptance_ids: [ID]} | None
coverage(state, route_id) -> {accepted: Integer, total: Integer, remaining: List}
checkpoint_milestone(state, checkpoint_id) -> Boolean
```

Remaining integer coverage is a list of inclusive `[lower, upper]` pairs; explicit
cases use a list of remaining case IDs. This is an exact case count, not overall
proof completeness. Milestones evaluate their named typed predicate and require
matching usable acceptance, except `hypothesis_recorded`, which only records a
hypothesis and grants no proof or renewal credit. Verified reduction recognizes
both a nonclosing reduction and a proved reduction. Verified obstruction names
the producer's declared route and never disproves the objective by implication.
Verified strategy obstruction recognizes a usable `obstruction` acceptance of the
checkpoint on the named obligation. The accepted obstruction excludes the
producer's admitted strategy for its target obligation, as the admitted method,
hypothesis and success criterion state it; the controller records no direction of
its own. It neither proves nor refutes the obligation, grants no proof credit, and
changes no obligation or route status. Like any accepted obstruction, it can be
the basis of a budget renewal.

Invalidation preserves checkpoints and acceptance history, invalidates transitive
acceptance dependencies, and recomputes obligation status. If it affects the stored
final closure, proof becomes `invalidated` and execution reopens unless paused.
Changing a working copy is not an invalidation input unless that copy is itself
the referenced immutable evidence. The service must distinguish these cases.

## Final closure and local delivery

Root support only requests finalization. `objective_completed` alone changes
proof status to proved/disproved. A counterexample must target the original claim;
disproof of a premise never propagates as root disproof. A proof-only contract
with accepted root counterexample requires the host to report that conflict and
request user direction, while accurately retaining outcome `counterexample` or
proof status `disproved`.

Submit a flat `complete` spec with `deliverables` and applicable `acceptance_ids`
and `workspace`. The internal `Closure` is `{subject: ClosureSubject, review: ResultReview, audit: ClosureAudit}`,
with `reading_turns` when its review came from a reading chain: the receipts of
that chain, in the shape of the acceptance receipts.
Here ResultReview's subject digest covers `ClosureSubject`, and its claim digest
is the original claim digest. Its reviewer is independent of every local producer.

```text
ClosureSubject = {
  schema_version: 2, objective_id: ID, contract_digest: SHA256,
  outcome: "proof" | "counterexample", acceptance_ids: [AcceptanceID],
  evidence_digests: [SHA256], local_deliveries: [LocalDelivery],
  deliverables: [{requirement: Text, digest: SHA256}]
}
ClosureAudit = {
  subject_digest: SHA256(ClosureSubject), acceptance_ids: [AcceptanceID],
  evidence_digests: [SHA256], provenance: Provenance
}
LocalDelivery = {
  node_id: NodeID, inventory_digest: SHA256, checked_unit_digests: [SHA256],
  consolidation_digest: SHA256, draft_digests: [SHA256],
  evaluation_digests: [SHA256], handoff_digest: SHA256,
  finish: {kind: "finished" | "local_finish_pending_unused_children",
           unused_child_ids: [NodeID]}
}
```

Closure binds the deterministic complete root-support set and the exact union
of its evidence digests. Every local producer in that transitive support needs
one delivery; unrelated nodes cannot be included. Required deliverables match
the frozen contract exactly. Pending moves/runs, pause, unresolved state errors,
and ambiguous focus prevent completion.

Fresh `search complete` requires subject version 2 and a version 2 result review
whose openness finding for the original claim is `supported_open` or
`already_solved`. An accepted proof with `unresolved` openness can await this final
review, but cannot close any math-solver objective, including a prove or disprove
request. Already solved leaves the requested proof policy, formal verification and
all deliverables required. The final review packet includes the objective's
recorded scientific evidence; a previously observed review that omits a newly
recorded material source cannot authorize closure. Record that evidence as a
checkpoint and obtain a fresh observed review; earlier proof acceptance remains a
separate validity finding. A new native checkpoint after version 2 closure reopens
the final openness milestone and root closure, retaining accepted proofs and the
previous closure bytes. This conservatively requires reassessment for new native
scientific evidence without making current common preparation a currency gate.
Recorded version 1 closures replay unchanged.

Obtain a separate closure review. Export `exactory math search review-packet --json`
without a target or spec and verify that `target_id` and the envelope name
the current objective. Check the complete current `OpennessMinimum` and the
exact closure subject digest. Record the bound decision with `search review`.
After approval, submit `search complete` with `deliverables` matching the
exact set in `contract.required_deliverables`, plus applicable `acceptance_ids`
and `workspace`. For a reading chain the controller derives `reading_turns`
from verified assignments and audits them as for an acceptance. A checkpoint
approval cannot close the objective.

`search status` derives `openness` without appending an event: `status` is `pending`
until the final review and closure, `accepted` after version 2 closure, or
`historical` for a replayed version 1 closure. Its `outcome`, `statement_digest` and
`review_digest` identify the final finding without manufacturing historical credit.

The service validates the actual stage 7/8 triggers, inventory, applicable checked
units, consolidation, drafts, evaluations and handoff, including applicability of
empty artifact lists. It checks every referenced immutable artifact in the subject
and its compatibility with the accepted versions before creating ClosureAudit.
These records are service facts, not caller-supplied declarations that checks passed.
For `finished`, the service verifies the real finish result. For the pending finish
exception, it verifies that all contributing artifacts are checked and unused
native children are the sole remaining local finish refusal. The reducer requires
exactly the actual unfinished native child IDs and excludes contributing children.
It does not mark any child or parent finished. Other local gate failures cannot use
this exception. Root completion does not require unused alternative research to be
delivered. New `search complete` calls require all admitted standalone nodes
to be `finished` or `retreated`. Otherwise completion stops with
`standalone_closure_pending`, even if a node is suspended, exhausted or
deferred or a side interval is active.
The refusal comes before the closure inputs are imported and before any event is
built. Retreat is
sufficient even when the node still has local cash-out work. Recorded
`objective_completed` events replay unchanged, and a resolved objective reports no
blocker.

## Node facts, retreat and replanning

`NodeFacts` are internal observations from journal/stage reconciliation; the
commands that record them, each for the nodes it observes, are listed under
[Metered execution and native integration](#metered-execution-and-native-integration):

```text
node_id: NodeID
status: "admitted" | "active" | "waiting" | "result_ready" | "retreated" | "finished"
result_action: "verification" | "snapshot" | "acceptance" | null
cashout_action: "inventory" | "unit_checks" | "consolidation" | "draft" |
                "evaluation" | "finish" | "handoff" | null
waiting_on: [ObligationID]
failed_strategies: [StudiedMethod]
stagnation_moves: NonnegativeInteger
external_block: Text | null
dependency_route_ids: [RouteID]
dependency_assumption_ids: [ID]
```

Recording facts updates local lifecycle only, never theorem truth or the execution
status of an objective that is already resolved or ended. A retreated node can retain `retreated`
while reporting cash-out progress and then become `finished`; it cannot return to
research states. A finished node remains finished. NodeFacts cannot initiate
retreat: that requires `node_retreated` and its declared predicate. Ordinary active
observations from unused investigations preserve completed root delivery. The
service determines truthful stage
and result actions from the native records, and counts stagnation from the declared
test, not arbitrary model assertions. It retains recorded dependency routes and
assumptions so retreat can suspend dependent descendants. The scheduler also
requires the premises and bridge of a consumer's explicitly selected route;
unproved execution prerequisites are allowed only when stated in its conditional
claim's assumption context.

```text
Retreat = {
  node_id: NodeID, criterion: RetreatCriterion, failed_hypothesis: Text,
  observation: Text, last_checkpoint_id: CheckpointID | null,
  remaining_assumption_ids: [ID], reconsideration: Text,
  abandoned_route_ids: [RouteID], abandoned_assumption_ids: [ID]
}
RouteOrder = {route_id: RouteID, alternative_order: [NodeID], selected: Boolean}
ObligationOrder = {obligation_id: ObligationID, alternative_order: [NodeID]}
```

Retreat requires a declared predicate that has fired: account move/run limits,
observed studied-strategy failure, declared stagnation, or a usable counterexample
to a method prerequisite. It records the reason and saved checkpoint, marks the
node retreated, suspends logically descending investigations that depend on the
abandoned routes/assumptions, and preserves independent accepted facts. It retains
all accounts and historical records. Selection then tries admitted alternatives
at the nearest ancestor before returning to root traversal.

Replan preserves accounts and changes only committed alternative/selected-route
order, explicit research deferrals and round accounting. Its optional `obligation_orders` list orders direct
alternatives even when no route has their obligation as its conclusion. Each
entry names an existing obligation and distinct already-admitted, non-standalone
nodes targeting that exact obligation. Unknown references, duplicate obligation
entries and extra fields are rejected. An empty `alternative_order` clears that
obligation's explicit preference; an omitted `obligation_orders` field preserves
existing preferences. These preferences precede per-route alternative order and
stable creation order during traversal. They never bypass readiness, active-work
priority, pending execution, review/closure priority, pause, budget, studied-method
admission or native entry validation. No failure, retreat, route or proof fact is
created. The existing event log derives the preference; no stored history is
rewritten. Older records replay with no direct preference. Readers lacking this
extension reject new records containing the field rather than silently selecting
a different frontier, so retain a compatible installed reader once it is used.

`search replan` and native `journal add` also accept an optional compact
`literature_pivot_check` object recording a criticality-filtered phase-pivot
literature check (`STUDY.md#phase-pivot-literature-checks`):

```text
LiteraturePivotCheck =
  {status: "skipped", reason: Text (<= 240 bytes)}
| {status: "executed",
   trigger: "new_subfield" | "new_obstruction" | "post_stall_replan",
   external_queries: [Text (<= 256 bytes)] (<= 4 items),
   local_extracts: [Text (<= 256 bytes)] (<= 2 items),
   citations: [Text (<= 256 bytes)] (<= 16 items),
   summary: Text (<= 400 words and <= 2400 bytes),
   note_path?: RelativeWorkspacePath (outside .exactory/ and .search/)}
```

An executed entry must include at least one external query or local extract and
stay within 4,096 canonical bytes; a skipped entry permits only `status` and
`reason`. Omitting `literature_pivot_check` preserves exact historical `replan`
and 14-key `journal.jsonl` outputs. When recorded on `search replan`,
`search strategy-context` projects `pivot_literature_checks_total` plus at most
the latest 5 entries, and `SEARCH_TREE.md` / `final/math/SUMMARY.md` render
`## Pivot Literature Checks`.

The optional `deferred_node_ids: [NodeID]` field supplies the complete desired
set excluded from new research selection. Omission retains the previous set;
`[]` clears it and restores ordinary frontier selection. IDs must be distinct,
known, reviewed main or coverage investigations with status exactly `admitted`.
An active node, a node with any historical move or run, or a node with observed
result or cash-out work cannot be deferred. Any pending move or reserved,
launched or indeterminate run prevents setting or clearing this field.

The filesystem service holds the existing transaction and per-node journal
ownership through validation and commit. It checks every requested node's native
journal is present and empty, no native finish exists, and current `observe_node`
facts contain no result or cash-out action. Nonempty or inconsistent records are
refused without rewriting them. Existing native-intent and filesystem-effect
recovery guards still apply. Caller-supplied NodeFacts cannot authorize deferral;
the reducer independently revalidates state-level eligibility on replay.

Deferral is not a lifecycle transition, failure, retreat, proof acceptance or
route abandonment. It preserves claims, residual obligations, evidence, retreat
history, accounts, usage and resource limits. It neither suspends descendants nor
adds execution authority. Pause, focus, prerequisite, budget, result and root
closure priorities remain in force; normal frontier, studied-method and native
entry checks still govern `begin`. It earns no progress credit or refund.
Invalid or stale requests and conflicting request IDs commit no event prefix;
replaying the same request consumes one event and one round in total.

Generated SEARCH_TREE.md and per-node LINEAGE.md display deferral alongside the
unchanged lifecycle, claim and residual information. Old events replay with an
empty deferral set. Readers without this extension reject new events containing
the field, so retain a compatible patched reader across plugin upgrades once
deferral has been used.

No usable new progress increments the objective round
count; three such rounds durably pause. New usable accepted progress resets the
round counter only once per mathematical progress identity. New checkpoint IDs,
review prose, hypothesis records, and rerun bytes do not reset it. Only an
explicit `search resume` on the user's instruction clears an existing pause.

## Control and closed scheduler actions

Use the following closed control specs. Put the target on the command
line and omit `action` from the file. The message must explicitly authorize
the requested action.

| Command | Exact spec fields |
|---|---|
| `set-aside CHECKPOINT` | `objective_id`, `message_id`, `session_id`, `instruction`, `provenance` |
| `end-objective` | `objective_id`, `message_id`, `session_id`, `instruction`, `provenance` |
| `resume` | `objective_id`, `message_id`, `session_id`, `instruction`, `provenance` |
| `side-interval NODE` | `max_moves`, `message_id`, `instruction`, `provenance` |

Preserve the exact `instruction` including whitespace, up to 64 KiB of UTF-8.
Use `{"source":"reported_by_agent"}` for an agent report. Only an authenticating
host or operator may use `{"source":"host","actor_id":"…","attestation_id":"…"}`
or the same fields with `source: "operator"`. A label alone proves no identity.
The `provenance` exception applies only to these four controls. Never submit
derived scientific provenance, attestations or verification receipts.
Use a fresh action label for each separately authorized instruction.
Reusing a consumed identity across these controls fails.

`resume` clears an authorized pause and rearms continuation and replanning
without resetting accounts. `side-interval` binds a standalone node's current
account to the cumulative starting usage and an exclusive end at start plus
`max_moves` (1 to 24, within remaining capacity). A four-move interval expires
after its fourth charged move. Allocation itself spends nothing, releases no
active node and creates no account. It requires current reassessment before
research. Never reactivate a retreated or exhausted node.

Use `focus` with `session_id` and `focus_request_id`. The host supplies
`hook-stop` metadata such as `delivery_id`, `session_id`, `turn_id` and
`stop_hook_active`. Neither focus nor Stop grants a new instruction.

Stop accounting is objective-wide, capped at 40 continuations. Repeated delivery
IDs do not consume another count. For a previously continuing delivery, the returned
action is derived from the current frontier, including newly accepted root evidence,
pending reconciliation, or changed prerequisites; the historical action is never
reissued as authorization. A previously stopping delivery grants no free continuation.
Missing IDs conservatively count each invocation.
The 40th request durably pauses and issues one `summary_then_stop`. Later calls,
including replay of a formerly continuing delivery after pause, permit stopping.
Neither missing metadata nor `stop_hook_active: false` creates new authorization.
Pause, an ended objective, unrelated/ambiguous focus, resolution and genuine blockers permit handoff.
Waiting on a live or unresolved owned workload (`execution_pending`) also permits
stopping. It does not request another research move, spend a Stop count, or rearm
the allowance. Pending native effects require reconciliation before local files
can count as successful observations.
Delivery replay is objective-local; the host must normalize delivery identity
without reusing one identifier for distinct observed deliveries.

Use the top-level `action` in `exactory math search next --json`.
`status` exposes pending checkpoint IDs. `guard-status` is a minimal identity
check. SessionStart and Stop follow the same priority as `next`.

1. Honor `ended`, `paused`, `blocked`, `handoff` or `resolved`. Wait for an
   owned workload at `execution_pending`.
2. Resolve pending native effects, `reconcile_move` or `reconcile_run` against
   original receipts. Handle `interpret_run` for the identified run and node.
3. For `prepare_result`, follow the named checkpoint and node through
   `verification`, `snapshot` or `acceptance`. Match the producer, reservation,
   journal prefix, run and input snapshot. A typical response includes
   `{"action":"prepare_result","checkpoint_id":"checkpoint-000002","node_id":"node-000001","step":"acceptance"}`.
4. Handle `finalize_root` and eligible allocated standalone work. Outstanding
   standalone nodes must finish or retreat before completion.
5. At `local_cashout`, read `node_id`, `slug`, `step` and `local` (stage,
   budget, walk, moves, failed and closing moves, costs and counts). Complete
   `consolidation` for a closing move, then `inventory`. After inventory, handle
   `unit_checks`, `draft`, `evaluation`, `finish` or `handoff`. Reconcile a
   valid local finish awaiting acknowledgment. See [Stage 7](SKILL.md#stage-7-cash-out).
6. At `reassess_strategies` bind the current context digest and previous
   assessment. At `execute_node` use the eligible node and reviewed strategy
   within its local and managed budgets. Follow prerequisites, alternatives,
   `retreat` or `replan` when needed.

For mandatory acceptance consider eligible non-hypothesis checkpoints,
excluding active acceptances and active set-asides by **exact checkpoint ID**
within this objective. A set-aside leaves verification, snapshot, journal
and interpretation duties intact. Use the latest review decision per
checkpoint. A revision can name `supersedes_checkpoint_id` for the same
owner, origin, claim, obligation and outcome. Prefer an actionable revised
result over its predecessor awaiting revision. Equal move numbers or hashes
never merge records. Stable IDs break remaining ties.

Compatibility with v1/v2 preserves original events and Stop decisions on
replay. Project only unambiguous historical targeted dispositions into current
scheduling, even if old records lack provenance. Report ambiguous targets and
never infer wider scope or authentication.

`control.stop_decision` is one of:

```text
{kind: "allow_stop"}
{kind: "summary_then_stop", reason: Text}
{kind: "continue", action: NextAction}
```

Derived control fields are `nonprogress_replans`, `progress_fingerprints`,
`stop_count`, `stop_deliveries` (delivery ID to original accounting decision), `summary_issued`,
`stop_decision`, `pause_reason`, `focus`, `focus_record`, `state_error`, `active_node_id`,
`retreat_node_id`, `pending_moves`, `node_facts`, `selected_routes`, `obligation_orders`, `deferred_node_ids`, `closure`,
`main_external_block`, `side_interval`, `resume_record`, `resume_ids`,
`side_instruction_ids`, `retreats`, and `strategy_refresh`, and `dispositions` once a
disposition exists ([Dispositions on the user's instruction](#dispositions-on-the-users-instruction)).
All live in the single replayed state.
`strategy_refresh` contains policy activation, immutable assessment history,
retained failures and event ordinals for planning evidence.
`obligation_orders` maps obligation IDs to their committed node-order lists and
starts empty. `deferred_node_ids` is an initially empty list of investigations
excluded by the ready predicate; only an explicit replan field replaces it.
Node-fact entries add derived `suspended: Boolean`; retreat may create an entry
containing only that suspension field before service facts arrive. Initial nullable
references are null, collections empty, focus focused, counters zero, and initial
Stop decision allow_stop. Side intervals store `node_id`, `account_id`,
`start_used_moves` and `max_moves`. Outstanding moves and execution errors
are derived from the records.

### Dispositions on the user's instruction

A disposition is a control record that changes what the scheduler returns next
and leaves every mathematical record as it is. There are two, and only the
user's instruction creates one. `search set-aside CHECKPOINT --spec FILE`
takes one unaccepted result out of the mandatory acceptance step.
`search end-objective --spec FILE` ends the objective without a closure. Both
take `--expected-revision N --request-id ID`, and both accept `--check`.
Neither creates a review, an acceptance, a closure or proof credit, neither
changes an obligation, and no disposition satisfies a proof, review,
acceptance or closure requirement. For instruction scope and stop reporting,
see [Stops and overrides](../../docs/research-workflow.md#stops-and-overrides).

Record a disposition only after the user has given the instruction. Record
`set-aside` when the user's words cover that unaccepted result. A stopped
result review is one occasion for it, not a prerequisite: `search next`
returns `prepare_result` with step `acceptance` for a checkpoint whose review
cannot finish, for example after a `stop` of `exactory review series`.
Acceptance stays due until the exact checkpoint is accepted or set aside,
or an authorized end stops the objective. Record `end-objective` when
the user's words end the objective short of closure. Without the user's words,
report the stop and leave the controller as it is. A refusal that names one of
these commands is not an instruction.

The spec file holds exactly these five fields:

- `objective_id`: the `objective_id` of `search status --json`.
- `instruction`: the user's own words, verbatim, in the language the user wrote
  them, not translated and not summarized, from a message of the user in this
  session. At most 64 KiB of UTF-8 bytes.
- `message_id`: a label for that user message that no earlier action used, for
  example the time it arrived. Keep one base label per message. When the
  message explicitly covers several actions, derive one label per action from
  it, such as `<label>:resume` and `<label>:set-aside:<checkpoint id>`, and
  keep the same verbatim words in each spec. A derived label is not a new
  message and does not widen what the words cover. Never relabel a consumed
  action to pass another stop or to set aside another result.
- `session_id`: the session's identifier when you know it, otherwise the word
  `unknown`.
- `provenance`: exactly `{"source": "reported_by_agent"}` when you report the
  user's words yourself. The form `{"source": "host" | "operator", "actor_id":
  Text, "attestation_id": Text}` belongs to a host or operator that
  authenticated the instruction. No hook on either host does that, so an agent
  does not write it. `search resume` and `search side-interval` take the same
  two forms.

Write the spec file outside `attack/<slug>/`, for example under `work/`. The
activity hook attributes a command to a node when its spec path lies inside that
node, the entry changes the node's `activity.jsonl`, and `search reconcile` then
refuses a pending native intent with `recovery_conflict`.

A paused objective is not a disposition. Whether the harness paused it after
three rounds without progress or at the 40th continuation, or `search pause`
did, it comes back through `search resume` with the same five fields and the
same provenance forms. The resume clears the pause, rearms continuation and
replanning, and changes no mathematical record, so a pending result makes the
acceptance step the next action again until a result is accepted or set aside.

The controller checks the form of these fields and nothing about their
authorship. It cannot tell the user's sentence from one you wrote, and it cannot
tell a new label on an old message from a new message. The rule rests on your
honesty, and the record shows the fact to whoever reads it: `search status
--json` and `final/math/attack/objective.json` list each disposition with the
user's words and its provenance, the attempt summary of `search deliver-attempt`
carries them under `dispositions`, and the problem review of a math-conjecturer
record receives them in its attempt evidence. A stop outside what the words
name needs another instruction from the user. A standing instruction covers
what it names, as [Stops and overrides](../../docs/research-workflow.md#stops-and-overrides)
states, and nothing more: an instruction that answered one refusal does not
cover the next stop unless its words name it.

After a set-aside, the checkpoint stays unaccepted with its verification status
unchanged, its obligation status does not change, and nothing gains proof
credit. The scheduler stops returning `prepare_result` with step `acceptance`
for that checkpoint. A set-aside does not clear a pause: when the user's words
also cover going on, a separate `search resume` with its own derived label
follows. Then follow `search next`: other pending work can take priority, and
the required reassessment can select execution or replanning. A second
unaccepted checkpoint of the same move stays mandatory, and setting it aside
takes its own label. A later normal `search accept` of the set-aside
checkpoint works as before and ends the disposition's effect; the record keeps
the disposition with `ended_by_acceptance_id`. After an invalidation of that
acceptance the result is mandatory again, and setting it aside again needs a
fresh instruction with a new label. A set-aside observes the node, so it is
refused with `recovery_required` while a native intent is pending; run
`search reconcile` first.

After an end, `execution_status` is `ended` and `search next` returns
`{action: "ended", instruction: <the user's words>}`. Preserve proof status,
obligations and closure state. Do not initiate any further mathematical work.
Identical retries of committed requests return their receipts. Read-only
inspection, necessary recovery and attempt delivery remain available.
`deliver-closure` refuses with
`native_completion_required`. An end preserves a pending native intent and a
reserved move. A pending move alone does not prevent attempt delivery. A
pending native intent leaves `native_state_pending` on `deliver-attempt` until
a successful `search reconcile` clears it. `search next` returns `ended` for
any session, focused or not: an ended objective needs no focus. The Stop hook
permits the stop without spending a continuation, and the SessionStart hook
adds no context, in any session. An ended objective is terminal: `resume`
refuses, and a fresh `end-objective` refuses too. Deliver any due attempt,
report what stands and what stays open, and stop. Start another objective for
the same statement only when the user's instruction authorizes that further
work.

The controller checks instruction identity across dispositions, resume and
side allocation. An already consumed action fails with
`control_instruction_consumed`. The other refusals are `control_invalid` (a
missing or extra field, or an instruction over 64 KiB),
`control_provenance_required`, `control_objective_mismatch`,
`control_checkpoint_unavailable` (no such checkpoint, a hypothesis, or a
checkpoint that is already set aside), `control_result_accepted`,
`control_objective_ended` (the objective has already ended) and
`control_objective_resolved` (a closure exists). A refused command commits
nothing, and a request repeated with the same inputs returns its receipt.

## Filesystem service and CLI

### Public search commands in v0.95.3

```text
exactory math [--workspace-root DIR] [--attack-root DIR] search COMMAND [TARGET]
    [--spec FILE | --file FILE] [--expected-revision N] [--request-id ID]
    [--json] [--check]
```

Run `exactory math search help` or `exactory math search help COMMAND` to
check the installed version. The 36 operations below exclude help. Supply
a JSON file path to `--spec` (alias `--file`). Use the flat public fields,
without wrapping a contract, proposal, review or checkpoint in an event.
Brackets mark optional positional targets. A read requires no request ID,
revision or `--check`. `--json` gives compact output.

For writes supply a unique nonempty `--request-id ID` and the current
`--expected-revision N`. Fresh scientific mutations require both. Older
operations may accept an omitted revision. Reuse the original request ID
only for the identical request. Changed input conflicts. An identical retry
returns the committed receipt before checking for a consumed instruction.

| Command and target | Spec or purpose | Mode | `--check` |
|---|---|---|---|
| `init` | Flat schema-1 Contract with original claim, root, policy, limits and deliverables | Write | No |
| `status` | Objective, revision, accounts, node budgets, pending checkpoint IDs and review standings | Read | No |
| `guard-status` | Minimal controller identity and revision for hooks | Read | No |
| `next` | Current `action` and applicable targets | Read | No |
| `strategy-context` | Evidence, plans, eligibility, priorities and assessment freshness | Read | No |
| `review-packet [TARGET]` | Stored proposal or checkpoint by ID, closure without ID, or prospective subject via `--spec FILE` alone | Read | No |
| `propose` | Flat schema-3 Proposal with `slug`, `logical_parent`, task, studies, limits, account, computation, foundation and applicable inputs | Write | No |
| `review` | Flat `target_id`, `kind`, `decision`, `reviewer` and applicable findings, objections and workspace | Write | No |
| `admit PROPOSAL` | No spec needed. Recheck approvals, studies and account | Write | No |
| `begin NODE` | `{strategy, entry, pass, trigger_features, step_cites}` | Write | No |
| `run NODE` | Metered `command`, `certificate` or `lean` run spec | Write | No |
| `reconcile` | No spec needed. Recover original effects and validate finish receipts | Write | Yes |
| `interpret RUN` | Terminal result and computation digests, outcome or reason, classification, root decision, remaining obligations and next action | Write | Yes |
| `checkpoint [NODE]` | Flat checkpoint. Supply NODE for journal origins only | Write | No |
| `accept CHECKPOINT` | `{classification, outcome, standard, dependency_ids}` with applicable workspace or legacy locator | Write | No |
| `invalidate [ACCEPTANCE]` | Invalidate transitive support by ID or `acceptance_id`. Without an ID recompute proof status | Write | No |
| `refresh` | `{node_ids}` with 1 to 256 distinct admitted node IDs | Write | No |
| `retreat NODE` | Fired retreat criterion and supporting Retreat fields, excluding node ID | Write | Yes |
| `replan` | Route orders, accepted progress IDs, reason, optional obligation orders, deferrals and `literature_pivot_check` | Write | No |
| `reassess` | `{assessment, review}` for the current strategy context | Write | No |
| `amend-computation NODE` | `{proposal_digest, computation, review, inputs}` for an admitted schema-1 finite proposal | Write | No |
| `amend-foundation NODE` | `{subject, review, inputs}` selecting a new pinned foundation | Write | No |
| `adopt` | `{mappings, inputs}` for 1 to 64 reviewed historical imports | Write | No |
| `focus` | `{session_id, focus_request_id}` with host-qualified session | Write | No |
| `pause` | Optional `reason`. Preserve outstanding work | Write | Yes |
| `resume` | `{objective_id, message_id, session_id, instruction, provenance}` | Write | No |
| `side-interval NODE` | `{max_moves, message_id, instruction, provenance}` for an admitted standalone node | Write | Yes |
| `set-aside CHECKPOINT` | `{objective_id, message_id, session_id, instruction, provenance}` | Write | Yes |
| `end-objective` | `{objective_id, message_id, session_id, instruction, provenance}` | Write | Yes |
| `hook-stop` | Host Stop accounting with delivery, session, turn and `stop_hook_active` metadata | Write | No |
| `handoff` | `{title, claim, proof_status, handoff_path, scope, caveats}` and applicable parent, checkpoint, verification, review or deposit details | Write | Yes |
| `audit` | Inspect controller and evidence. Check `ok` and `findings` | Read | No |
| `render` | No spec. Publish generated views | Write | Yes |
| `complete` | `deliverables`, applicable `acceptance_ids` and workspace after closure review | Write | No |
| `deliver-attempt` | Destination `workspace` or global `--workspace-root`, optional `authoring_provenance` | Write | No |
| `deliver-closure` | Destination `workspace` or global `--workspace-root` for a completed objective | Write | No |

Only `pause`, `side-interval`, `retreat`, `interpret`, `render`, `reconcile`,
`set-aside`, `end-objective` and `handoff` support `--check`. Use the same
target, spec and request flags as for a write. Validation creates no lock
file, event, content, view, reservation or process. A later write validates
again. Other commands reject the flag before opening the controller or loading
evidence. For `status`, `guard-status`, `next` and `strategy-context` the flag
is invalid. A refused check gives no information about the payload.

```sh
exactory math --attack-root attack search status --json
exactory math --attack-root attack search next --json
exactory math search review-packet proposal-000001 --json
exactory math search review-packet --json
exactory math search review-packet --spec prospective.json --json
exactory math search reconcile --check --expected-revision "$REV" --request-id reconcile-1 --json
```

The three packet examples export a stored proposal, objective closure and
prospective subject respectively. Export alone grants no approval. For a
stored target, submit the bound decision with `search review`. For a
prospective assessment or amendment, include its verified review in that
operation's spec.
For local move limits use `exactory math budget SLUG`. Inspect managed accounts
with `search status`.

`search refresh --spec FILE --expected-revision N --request-id ID` records the
current facts of the named nodes. The spec is exactly `{"node_ids": [...]}`
with 1 to 256 distinct IDs of nodes admitted through a proposal; a node of
imported history is refused with `admission_required`, an unknown ID with
`dangling_reference`, and an empty, duplicated or larger batch or another
field with `invalid_record`, each before any node is observed. It is refused
with `recovery_required` while a native intent, a legacy intent, a reserved
move or a workload is pending; reconcile them first. It observes the named
nodes in node-ID order and commits one event whose operations are the
`node_facts_recorded` facts that changed, in that order, and nothing else;
when no fact changed, the event carries no operation. A failed observation
commits nothing. Its receipt is the ordinary mutation receipt. A replay with
the same request ID returns the original response without observing again, a
changed spec under the same request ID fails with `request_id_conflict`, and a
stale revision with `revision_conflict`. `--check` is refused with
`check_unsupported`. Use the command with
the `node_ids` of a `recovery_required` error: after a failed producer
observation, and after a Stop that found more than 255 changed nodes.

The proposal's normal limits are explicit values, not omitted defaults:
`{"max_moves":24,"max_runs":24,"timeout_seconds":300,"workers":1}`.
The service sets `verification_status` to `pending`. Local checkpoints require
a positional node ID and an acknowledged journal receipt. External checkpoints
can omit the node and consume no journal move. Neither kind accepts evidence
automatically.

`Input = {path: RelativePath, digest: SHA256, kind: "artifact"|"blob"}`.
Paths resolve within the attack root and cannot traverse or escape through
symlinks. Artifact digests hash raw bytes. Blob digests hash strict canonical JSON.
Duplicate JSON keys and non-finite JSON are rejected. Inputs are copied into
immutable stores before the event document commits. Study/source digests in
proposals identify nonempty raw artifacts; inherited evidence identifies manifest
blobs. Reviews are separately stored blobs and never occur inside the subject
whose digest they review. New independent review fields must match an observed
shared native assignment; declared host/operator labels alone are insufficient.

Native event mutation receipts contain `objective_id`, `revision`, `proof_status`, and `command`.
They describe the original committed mutation on identical request replay.
`hook-stop` additionally returns `decision` and `current_revision`: accounting is
deduplicated but a former continuation is evaluated against current control. An
old execution decision cannot override a later pause or root-ready frontier. The
continuation-limit summary is issued once; replay permits stopping.

### Read-only inspection and native units

`status`, `next` and `guard-status` are lightweight projections. Use
`exactory math search audit --json` to inspect managed history, reviews,
acceptances, dependencies and recorded finish receipts. Check `ok` and
`findings`. Audit commits no invalidation and runs no verifier. A deliberate
`invalidate` is a separate mutation. `refresh` observes named nodes.

`exactory math audit --slug root --markdown attack/SEARCH_TREE.md --json`
checks native subtrees, journals, units, evidence and local links. It needs
no controller. Use [native audit options](CASHOUT.md#inspect-evidence-without-changing-it)
for `--index`, `--source`, `--expect` and `--human`. It makes zero writes,
including activity or update state, and leaves the interpreter guard unchanged.

A unit's `evidence` array resolves under `<attack-root>/<slug>/`. `unit_sha256`
binds raw `unit.json`. `evidence_sha256` hashes the sorted, deduplicated
`evidence_manifest` with `{path,sha256,size_bytes}` per file. A legacy
metadata-only stamp leaves historical evidence freshness unrecorded.
Re-run `exactory math check-unit SLUG N` after editing metadata or evidence.
Only an explicit successful check upgrades the stamp. `finish`, reconciliation
and delivery check contributing receipts against the live files.

### Workspace discovery and session ownership

`exactory math` resolves `--attack-root` relative to `--workspace-root`
(alias `--workspace`, default current directory). The default attack root
is `attack`. A registration is a discovery hint. Check the physical tree,
objective and membership first. Reject symlinked registration paths. The
pointer file is `<workspace>/.exactory/math-search.json`.

```text
{schema_version: 1,
 roots: [{path: AbsolutePath, objective_id: ID, contract_digest: SHA256}],
 sessions: {HostSession: {generation: SHA256,
   target: {root: RootIdentity, focus_request_id: Text} | null}}}
```

Host sessions use `codex:<id>`, `claude:<id>` or `antigravity:<id>`. Cleared targets
retain a generation tombstone. The registry contains no claims, nodes, budgets,
pause flags, or scheduling decisions. Initialization registers identity but no
session. Authoritative ownership lives in `control.focus_record`, initially null,
then `{session_id, request_id}`. Only that session with a matching published pointer
may request automatic continuation, including public `hook-stop` calls. Other
sessions can inspect the objective and perform ordinary validated collaborative
CLI work. Focus does not select a mathematical branch or renew any allowance.
Explicit authorized resume updates the owner using the existing resume checks.

Each registration command commits a closed typed `discovery_recorded` operation
alongside its authoritative change. `service.discovery_intents` retains canonical
routing inputs, root identity, command digest, request/session identities, exact
expected prior session entry (including absence or tombstone), and desired entry.
Changing `--workspace-root` under the same request ID is `request_id_conflict`.
Replays reuse the immutable original intent, not a new reading of the pointer.
New requests briefly read the expected pointer under the registry lock and release
it before taking the controller lock. Publication holds the controller lock, then
the single registry lock, validates the current owner, and compare-and-sets the
expected entry or accepts the already-equal desired entry. It never takes two
controller locks together and preserves unrelated registrations. Atomic publication
uses file and directory fsync. These intents are separate from pending native
initialization effects, so a failed publication does not prevent fresh focus.

A committed transaction whose pointer could not publish returns
`discovery_unpublished` with its committed revision and request ID. If a later
focus supersedes it, replay cannot replace the later pointer, even across
objectives. Recover stale publication with a fresh explicit focus command; an old
replay is not guaranteed to repair every registration failure.

### Hook lifecycle and supported host boundary

The shared math hook adapter discovers exact registered roots and `.search/tree.json`
markers through ancestors of event cwd, effective shell workdir, and explicit
targets. It does not recursively scan or choose an alphabetically first root.
Unrelated ancestor registrations do not make unrelated paths managed. A root
outside its registration workspace can be found from its own node cwd; the
controller still verifies its owner against the original workspace pointer.
Missing, cleared, or conflicting bindings request explicit handoff.

SessionStart checks the registered identity and session binding, then reads
`search next --json`. Session start does not
refresh facts, repair pointers, or resume execution. Pause therefore survives
status-only questions, retrospective requests, compaction, and session resume
without transcript interpretation. Hooks never infer user authorization. When
`next` returns `ended`, which it does for any session because an ended
objective needs no focus, SessionStart adds no context and Stop permits the
stop without spending a continuation: the objective ended on the user's
instruction, and no request for work is issued.

Stop uses `search hook-stop` for bounded continuation accounting. Keep
the transaction request ID distinct from the host delivery ID. It checks
ownership, recovery and the current local observations before scheduling.
If a producer reports `recovery_required` with `node_ids`, reconcile pending
work first and refresh the named nodes. Never repeat an acknowledged append.
Advisory activity
logs cannot grant proof credit. Newly managed-node shell activity records only a
relative target or native command name and slug, not raw shell arguments; existing
unmanaged advisory formatting and authoritative controlled-run argv are unchanged.
Each new activity entry carries `session_id`, the host-qualified session
(`claude:<id>` or `codex:<id>`, or null without a host identity), and
`harness_command`. A successful Write or Edit under a workspace is always recorded.
A native `exactory math` command can name the attack by slug or by a path.
Standalone `exactory math audit` is exempt from activity logging, including
ordinary shell attribution. The exemption does not authorize any other
segment or change PreToolUse. A dry run leaves no activity entry. An ordinary
shell command that names a path under the workspace is recorded only after a
harness-command entry of the same session. A null identity never admits one, and a
harness command on another attack does not admit inspection of this one. The log
keeps the last 200 entries of all sessions and, for each identified session that
has an entry among those 200, its most recent harness-command entry in its
original position, so a session that keeps working in the attack keeps its
ordinary shell activity recorded. A session with no entry among the last 200
loses that entry, and its ordinary calls are not recorded until its next harness
command. An exclusive lock on the attack directory itself covers each read,
append and rewrite of the log, so no lock file is added to the attack, and the
rewrite replaces the file atomically and leaves it read-only.
The recorder splits a command with the guard's lexer settings and attributes a
compound command to each workspace once. Quoted or escaped separators do not make
a harness call. Only the direct command that the host reports is seen, not programs
it starts. If the parser fails, the recorder appends nothing for the whole call. The
recorder never blocks a tool and the PreToolUse guard does not depend on it.
`status` shows the last three entries of the latest session with a harness-command
entry, and that session's count. A log without such an entry keeps the unfiltered
view, and anonymous harness entries select nothing.
The 40th continuation requests one summary; later
Stop calls permit stopping until an explicit `search resume`, even with absent or
false `stop_hook_active` and after an admitted alternative or replan. An ended
objective permits stopping at once and spends no continuation, in a focused
session and in any other.

Reported direct `Bash` and `exec_command` (`command` or `cmd`, with `workdir`)
operations and the documented `export PATH=...:$PATH` bootstrap are normalized.
Supported patch add/update/delete/move operations protect `.search` snapshots and
artifacts, generated `SEARCH_TREE.md`/`LINEAGE.md`, discovery pointers, and native
records under custom roots. Never combine changes to `unit.json` or bound
evidence (including moves or deletes) with a draft or evaluation write.
Change inputs, rerun `check-unit`, then write the documents. Keep this order
even in custom unmanaged roots where automatic gate discovery may be limited.
Read-only file references and command-like prose are not write authorization.
The hook skips a shell token as a path when one of its slash-separated
components is longer than 255 bytes, since such a token names no file; free text
of that length, such as a long `task add` text with a slash, is not probed. A
shorter token with a slash remains a candidate path, subject to the hook's other
filters for options, interpreter code or module arguments, and newline or NUL
characters.
The guard validates protected paths, root identity and controller integrity.
An unreadable or conflicting registry or a failed `search guard-status` check
blocks managed writes. Preserve the record and report the diagnostic. Verify
the installed `exactory` path and version and follow [Stage 0](SKILL.md#stage-0-resume-the-original-objective)
before changing runtimes. A read-only fallback grants no execution authority.

### Read-only archive inspection

The only archive exception is one simple command using a positively resolved,
trusted system `tar`. Use literal operands with ordinary quoting.

```text
tar -tf ARCHIVE [MEMBER]
tar -xOf ARCHIVE MEMBER
```

The first lists entries. The second streams one member to stdout. `ARCHIVE`
must be a local regular file outside managed roots, protected and verifier
state and generated views, passing lexical and resolved path checks. `MEMBER`
is a literal relative archive name, never a live path. Refuse traversal,
option-like members, expansion, remote or stdin archives, special files and
symlink escapes.

No pipes, grouping, chaining, redirects, substitutions, heredocs, globbing,
environment overrides, extra options, filesystem extraction or mutation are
allowed. Registry and integrity checks still apply. Untrusted resolution,
malformed discovery or fallback mode gives no archive exception. Interpreter,
zsh qualifier and protected-path guards remain unchanged.

### Admission and live evidence checks

Ordinary and adoption admission audit their checkpoint anchors, inherited manifest
closures, accepted renewal bases and transitive acceptance dependencies inside
the locked command transaction. Unaccepted inputs receive an integrity audit;
first verification does not require its own future terminal run. Accepted support
receives the full verification/policy audit before it can justify an allowance.
A failed audit commits no event, account change or workspace effect.
This includes an existing current segment's implicit `renewal_basis` when a
`new` or `inherit` proposal reuses it. Auditing and admission share the pure
`resolve_proposal_account(state, proposal, target)` selector; it does not allocate
or mutate an account. Automatic reuse resolves the current segment, while an
explicit superseded account remains an `account_superseded` refusal. Proposal
context and references are validated before auditing, so an unknown checkpoint
anchor returns structured `dangling_reference` without a transaction prefix.

Local publication packages must contain the exact accepted versions of all local
artifacts in the complete manifest dependency closure, including `source` and
`input` roles. Two required digests for the same local path cause
`conflicting_evidence_versions`; an omitted or replaced required artifact causes
`digest_mismatch`. A refreshed package cannot replace the accepted closure.

## Common-store delivery

`search deliver-closure` exports the currently completed objective;
`search deliver-attempt` exports the current attempt, including unresolved work.
Both commands take the current native controller revision, a non-empty `--request-id`,
and an explicit destination research workspace via `--workspace-root <workspace>` or
`spec.workspace` (if both are given they must resolve to the same canonical directory):

```sh
exactory math --workspace-root "$W" --attack-root attack search deliver-closure \
  --expected-revision N --request-id deliver-closure --json
exactory math --workspace-root "$W" --attack-root attack search deliver-attempt \
  --expected-revision N --request-id deliver-attempt --json
```

When passing extra fields (such as `workspace` or `deliver-attempt`'s optional
`authoring_provenance`), supply a JSON file path to `--spec <file.json>` (or its
alias `--file <file.json>`); `--spec` reads a file path rather than inline JSON,
and omitting it defaults to `{}`.
The destination store must already exist. These records provide the common-store
boundary for consumers; the research harness reads no native store. It shows each
delivered record in the workspace root's `final/math/deliveries/`: the attempt
that the current pointer names in `attempts/`, every closure in `closures/`, and
the earlier attempts in `final/history/math/deliveries/attempts/`.

Delivery holds the native writer lock, validates the full contributing lineage
(mandatory active-closure witness reconstruction, live step evidence under inherited
policies, and workspace-attested review assignments) against one pinned common-store
snapshot, commits to the common store with that snapshot's expected revision (retrying
full verification on concurrent revision conflict), and records a native
`service_operation` event with `delivery_workspace` in `.search/tree.json`. An
identical current record re-verifies before committing; a changed summary writes a
new immutable record and preserves the old one. Re-delivering an earlier attempt
updates its current pointer as described below without rewriting that immutable record.

### Closure delivery

`deliver-closure` requires a non-null active closure, `proof_status` of `proved` or
`disproved`, `execution_status: resolved`, no `control.state_error`, an exact match
between the closure's recorded `acceptance_ids` (and v2 `route_authorizations`) and the
independently reconstructed policy-valid root witness, and workspace-attested
`review-assignment:` provenance across the closure and its entire contributing lineage.
The written common-store record is:

```text
native_closure/<digest(closure)> = {
  schema_version: 1, objective_id: ID, attack_root: AbsolutePath,
  contract: Contract, closure: Closure,
  provenance: {source: "operator", actor_id: "search-controller",
               delivery_integrity_id: "filesystem-audit:deliver-closure"}
}
```

The operation is `native_math.deliver_closure` with common request ID
`native-closure:<digest(closure)>`. Output has
`{objective_id, attack_root, native_closure_digest, workspace}`. Closure delivery
writes no `native_attempt_current` pointer.

### Attempt delivery

`deliver-attempt` requires no closure (when an active closure is present, it enforces
the same mandatory active-closure witness reconstruction as `deliver-closure` and
`audit`). Before each publication attempt revalidate all exported finished-node
receipts, descendants and checked unit evidence against live files. Stale
proof bytes block delivery. An unresolved attempt may have no finished units.
Closure delivery checks contributing receipts and live acceptance dependencies
within its scope. The attempt summary omits local file contents.

```text
{
  schema_version: 1, objective_id: ID, attack_root: AbsolutePath, contract: Contract,
  state: {
    proof_status, execution_status,
    openness: {status, outcome, statement_digest} | null,
    closure_digest: digest(closure) | null,
    root_resolution_eligible: Boolean         # included in v2 deliveries
  },
  obligations: [{id, status, claim}],
  checkpoints: [{id, kind, claim, verification_status, origin_kind}],
  acceptances: [{id, checkpoint_id, obligation_id, outcome, classification,
                 standard, status, claims_openness, evidence_digests,
                 dependency_ids: [AcceptanceID], witness_eligible: Boolean, ...}],
  retreats: [as recorded],
  failed_strategies: [as recorded],
  nodes: [{id, status, cashout_action, finish_receipt: {id, post_digest} | null}],
  totals: {moves, runs, elapsed_seconds, workers, timeout_seconds, historical_usage}
}
```

Historical v1 replay preserves the pre-v2 summary fields so historical digests remain
stable. When the controller holds a disposition ([Dispositions on the user's
instruction](#dispositions-on-the-users-instruction)), the summary also has
`dispositions: [as recorded]`, each entry with its `kind`, the user's words and
its provenance. Without one the key is absent, so a summary from before 0.80.0
keeps its bytes and its digest.

The record is `native_attempt/<digest(summary)>`, containing `summary` plus
`provenance: {source: "operator", actor_id: "search-controller",
delivery_integrity_id: "filesystem-audit:deliver-attempt"}`, `recorded_revision`,
the common-store revision at first delivery, and `recorded_at`, the UTC time
of that first delivery as a timestamp with an offset. The digest excludes
provenance, `recorded_revision` and `recorded_at` and uses the controller's canonical digest, identical to
`research_harness.evidence.digest`. A record that a release before 0.91.2
delivered has no `recorded_at`, and a repeat of its delivery keeps its bytes.
The operation is `native_math.deliver_attempt`
with common request ID `native-attempt:<digest(summary)>` on first delivery
(or `native-attempt:<digest(summary)>:current:<next-common-revision>` when
re-delivering an already stored snapshot to update its current pointer). Output has
`{objective_id, attack_root, native_attempt_digest, workspace, state, summary}`, where
`state` is the summary's state record.

Each delivery also declares the current snapshot for the pair `(attack_root,
objective_id)` through a mutable common-store pointer:

```text
native_attempt_current/<digest({attack_root, objective_id})> = {
  attack_root: AbsolutePath, objective_id: ID,
  native_attempt_digest: digest(summary), recorded_revision: CommonStoreRevision
}
```

The pointer changes through the same prepared mutation as delivery whenever it
does not already name that digest. An exact repeat of an earlier snapshot moves
the pointer back while preserving the snapshot's first `recorded_revision` and
`recorded_at`. Pointer-only mutations use common request ID
`native-attempt:<digest(summary)>:current:<next-common-revision>` so an earlier
delivery receipt cannot replay a later pointer update. Record order never
declares the current snapshot, and different attack roots have separate
successions even when they share an objective ID.

Each delivery also links every accepted result to the review that accepted it.
For each acceptance of the delivered state whose status is `accepted` and whose
review has a `review-assignment:` attestation, the same prepared mutation writes
one immutable link record:

```text
native_acceptance_review/<digest({attack_root, objective_id, acceptance_digest})> = {
  attack_root: AbsolutePath, objective_id: ID,
  acceptance_digest: digest(acceptance), acceptance_id: ID, checkpoint_id: ID,
  evidence_digests: [as recorded in the acceptance's audit],
  review: {assignment_id, final_assignment_id, attempt_id, output_digest},
  provenance: {source: "operator", actor_id: "search-controller",
               attestation_id: "filesystem-audit:deliver-attempt"}
}
```

`assignment_id` is the review assignment that the attestation names, which is
the first turn when the review ran as a reading chain or as a series in parts.
`final_assignment_id` is the last turn of that chain or series, and the same
assignment for a review of one turn. `attempt_id`
and `output_digest` are those of the observed output of that final turn in the
common store. The summary and its digest do not hold the links, so
`native_attempt_digest` and every record that cites it stay as they are. A
repeat of `deliver-attempt` for an unchanged state that the current pointer
already names writes the link records that the store lacks and nothing else:
it adds no attempt record and does not move the pointer. Such a repeat gives the
links to an attempt that was delivered before 0.88.0. A repeat of an earlier
snapshot, which the pointer no longer names, writes the missing links too and
moves the pointer back, as stated above. A link record stays when its
acceptance is later invalidated. A link key
that already holds other content refuses the whole delivery with
`record_conflict`. Check shared-store replay and artifact integrity separately
with [record-check](../../docs/research-cli.md#record-check).

Keyed collections are ordered by controller ID; retreats keep recorded order.
`failed_strategies` contains the retained entries of
`control.strategy_refresh.failures`. Each node names its latest succeeded
`finish` receipt by recorded revision (then receipt ID), or null, and its recorded
cash-out action, or null. Pending hypotheses and invalidated acceptances remain
labelled as recorded. An archived acceptance without `claims_openness` exports
false; `evidence_digests` comes from its recorded audit.

`moves` and `runs` are the controller's cumulative consumed totals across accounts
(`used_moves` and `used_runs`), excluding reservations and allowance limits.
`historical_usage` copies the controller's `known` or `unknown` accounting status;
unknown historical work is not inferred. `elapsed_seconds` is null because native
records do not account elapsed duration. `workers` is the largest admitted worker
limit, or zero without an admission; it is an allocation bound. `timeout_seconds`
is the largest admitted timeout limit across nodes with an admission, or zero
without any. Neither bound measures elapsed usage. Delivery preserves
the objective's current findings and decides no proof credit, difficulty, renewal
or cash-out entitlement.

### Delivery refusals

| Code | Command | Condition |
| --- | --- | --- |
| `invalid_record` | Both | Nonempty or invalid spec, invalid native revision/request-ID type, or unsupported service routing |
| `revision_conflict` | Both | Expected native revision differs from current state |
| `store_missing` | Both | Associated common store does not exist |
| `review_workspace_mismatch` | Both | Recorded common-workspace references conflict |
| `audit_failed` | Both | Fresh accepted-evidence or resolved-closure audit fails, including on a repeat; details are the failures map keyed by acceptance id |
| `record_conflict` | Both | An immutable record's key already contains different content |
| `native_completion_required` | `deliver-closure` | Objective is incomplete, reopened, unresolved, or has a state error |
| `review_assignment_required` | `deliver-closure` | Closure lacks an observed native review |
| `digest_mismatch` | `deliver-closure` | Closure differs from its pinned bytes |
| `native_state_pending` | `deliver-attempt` | `control.state_error` is set |

Unreadable or malformed spec files fail with `invalid_input`; invalid CLI arguments
fail with `invalid_command`. Native storage and common-store errors retain their
structured codes. A refused delivery changes no native findings or common record.

## Immutable evidence manifests

Keep three types of evidence distinct.

| Record | Binding |
|---|---|
| Native unit | `unit_sha256` for metadata and `evidence_sha256` for the canonical per-file `evidence_manifest`. |
| Analytical checkpoint | Raw proof hashes with [local file references](#analytical-checkpoints-and-acceptance) and a verified analytical receipt at acceptance. |
| Deterministic checkpoint | Result hashes and step pointers linked to authenticated runs, reviewed inputs, policy and interpretation. |

A digest alone cannot establish scientific credit. Verify all applicable
dependencies and exact claims. Capture the code, certificate and independent
checker or the theorem and toolchain, plus declared external dependencies.
Each reviewed computational verification binds the following records.

```text
Verification = {
  run_id: RunID, result_digest: SHA256(TerminalVerificationResult),
  policy_review: ResultReview,
  requested_declaration: Text|null, requested_type_digest: SHA256|null
}
TerminalVerificationResult = {
  schema_version: 1, run_id: RunID, claim_digest: SHA256(Claim),
  input_digest: SHA256(FrozenVerificationInputs),
  commands: [{argv: [Text], exit_code: Integer,
              stdout_digest: SHA256(RawBytes), stderr_digest: SHA256(RawBytes)}],
  declaration: Text|null, theorem_type_digest: SHA256|null,
  toolchain_digest: SHA256|null
}
FrozenVerificationInputs = {
  schema_version: 1, claim_digest: SHA256(Claim),
  artifacts: EvidenceManifest.artifacts,
  external_dependencies: EvidenceManifest.external_dependencies
}
```

The run must exist in authoritative `state.runs`, have `status: terminal`, and
bind exactly `result_digest` and `input_digest`. Importing a result JSON file
cannot create that run. The policy review pins the terminal result and exact
claim; its findings cover checker correctness/completeness or formal statement,
requested declaration/type and permitted axioms as appropriate.
Certificate results have one successful command and null Lean fields. Lean
results have successful build and inspection commands, the exact requested
declaration/type, and pinned toolchain/type artifacts. Inspection output must
identify the requested declaration exactly once and use only the existing
standard axiom allowlist. Plausible output with nonzero exit status is rejected.
Only the executor records launched commands and their charges. The
controller binds each acknowledged move to its journal receipt.

```text
{node_id: NodeID, move: Integer[1,24], reservation_id: ID,
 journal_prefix_digest: SHA256(RawJournalPrefix), problem_digest: SHA256}
```

Only acknowledged, immutable reservations may create receipts. The complete raw
prefix, including the harness-derived last move's problem digest, must match the
actual journal bytes. Appending later moves preserves earlier receipts. Changed
prefixes fail audit. No public spec can inject receipts, and adoption does not
synthesize them from old line counts. Existing pass rules remain 8 moves per pass,
3 passes and the 24-move hard cap; default templates remain 24 runs, 300 seconds,
and one worker.

## Exact local delivery packages

Keep each local package tied to its node and unit number. Include the exact
`unit.json`, `check-unit.json`, evidence files, draft and evaluation. Preserve
the inventory, consolidation and handoff when applicable. A unit stamp covers
only its [documented files](CASHOUT.md#check-the-evidence-before-drafting).
It does not cover arbitrary build trees, draft text or the closure package.

`units/FINISHED.json` contains only `outcome` and `units`. Validate required
descendants and all units. An explicit recheck creates a new evidence identity
without changing that receipt's shape. The finish digest alone cannot identify
a proof version. Never infer an accepted result from a local package.

## Explicit adoption and preserved history

Use `exactory math search adopt --spec adoption.json` with revision and
request ID. Supply `{mappings: [ImportMapping], inputs: [Input]}` with 1
to 64 explicit mappings. Only reviewed adoption imports historical work.
Adoption alone grants no execution allowance, run receipt or acceptance.

```text
ImportMapping = {
  attack_slug: Slug, claim: Claim, target_obligation: ID|null,
  logical_predecessor: NodeID|null, snapshot_digest: SHA256(LegacySnapshot),
  snapshot_paths: [RelativePathWithinNode], usage: {moves: Integer|null, runs: Integer|null},
  review: ResultReview, verification: AdoptionVerification|null
}
LegacySnapshot = {
  files:[{path:RelativePathWithinNode,digest:SHA256(RawBytes)}], omitted_paths:[RelativePath]
}
AdoptionVerification = {proposal: Proposal, review: Review, allowance_review: ResultReview}
```

The import review subject is ImportMapping without `review` and `verification`.
The snapshot boundary explicitly lists every relevant visible research file.
Automatic traversal excludes hidden files/trees and `build`, `dist`,
`node_modules`, `__pycache__`; exclusions are visible in `omitted_paths`. Required
proof sources in an omitted tree must still be explicitly frozen or declared as
read-only proof dependencies before acceptance. Adoption does not claim a complete
proof closure from this snapshot alone. Problem, journal, parent, FINISHED, units,
and manual lineage bytes remain unchanged. Native parents must be mapped first;
native parents and logical predecessors are separate relationships.

Historical nodes have `proposal_id:null`, no fabricated admission/studies, and
status `imported` when unfinished or `finished` when an actual historical FINISHED
exists. Both are read-only imports. They cannot produce new local checkpoints,
retreats or lifecycle facts. Historical local completion grants no proof acceptance.
The generated tree and lineage show the original objective and residual obligations.
Preserve manual lineage byte-for-byte. Link to a separate generated view when occupied.

Usage fields are reviewed cumulative lineage observations. Unknown history stays
`historical_usage:unknown`, with null historical counters. Observable journal
counts are retained as lower bounds. Copies of the same normalized exact claim
share the historical account; increasing known observations can only increase its
usage. No source alias or changed snapshot creates a fresh verification account.
Unknown objective usage refuses a new allowance under a finite global cap.

The first controlled verification has a separately reviewed allowance subject:

```text
{import_id:ImportID, snapshot_digest:LegacySnapshotDigest, claim_digest:SHA256(Claim),
 proposal_digest:SHA256(Proposal), limits:Limits}
```

Its verification-only account has immutable
`adoption_basis:{import_id,snapshot_digest,review_digest,claim_digest}`,
`role:verification`, and `adoption_proposal_digests`. The underlying ordinary
proposal/review and independent allowance review are pinned. The basis permits
the explicitly approved first verification despite unknown prior history; it
does not make that history known. An arbitrary adoption_basis on a research
account cannot unblock it. Revalidation and reviewed changed inputs use the same
current account and remaining allowance, never fresh counters.

If an equivalent managed verification already belongs to another account lineage,
adoption with requested verification atomically refuses with
`managed_verification_amendment_required`. Error details contain `node_id` and
the complete `current_account`, resolving superseded account IDs to the current
segment. Use an ordinary reviewed verification amendment on that existing account,
subject to its remaining allowance and history checks. Adoption does not silently
merge the lineages, clear unknown history, or create another first-verification
allowance. The refused command commits neither its import nor its allowance.

`service.imports` retains original records. `service.import_versions` appends
reviewed same-path amendments, preserving exact claim, target, native/logical
lineage and original history. Shortening/changing the preserved journal, editing
native parent or historical FINISHED bytes, or reducing recorded usage is rejected.
`service.adoption_allowances` pins each approved snapshot version explicitly.
An unchanged replay reuses the node. A genuinely new input version cannot reopen
a finished verification node or overwrite its admission; it needs another
ordinarily reviewed verification node on the same account. Exhaustion remains
exhaustion and must be resolved through a bounded, explicitly authorized renewal.

## Locked command construction and recoverable projections

The writer checks request identity and revision under the controller lock,
validates the operation, stages immutable content and commits the event
document atomically. Interrupted effects must reconcile with the original
intent or receipt. Preserve conflicting evidence for recovery. A read-only
status, next, packet export or audit never repairs files.

Treat `SEARCH_TREE.md` and generated lineage as views of the committed
revision. `exactory math search render --expected-revision N --request-id ID`
creates a missing node `LINEAGE.md` without replacing a concurrent creation.
It may refresh a generated file only when prior ownership and its digest
match. Preserve authored, unknown or edited `LINEAGE.md` byte-for-byte.
Publish separate lineage at `.search/views/lineage/<node-id>.md` in that case.
A filename or heading cannot establish ownership. Unsafe ancestors,
symlinks and special files block publication.

Follow the link from `SEARCH_TREE.md` to the actual destination. The view
manifest records the destination, digest, objective, node and revision.
An identical render retry can recover interrupted publication. Never repair
a view by copying over authored work. Render does not confer proof credit.
