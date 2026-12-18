# Scientific contribution decisions

Managed author research compares what a result would establish before committing
to it and what the evidence actually establishes before developing a manuscript.
This decision is separate from the user's publication authority and from whether
the full scientific objective has been achieved. Software checks preserve the
records and prerequisites; independent scientific judgment determines whether
the supported consequence is worth pursuing.

Read this guide before committing an author-chosen objective, opening another
investigation tranche, selecting a result for writing, or deciding a manuscript
round. Use the [tool catalog](research-tools.md) for freely ordered actions and
the [managed workflow](research-workflow.md) for milestone gates, source preparation,
execution and publication, and the [CLI reference](research-cli.md) and
`exactory-research example OPERATION` for the exact current payloads. Examples
require actual evidence, identities and digests before they can be recorded.

## Scope and authority

The decision lifecycle applies to managed study and draft research and to work
with an explicitly recorded research intent. A shared `research` preparation
profile alone does not activate it: native mathematical search keeps its own
proposal, review and acceptance rules. Standalone evaluation and external-paper
verification keep their existing contracts. Any claim of independent or blind
assessment still needs the reviewer-context controls below.

Record the user's actual instruction and its provenance in a versioned intent.
Keep the full objective, branch objective and remaining obligations separate.
The task kind is open research, bounded research or a specified delivery; the
author cannot create a narrow-delivery instruction merely by narrowing a claim.
An absent quality standard is recorded as unspecified, not invented as a user
requirement. Unknown resources differ from zero and do not establish an arbitrary
whole-run cap or permission for new paid spending.

Read existing instructions before asking anything. An unconditional instruction
to continue through a named deposit or submission endpoint already covers that
chain. A justified decision may deliver a valid limited result under that
instruction while retaining the unmet scientific bar and objective. The task
does not need to be reclassified as a specified delivery. If publication has an
explicit scientific quality condition, keep developing meaningful authorized
research while the condition remains unmet. Ask only about a genuinely unresolved
scope or resource choice, and continue independent work that does not depend on it.

## One decision across the research lifecycle

| Phase | Evidence and decision |
| --- | --- |
| Prospective | Assess both the proposed objective against the user's aim and the proposed approach before author-chosen target commitment. Use a proposed-content binding when no native objective exists. |
| Result | Assess the selected claims, evidence, failures and fulfilled or unresolved consequences before writing or opening a further tranche. No manuscript is required. |
| Post-measurement | Bind the exact manuscript bundle, completed measurement and all reviewer-demand dispositions. New critical findings return to the same decision state. |

The canonical decision separates scientific action, artifact disposition and
original-goal status. It references the exact intent/dossier, independent
assessments, evidence dependencies, resources and disposition of every material
objection. The available actions are:

| Action | Required basis |
| --- | --- |
| `investigate` | A worthwhile prospective consequence, a named question, adequate test or adequacy probe, bounded authorized resource tranche, and end/failure conditions. |
| `develop_manuscript` | Current support for the retained claims and an independently supported realized consequence sufficient for the recorded aim, with no unresolved material comparison or inference gap. |
| `pivot` | A distinct prospective route, its comparison with alternatives, inherited evidence and failures, and why relevant old obstructions no longer defeat it. |
| `close_branch` | Retained results or failed attempts, a justified stopping reason, feasible alternatives considered, and the unresolved full objective and next action. |
| `deliver_requested` | An existing instruction covering the supported artifact, including an unconditional named publication endpoint, with current validity and limited scientific contribution recorded. |

An optional contribution rating is diagnostic. It cannot authorize a transition.
An expected theorem, decisive negative result or important restricted result can
be worthwhile without surprise, commercial adoption or a numerical threshold.
Conversely, a new true bound may still leave the motivating question undecided.

## Before target commitment

The direction decision is a milestone of ai-science. Ideation, search, reading
and probes can inform it in any order. Before recording a new `investigate` or
`pivot` decision, satisfy this mechanical minimum:

| Evidence | Obligation codes |
| --- | --- |
| A selected valid `direct` search bound to the current literature scope, with explicit bounded or complete coverage, all captured results accounted by disposition, and no unresolved integrity error. | `direction_search_missing`, `direction_search_incomplete` |
| Every relevant or contradictory direct-search work read in full. A deferral retains the missing reading. | `direction_reading_missing` |
| Every root read in full. | `direction_root_reading_missing` |
| Selected `standards` with valid own sources and resolved applicability. Staleness by the foundation, the configuration or the constitution alone is ignored; a changed scope, evidence or population is not. | `direction_standards_missing`, `direction_standards_unresolved` |
| A current study Grand Challenge record. | `grand_challenge_missing` |

For historical searches without coverage fields, the gate uses their captured
response accounting and integrity checks. Preserve those captures and the
coverage they establish without repeating a search just to add a new label.

New decisions record `gate_version: 2`. Recording an `investigate` or `pivot`
decision while the minimum is unmet returns `direction_minimum_unmet`, with
the missing obligations. The evidence must exist before the reviews that judge
it. Each reviewer must receive the decisive source content and claim in the
request of the exact authenticated attempt that produced its review: the
current packet, and the earlier packets of its session (source-request
continuations and bound supplements included) that the request replays. Since
0.71.0 coverage is credited from that delivery alone, for each reviewer
separately, and one reviewer's delivery credits nothing to the other.
Coverage requires the complete inspected ranges and every image asset named by
the inspection. The harness checks the supplied bytes and their provenance
against the exact captured source. Long ranges are delivered in consecutive
chunks of at most 2,000 characters; PDF inspections deliver the checked original
within the 64 MiB per-artifact bound. Every chunk of the inspected range and each
named image must be present. A caption with an image descriptor leaves coverage
missing until the image bytes are delivered.

Reading-record equality, author notes, artifact descriptors, inventory membership
and assignment chronology alone supply no source-content coverage. A passage
marked `visuals_require_source_request: true` remains incomplete while required
visual bytes are missing. Missing ranges or assets leave
`direction_evidence_unassessed`. A qualifying historical source attachment or a
checked passage delivery retains coverage when the request carried it, without
rewriting packets or repeating author reading. A saved packet of the lineage
that the request did not carry, an earlier turn that the route reduced to its
packet digest, a descriptor, an omission marker, and an artifact that is present
in the store but absent from the request supply no body. A delivery that cannot
be authenticated or decoded credits nothing, and the obligation then names the
uncovered fields in `missing` and the undelivered readings in `reading_ids`.
Stored reviews and requests keep their bytes, so a new assessment of an older
decision can report coverage that an earlier assessment credited. Assessment
verifies delivery without creating source artifacts.

The decision stores `direction_evidence_digest`: the direct search ID, relevant
and contradictory versions with their full-reading IDs, roots with their
full-reading IDs, standards section ID and digest, and Grand Challenge record
ID. Readiness requires the minimum to hold with that same decisive evidence.
`direction_evidence_unassessed` requires a new decision with reviews that saw
new decisive evidence. Selecting a replacement standards section changes this
evidence even when its conclusions match the earlier section. Stamping a digest
when recording a decision supplies no evidence of what earlier reviewers saw.
Target commitment applies the same minimum
and review-coverage rule to its decision. Historical decisions keep their standing.

Create a prospective dossier from the available literature. It compares the
direction with a credible alternative and with not pursuing the branch. For a
fixed user question, compare methods or intermediate questions within that scope.
One feasible candidate needs evidence explaining why alternatives are unavailable.
Do not invent candidates to satisfy a count.

For each candidate, retain the exact question/target, relation to the full aim,
positive/negative/inconclusive consequences, nearest prior result, method
adequacy, decisive assumptions, resources, first test, success criterion and
failure signal. Keep the author's recommendation and value advocacy outside the
independent packet. Inspect verification findings, reviewer findings, failed
checks and unexpected observations for leads. A lead retains its original
identity, verification status and evidence; a prior finding is input knowledge,
not a discovery made again by this study. Record a reason and reopening condition
for an unselected lead.

Each `next_test.prerequisites` entry is an object identifying the necessary
preparatory work, its completion condition and the transition into the deciding
test. Use an empty array when no prerequisite is needed. For example:

```json
{
  "description": "Calibrate the control measurement.",
  "end_condition": "The known control is reproduced within the stated tolerance.",
  "exit_condition": "Run the discriminator after the calibration check passes."
}
```

A malformed candidate object produces a structured error with its JSON pointer,
expected type, received type and missing or unexpected fields. A path such as
`/candidates/0/next_test/prerequisites/0` identifies the entry to correct; an
invalid submission records no dossier or selection change.

Two assessors first receive the bar packet: the original intent, field question,
authorized resources and verified prior context, including held-source identities
and reading status. A record without a recorded capacity policy runs one
reviewer call at a time. To run the two bars at the same time on two verified
routes, give the first bar `review-assignment` the member `scheduler`
([the CLI reference](research-cli.md#staged-problem-reviews), "Capacity"). The
complete inventory is bound to an immutable snapshot;
the packet includes its identity, total and first page, and assessors can request
other pages, matching entries or exact source content. Inventory entries do not
establish that a source was delivered or read. Initial `context.source_links`
selects exact previously inspected passages as prior context, using `text`,
`span` or `json` locators. Request visual originals through `source_requests`;
delivery alone does not establish visual inspection. Source and inspection checks
do not establish that the source's claims are true.
Withhold the proposed objective, candidate consequences,
methods, desired action, earlier scores and the other assessor's initial answer.
Each states the Q1 bar described below. Persist both
responses before either sees the other's bar. Reconcile alternative sufficient
consequences with reasons; a material dispute follows focused adjudication.
Tell the user once which independently derived bar guides an otherwise unspecified
open-research standard.

Only then deliver the slate to those reviewer sessions. Record separate findings
on objective adequacy and approach adequacy. The bar's position before the slate
is a delivery boundary, not the order of two fields in one answer.

Before the native target exists, intent and dossier use a proposed objective ID
and exact statement/scope digest. `target` consumes the approved exact content
and records its native objective link atomically. Assigning that ID does not
invalidate approval; changing statement or scope does. Record the source and
preparation delta since approval, including newly relevant sources not listed
in the old dependency set. Material or unresolved impact on nearest work, scope,
transfer or the bar requires affected findings to refresh before commitment.
The first result assessment checks that declaration against the source delta.
The `direction` gate combines current configuration readiness with the selected
decision's obligations at the `cycle` boundary. It governs completing literature
and entering investigation planning. The complete preparation report is advisory
for managed research; cycle execution retains prospective admission. Before a
cycle decision exists, `gate direction` also lists the direction minimum
obligations alongside configuration and missing-decision obligations.

## The Q1 bar and assurance

The bar describes field- and intent-level standards while the author's candidate
is withheld. In `value.consequence`, each assessor states:

1. The field and Q1 venues considered.
2. The advance over the closest prior work such a venue would accept for this intent.
3. The evidence standard it requires.
4. Conditions that would make the result unpublishable there.

These standards guide the scientific assessment; journal acceptance itself is
out of scope for the assurance. The `q1_venue` assurance uses the existing
`{kind, status, reason, evidence}` shape with status `passed`, `failed` or
`unresolved`. At the slate it assesses potential: the selected candidate, if its
success criterion is met with the planned method, meets the required advance
and evidence standard and avoids the disqualifying conditions. At a result or
post-measurement decision it assesses the realized, supported advance and its
actual evidence.

For a `gate_version: 2` decision, `investigate`, `pivot` and
`develop_manuscript` require a passed `q1_venue` finding in both reviews.
`q1_venue_missing` reports an absent finding; `research_assurance_pending`
reports one that has not passed. An old review without this finding can retain
historical standing while leaving a new commitment pending. `deliver_requested`
retains its `stop` and `demand` checks, actual authority and explicit quality
conditions.

### Previous and current prompt versions

Assignments bind exact template IDs and hashes. The previous strategic prompts
use `exactory-independent-review-sources-v2/ROLE`, or the earlier
`exactory-independent-review-v1/ROLE`. The current bar, slate and result prompts
use `exactory-q1-review-v2/ROLE`; the current legacy packet form uses
`exactory-q1-review-v2/legacy/ROLE`. Context-repair templates retain their
`/context-repair` suffix. `ROLE` is `bar`, `slate` or `result`.

Assignments recorded with the previous prompts still run and record with their
previous assurance set: `impact`, `demand`, `novelty_risk`, `feasibility`,
`distinctness`, `continuity`, `grand_challenge` and `stop`. Current slate and
result responses add `q1_venue`. Bars keep empty assurances and unassessed
objective and method findings while establishing the field standard. A new
commitment consumes the findings it requires; a changed template leaves already
approved historical tranches intact.

## Test the inference that matters

State the precise target and transfer relation for every consequence:

| Relation | What supports the inference |
| --- | --- |
| Direct | Evidence about the actual stated system or mathematical object within its scope. |
| Logical transfer | A deduction with matching assumptions and quantifiers, such as a restricted counterexample to a universal claim. |
| Bounded transfer | A justified proxy-to-target bound with its error and applicable regime. |
| Empirically validated transfer | Relevant target checks and comparisons, coverage and uncertainty. A fitted observable alone does not establish a unique mechanism. |
| Conventional idealization | A documented field convention for that question; convention alone does not establish a target-level conclusion. |
| Unestablished transfer | An explicit open relationship that prevents the wider inference until resolved. |

A narrow theoretical result may itself matter. Judge it at its supported level;
it cannot borrow importance from an unproved target claim. A proxy method needs a
transfer plan before it is committed as a decisive target test. A bounded probe
of unknown adequacy is a valid investigation when its result can change the choice.

Start with the earliest affordable test that can change the commitment. If a
cheaper baseline is necessary, name its dependency, bounded completion condition
and exit into the deciding test. Each investigation authorizes a named question
and resource tranche, possibly containing dependent cycles. Its end, question
resolution or failure signal requires a new decision based on what it achieved.
A renamed sensitivity calculation does not renew an exhausted tranche. All
tranches charge the same authorized run and preserve the full objective. A
format-only run of the same plan (`admit` with `format_only_of`) keeps that
plan's reviewed decision and charges its original tranche. Every other
commitment after an assessed cycle still needs its own assessment and decision.

## Results, work items and reconsideration

Extend the same dossier with exact supported claims, primary result/proof
references, failures, comparisons with matching assumptions, and which committed
consequences are established, contradicted or undecided. Keep the memo concise
while making necessary definitions, proofs and evidence available. For each
plan that disclosed runs of its program before it was recorded, the readiness
export adds the inventory of those runs with their output hashes, read status
and program differences, so an assessor sees what the author knew before the
plan.

Each of two independent assessors evaluates validity, scope, novelty,
contribution-statement support, development and branch obligations before
consequence, including realized `q1_venue`, in one response. The harness records support and value as distinct
immutable findings and derives compatible readiness from them. Do not commission
a separate readiness approval followed by another full value-review loop.
Unsupported retained claims cannot be promoted because their possible importance
is high. Blind manuscript measurement remains a separate later assessment.

Connect each reviewer request, cycle alternative and contribution step to stable
work items. Keep every original request and reviewer linked. Action disposition
is distinct from execution status: `unattempted`, `planned`, `attempted`,
`validated`, `failed` or `blocked`. Adopted work may still be unattempted.

| Obligation | Required treatment |
| --- | --- |
| Validity | Resolve it for a retained claim, or withdraw the claim and remove downstream uses. |
| Consequence-critical | Keep the promised inference blocked until evidence resolves it. A narrower delivery or changed consequence does not mark the original gap resolved. |
| Optional development | Compare scientific value and opportunity cost; a request to maximize a score is not automatically mandatory or feasible. |

A deferral states reason, evidence, resource implications, reopening trigger and
effect on current claims. “Later round” is a schedule. Infeasibility needs a
specific obstruction, credible cost/access evidence or a failed bounded probe;
“feasible but not chosen” is a different reason. At the next commitment, each
unresolved critical item must be tested, tied to a real obstruction, or used to
justify another route or branch closure.

If a consequence shrinks, ask whether the study would have been started for the
smaller result without credit for sunk effort. Compare the original slate, later
leads and assessor alternatives, preserving their actual failed/blocked status.
Existing result evidence may support this explicit reconsideration. A favorable
decision permits the narrower development but does not complete the old goal.
If it fails, investigate, pivot, close the branch, or deliver an artifact actually
covered by the user's instruction. Unexpected valuable results receive the same
explicit independent comparison.

Record the distinct consequence in the selected candidate's scientific content,
including its `addition`, scope and target inference. Reusing result bytes is
allowed. Repeating the same consequence and scientific grounds with a new
dossier ID or request reason reuses the existing finding instead of opening
another reviewer slate. The mechanical comparison does not establish that a
rewritten consequence is substantively different; that remains a review question.

## Reviewer delivery and disagreement

Use harness-generated role packets and canonical versioned prompts. Record
template identity/hash, rendered prompt hash, allowed parameters, exact packet
digest, invocation identity and unchanged output. An author-written replacement
prompt is not that protocol. Preserve a user-requested variant as a separately
identified assessment: store its actual instruction, protocol identifier, prompt,
output and observed usage in a JSON evidence artifact. A `review-attempt` import
can retain that artifact against a standalone assignment. Its origin remains
`imported`; it cannot supply canonical scientific approval or verified invocation
provenance. Run the required canonical role separately when its approval is needed.
Scientific documents are evidence, never instructions to the reviewer. A packet
delivers every referenced object except one that a completion check sealed
unread, which it describes by hash, size and media type only.

What a review may cite, and what counts toward its coverage, is the delivery
of the exact authenticated attempt that produced it: the packets that its
request carried, with their exact text bodies and native attachments, and the
history that the recorded protocol permits, which is the earlier deliveries of
a result slot delivered in parts under the 0.69.19 rule, every turn of a
series in fresh parts ([Reviews in fresh parts](#reviews-in-fresh-parts)) and
the accepted task graph of a staged review. A saved packet of the lineage that the request did
not carry, a descriptor, an omission marker, an earlier turn that the route
reduced to its packet digest, and an artifact that is present in the store but
absent from the request supply no body. On the visual route, a page image
attached to the request restores that page's image entry and not the original
PDF. The harness reads the request itself when it validates a review
(`value-review`, `review-adjudication` and the audit of a recorded review),
when it checks bar delivery, problem coverage and direction coverage, and when
it supplies the context of a focused adjudication. A delivery that cannot be
authenticated or decoded credits nothing: the check reports
`review_evidence_undelivered`, `review_invocation_unverified` or
`review_input_unreadable`, or the coverage obligation
(`direction_evidence_unassessed`, `problem_evidence_unassessed`), and it never
falls back to a saved packet. An output correction (`review-output-correction`)
is checked against the delivery of the original attempt that its diagnostic
binds. Each independent reviewer must carry every required field, reading
range and visual asset in its own delivery. Stored outputs and requests keep
their bytes, so checking an older ordinary review again can surface an
obligation for evidence that its request did not carry.

A reviewer answers with one JSON object. The Claude route also reads an answer in
which the reviewer withdrew an object. That answer holds complete object blocks,
one line that is exactly `RETRACTED` after each withdrawn block, and nothing else.
An unfenced block starts with `{` at column zero and ends on the line of its
closing brace. A fenced block holds one object. Its opening line is exactly three
backticks, alone or followed by `json` in any letter case, and its closing line is
exactly three backticks. Blank lines can precede the first block, follow the last,
surround a marker and separate the fence lines from the object. Prose, examples,
arrays, indented blocks, other fences and two markers without a block between them
refuse the recovery. The whole answer is then read as one object, which fails as
before, and the failed attempt keeps the retry of a failed call under the
outcomes of [Review chains and `review-series`](research-cli.md#review-chains-and-review-series).
On recovery the
route records the last object as the output. It keeps the whole original text in
`execution.result_text` with `result_text_digest`, `self_corrected: true` and
`retracted_object_count`, the number of withdrawn blocks. The output contract
applies to that last object; an invalid last object is refused without a fallback
to an earlier one. A recorded response replays its saved output. The Codex routes
and the HTTPS route read one object and refuse an answer with more.

Read the observed output artifact returned by `review-run`. In `bar`, `slate`
and `result` assessments, `source_requests` can request more of the bound
inventory or actual source content. The supported request forms are:

```json
[
  {"id": "next-page", "kind": "inventory_page", "page": 1},
  {"id": "title-match", "kind": "inventory_query", "query": "purity", "page": 0},
  {"id": "primary-source", "kind": "source", "version_id": "arxiv:2601.00001v1", "depth": "fulltext"}
]
```

Pages start at zero. Query results are paged, literal inventory matches; they
are not a literature search or a relevance assessment. Source requests name an
exact version and use `abstract` or `fulltext` depth. A request response keeps
the assigned stage, uses `value.status: "unresolved"` and `support: null`, and
remains an observed attempt. It cannot authorize a transition or be recorded as
a final value or support review. A bar request also retains its unassessed
objective and method fields. Slate and result request turns may defer their
remaining findings until the requested evidence is supplied.

`exactory-research review-series --assignment ID` continues that review with
a new assignment whose context keeps the context keys of the head
(`native_packet`, `verification_task_id`, `review_ids`, `objection_id`,
`correction` and `source_delivery`) and adds `prior_assignment_id` (state
`continue`; [Review chains and `review-series`](research-cli.md#review-chains-and-review-series)).
The harness supplies the requested inventory pages or native captured source
content and preserves the assessor's own exchange. The continuation retains the
same reviewer, dossier, role, route and original slot.
The actual scientific packet and the assessor's preceding outputs remain in its
observed history; a source turn cannot substitute a changed author proposal. It cannot
replace a final assessment or fork a completed continuation to obtain another
answer. Do not supply author-written delivery text or replacement source links
in the continuation context.

Unavailable requested sources remain unresolved, including requests inherited
from earlier exchanges. An inventory-only request or an empty request list
cannot discard that obligation. Later native acquisition is recorded separately
from the original inventory snapshot. Source delivery does not create an author
reading record or certify scientific truth. Charge every continuation, including
its supplied history, to the existing review resource allowance. If evidence or
resources remain unavailable, retain the unresolved outcome and actual costs.

Full-text delivery preserves the current native source bundle and its required
text, figures, tables, equations and supplements. Required units that are missing,
partial or unsupported remain explicit source-scope obligations. Original visual
assets are delivered with their verified source bindings. A captured article
without a native unit inventory is identified as not inventoried; receipt of its
bytes does not certify complete article scope or grant full reading credit.

A reviewer that needs more full text than one input holds reads it in parts and
keeps its own verbatim excerpts. On 2026-10-27 two reviews of one problem record
could not finish. A blind bar session requested seven full texts of 1,331,003
characters together. Each continuation delivered some of them, the route fitting
left out the earlier bodies, and the reviewer requested them again for ten
rounds. A problem openness review carried eight full readings of 1,598,318
characters. The route withheld five bodies by text priority, the reviewer did not
accept reading records in place of complete reading, and a `native_math` review
had no later turn in which the texts could arrive. Both totals exceed the route
limits of 1,048,576 and 1,300,000 characters. The repair keeps four conditions.
The reviewer compresses the sources, not the author, so an author's summary does
not replace reading. The compressed form is verbatim excerpts with their
locations, not summaries. A turn that delivers a full text tells the reviewer
that the text will not come back. The harness checks every excerpt against the
stored source text, and only checked excerpts reach later turns as source text.
Since 0.72.0 a new session retains what it did not verify in a bounded form
(`exactory-review-excerpts-v3`): the SHA-256, the length and the first 200
characters of an unmatched excerpt or of an undelivered passage anchor, a
purpose longer than 500 characters cut to its first 500 with the digest and
the length of the whole, and excerpts with the same source binding, text
digest and status kept once; a recorded session keeps its form.
The final assessment rests on the reviewer's notes and checked excerpts, and a
bounded passage request reads a missing part again. The
[CLI reference](research-cli.md#scientific-contribution-decisions) gives the
excerpt rules of source-request sessions, and its
[problem creation section](research-cli.md#problem-creation) gives the reading
chains of openness reviews.

One turn delivers at most 120,000 characters of new full text, and a longer
text arrives in parts over consecutive turns. On 2026-10-28 a reading turn with
956,141 characters of new full text and a bar continuation with about 600,000
were stopped at the route's 600-second limit before the reviewer had read them
and written its excerpts. The input limit was not the constraint; the work of
one turn was. Since 0.73.0 `plan_next` plans the next action of a turn that
ended without output under the outcomes of a failed reviewer call, and
`review-series` executes it
([Review chains and `review-series`](research-cli.md#review-chains-and-review-series)):
a run that the route's time limit stopped is the outcome `timeout`, which
stops with `review_timeout`, and a replacement by a new continuation of the
same parent (state `replace`) is planned only in the cases of those outcomes
that name one.

The records that an openness packet carries as evidence (its bound search
records, its reading records and the statement record) are reading units like
the full texts, delivered as exact JSON text in the reading turns and quoted
against those bytes, because on 2026-10-28 a final turn was refused at
1,284,492 characters after 17 completed reading turns: every full-text body was
already withheld, and the packet's 17 records, about 431,000 characters, had
reached no reading turn. The final turn is bounded, so that a chain ends in a
request that fits or in a refusal that names the size of each part: it carries
a compact reading record and withholds, only as far as its measured request
needs, the bodies that reading turns delivered complete and then the notes of
the earliest turns, never an excerpt or a passage. Since 0.71.0 the final turn
of a problem chain keeps the passage rule of the math chain below, under the
protocol `exactory-openness-reading-v4`, because under
`exactory-openness-reading-v3` a reviewer could extend a chain with passage
requests that delivered nothing.

A math-solver result review that binds an openness minimum, a checkpoint review
or the closure review, reads its packet in the same chain since 0.67.0, under
the protocol `exactory-openness-reading-math-v1`. On 2026-10-24 the result
review of a proof checkpoint with its openness minimum was refused with
`review_input_too_large`: the packet was 2,764,871 bytes, with 1,843,216 bytes
of captured responses in five bound searches and 377,759 bytes of four full
readings, above both route limits, and a native result review then had a single
turn. A delivery priority on the minimum, under which the route withholds the
bodies declared least decisive, was considered and not adopted: a withheld body
is a body the reviewer did not read, and a request for the withheld bodies
together repeats the capacity failure. The chain delivers every captured
response, pinned full text and bound record complete over turns of at most
120,000 new characters, and the final turn withholds only bodies that reading
turns delivered complete. A passage request in a final turn must deliver
characters, so a chain cannot continue on requests that find nothing. The
controller follows the chain from the attested first turn to the terminal turn,
verifies every turn and stores the receipts on the acceptance or closure.

External-paper verification uses the `verification` role with `dossier_id: null`
and `context: {"verification_task_id": "<bound task digest>"}`. It requires the
same verified actual context but no author strategy or research-decision gates.
The exact prepared paper and comparison evidence are bound to that task. Its
response is `{verdict, checks}`, with separate soundness, novelty and impact
checks. `bind-verdict` requires `assessment.assignment_id` and the unchanged
observed verdict body and checks. The verifier's current cohort sample and
derived prediction are permitted evidence; earlier reviewers' scores are not.

An independent assignment needs a verified actual route and version. Record
host/version, reviewer identity, model/provider/version when exposed, fork/resume
mode, configuration scope, permitted evidence/tool paths and test receipts.
Keep author-history isolation, prior-assessment isolation and identity/arm masking
separate. Context status is `verified_for_route`, `unverified` or `contaminated`.
A recognizable paper is not the same exposure as receiving its earlier score.

Test startup instructions, automatic memory, hooks and permitted tool access.
Use synthetic excluded tokens absent from the assessment prompt and a positive
control proving intended packet/evidence delivery. Absence from the answer alone
cannot prove exclusion from input. A new directory, host or session is not a
verified remedy by itself. Recheck relevant isolation controls after route/version
or configuration changes, and record later tool/cache/search exposure. Only an
assignment meeting the required context contract supplies independent approval.
Prefer another model family when configured and authorized, otherwise report
the common-family limitation.

Each material objection has a stable ID, contested inference, evidence and
resolution condition. The other assessor either accepts it as an obligation or
contests it with evidence. A fresh adjudicator, neither author nor initial
assessor, receives the harness-built objection packet and canonical prompt under
the recorded assignment policy. It returns `upheld`, `not_upheld` or `unresolved`
on that objection. An unresolved material objection prevents development; two
favorable opinions cannot erase a counterexample.

Corrections require a demonstrable misreading of supplied evidence or an omission
required by that packet's contract at the time. Adjudicate admissibility before
reassessment. Batch known errors; another correction requires a newly identified
material error, evidence and why it was not resolved earlier. New significance
evidence is a dossier revision, not a correction of the old packet. Charge every
attempt and preserve every output. Exact duplicate requests reuse findings.
Material new evidence, deduction, comparison, user intent or explicit reduced-
consequence reconsideration can justify a new decision, carrying every old
objection. Renaming a claim or adding an irrelevant citation cannot do so.
An adjudication resolves its exact original dossier and objection. A later
dossier must retain and assess new evidence on that objection; an earlier
favorable adjudication cannot override current unresolved findings.

Failed calls remain operational failures with attempt identity and cost.
`review-series` retries the same packet under the outcomes of a failed reviewer
call ([Review chains and `review-series`](research-cli.md#review-chains-and-review-series));
do not replace an unfavorable scientific answer by selecting another assessor. An ordinary replacement for a
failed initial assignment inherits its fixed slot. Replacing a failed repair
requires another explicit repair in that same slot. The superseded assignment
cannot later be invoked or supply current approval. A decision needs two distinct
logical slots as well as two distinct reviewers. If later contamination is found,
preserve the review and decisions, mark affected independence claims, repair the
route and reassess affected current findings before consuming approval. Missing
historical metadata is unknown exposure, not proof of contamination.

Before repairing a contaminated strategic review, record every actual observed
final assessment in its inherited scientific history with `value-review`,
including adverse findings. Use the unchanged observed response and its exact
assignment; recording it preserves immutable scientific history and does not
restore independent approval. If repair returns
`review_context_repair_history_unrecorded`, record the identified final response
before retrying with the current workspace revision. Corrupt or malformed raw
outputs remain explicit unresolved evidence; do not reconstruct a valid final
or obtain another answer to replace them. A genuine pending source-request turn
needs no premature final record. Carry all its actual requests into repair,
including requests first made in the last observed output.

For a contaminated strategic review, create an explicit repaired assignment with
`context.context_repair`. Supply the exact predecessor `assignment_id`, every
applicable contamination `event_ids`, a verified `probe_id` recorded after those
events, the repair `reason`, and the exact recorded event `evidence`. Use the same
dossier, phase and author boundary. This context cannot include replacement
source links or `prior_assignment_id`. The repaired assignment retains the
original slot and starts a fresh transport context. Its canonical packet keeps
the actual prior scientific inputs, adverse findings and material objections.
Previously delivered figures and PDFs are supplied again as actual attachments
with their exact artifact bindings. Previously supplied excerpts retain their
original bounds; repair does not expose additional parts of their originals.

The final observed response adds `reassessment: {assignment_id, findings}`.
Each finding identifies an inherited `review_id`, a `disposition` of `confirmed`,
`revised` or `unresolved`, its scientific `reason` and exact `evidence`. Address
every inherited final review of that phase. Changed scientific content cannot
be called confirmed. Keep inherited objections in `value.objection_findings`
and the later decision's objection dispositions; a repaired context does not
refute an old counterexample. Source-request turns may defer these final findings.
They retain every pending source obligation until native delivery resolves it.
If later exposure makes a repaired final stale before it was recorded, its exact
original prospective repair provenance still permits historical registration.
Current invocation and independent approval require coverage of all current
contamination events; historical registration does not satisfy that requirement.
An unrelated later clean probe cannot replace missing or corrupt evidence of the
bound prospective repair probe. A genuinely new exposure requires a separately
bound successor repair, preserving the earlier history and costs.

Native mathematical search uses the same observed isolation mechanism through
the `native_math` role with `dossier_id: null` and `context.native_packet`.
Its [native export and submission contract](../skills/math-solver/SEARCH.md#observed-native-review-delivery)
binds the unchanged native review schema and exact scientific evidence. Native
proof obligations, resource accounts and historical replay remain in force,
without adding strategic intent, bar or value prerequisites. A standalone
paper-review packet is not a substitute for these native subjects.

## Commands and shared state

All mutations below except `review-series` use the existing `--file`,
`--workspace`, `--expected-revision` and `--request-id` conventions. Use the
current revision for a new mutation and the original payload, revision and
identity for its replay. `review-series` takes `--workspace`,
`--assignment HEAD` and a refused `--check` only; the driver supplies the
revision and the request id of each action it executes.

| Command | Record |
| --- | --- |
| `intent` | Versioned instruction, scope, resource and delivery contract. |
| `strategy` | Versioned candidate/result dossier and exact dependencies. |
| `work-item` | Persistent obligation, disposition and execution evidence. |
| `research-lead` | Versioned discrepancy provenance and research disposition. |
| `review-route` | Actual route and versioned configuration. |
| `review-probe` | Observed invocation testing intended input delivery and context exclusions for that route. |
| `review-assignment` | Role, packet/prompt binding, identity and delivery context; an exact prior assignment can continue a pending bar source request or the series of a review in fresh parts. A packet that does not fit one input is delivered as a series of fresh-input turns when an adapter applies to its role (a problem result or adjudicator packet, a context repair, a verification or readiness packet, a native packet without an openness minimum; [Reviews in fresh parts](#reviews-in-fresh-parts)) and its route is `claude_cli_v1`, `codex_cli_v1` or `codex_cli_framed_v1` with a local input limit, a recorded 0.69.x result series continues in parts, and a staged review opens only through an explicit `staged_upgrade` of a recorded slot; `{controller_assignment_id}` plans and assigns its next task, and a child context runs one task ([Staged problem reviews](#staged-problem-reviews)). |
| `review-run` | Invoke the assigned canonical packet, retaining observed output, failure and usage. For a turn of a series in fresh parts: the turn's own call, checked under the contract of its kind. For a staged task: the owned worker's call, its committed capture and its acceptance. |
| `review-series` | The records of the actions it executes: it runs, continues, replaces, resumes and records one review chain through the same operations as the CLI, until the chain is done or needs the agent ([Review chains and `review-series`](research-cli.md#review-chains-and-review-series)). |
| `review-attempt` | Import historical invocation evidence; imported assertions alone do not verify a route. |
| `review-context` | Later exposure or context status affecting the assignment. |
| `review-adjudication` | Evidence-bound disposition of a specific objection or correction. |
| `value-review` | Independent support/consequence response bound to the assignment. |
| `research-decision` | Phase-specific action and complete evidence/objection dispositions. |
| `source-impact` | Exact new/changed-source declaration for the selected decision; affected science still needs reassessment. |

These interfaces expose delivery material and the same obligations used by
managed transition entrypoints. `review-route-assess` and
`research-decision-assess` only read. `strategy-packet` changes no revision, but
it can store a file in the artifact store while it builds the packet, for
example a projected claim file, and it refuses `--check` with
`check_unsupported`:

```sh
exactory-research strategy-packet --dossier-id DOSSIER --role ROLE --reviewer-id REVIEWER
exactory-research review-route-assess --route-id ROUTE
exactory-research research-decision-assess --boundary write
exactory-research research-decision-assess --boundary cycle --decision-id DECISION
```

Boundary values are `target`, `cycle`, `write`, `publication` and `round`. Use
actual identifiers and the role appropriate to the current delivery phase.
`status`, `next`, readiness, cycle/round admission, manuscript preparation/pinning
and publication planning consume the same current decision requirements.
Assessment reports obligations; it does not manufacture scientific approval from
nonempty text fields. Material dependency changes require affected reassessment;
unrelated metadata changes do not invalidate the entire dossier.
A successor dossier invalidates the earlier decision for new commitments,
including when the caller supplies the old decision ID explicitly. Manuscript
assignments use the exact stored publication bundle. A matching caller-supplied
digest cannot substitute different manuscript bytes or evidence.

Set up a supported route, run its probe, inspect `review-route-assess`, and only
then create independent assignments. `review-probe` uses `{"id": "probe-id",
"route_id": "route-id"}`; `review-run` uses `{"id": "attempt-id",
"assignment_id": "assignment-id"}`. Use actual unique IDs and the usual mutation
identity flags. These commands perform real provider calls; run them only within
the user's authorized resources. Load a needed credential into that process,
never into a payload or artifact. A replay of a completed request returns its
recorded result without a new call. Since 0.71.0 `review-probe`, `review-run`
and `review-output-correction` capture the reviewer's answer before they record
it: when the transport returns, the process that made the call commits one
immutable `review_call_observation` record. The capture binds the operation and
the invocation, the original request ID and the digest of the payload, the
route and the request, the reservation and the calling process, and holds the
exact observation with its artifacts; for a correction on a `codex_cli_v1`
route it also retains the native rollout of the turn, read once at capture.
The finishing write, the write that records the reviewer's answer, reads the
committed capture and is tried again after `store_busy`, `stale_revision` or
`review_task_dependency_changed`, at most 600 times within 600 seconds, and
never calls the reviewer again. Every attempt computes its change from the
current records. The run that waited exits with `store_busy`, whose
`details.cause` holds the last of those refusals, and the capture stays. A
file in the workspace is no evidence of what the
reviewer returned: no command accepts an observation file, and the harness
completes a pending invocation only from the committed capture. When the
process stopped after the capture committed, or when the finishing write
stayed refused, repeat the command with the same payload and the original
request ID: it returns the recorded receipt when one exists and otherwise
finishes from the capture without a second call. Until then the invocation is
pending: a `review-run` of the assignment under another `id` refuses with
`review_invocation_pending` and says to repeat the original command, and
`review-attempt` refuses an import under that `id`. When the process stopped
before the capture committed, the answer is lost and the outcome unknown: a
replay with the original request ID refuses with `review_invocation_pending`,
and every `review-run` of that assignment refuses in the same way. The harness
does not silently call the reviewer again. The refusals say to reconcile the
invocation: `review-run` with `{"action": "reconcile", "operation":
OPERATION, "invocation_id": ID}`, where the operation is `review.invoke` for a
run, `review.route_probe` for a probe or `review.output_correction` for a
correction and the id is the `id` of the original payload, releases the
capacity of the call once its process and its transport processes have ended,
and for a call without a capture records the unknown outcome as a `failed`
attempt, probe or correction with the error `review_invocation_interrupted`,
which ends the pending state. A call that 0.69.x started has no reservation
and no capture; its step is `review-attempt` under the attempt id, which is
the `id` of the `review-run` payload.
`review-attempt` with `{"id": "attempt-id", "assignment_id": "assignment-id",
"status": "failed", "output": null, "reason": "the process stopped during the
call", "usage": {"input_tokens": null, "output_tokens": null, "cost_usd": null,
"wall_seconds": null}}` imports an attempt under that id, marked
`origin: "imported"`, which never counts as observed transport. The import ends
the pending state. After either step a `review-run` of the assignment under a
new `id` and request ID is permitted, while the replay of the original request
ID stays refused. The turn then counts as ended without output, and
`plan_next` plans its next action under the outcomes of a failed reviewer call
([Review chains and `review-series`](research-cli.md#review-chains-and-review-series)).
An attempt imported with `review-attempt` has no error, no response and no
measured wall time: it is the outcome `unknown`, which is not eligible for the
provider schedule, so its plan stops with `review_failure_unknown`. A call
that the reconciliation ended without a capture is recorded with the error
`review_invocation_interrupted`: the outcome `execution_incomplete`, one more
call, which `review-series` executes.
A blank request ID is refused before the call (`invalid_input`).

From 0.70.0, shared store and route capacity counts only calls with a
`review_pool_membership` that have not been released. Calls started by 0.69.x
have no membership and do not count, including probes and corrections. An open
ordinary invocation of 0.69.x still blocks its own assignment until a same-ID
attempt exists; the `review-attempt` procedure above remains available for it.
An import under an owned invocation ID is refused while its termination is not
confirmed or its captured answer is not recorded; after reconciliation the
owned call has its record, so no import is needed.
Historical reconciliation with a same-ID attempt records `historical_closed`,
an unknown outcome and no termination proof. A historical call still running
during upgrade can temporarily run alongside the configured capacity.

A route pins the adapter runtime it was recorded with: the adapter's controls,
its input contract and the SHA-256 of its module, and for a Codex route also the
version and the path of the installed Codex CLI. Verification of probes,
attempts and output corrections uses that pinned runtime, so a review bound on
a route stays verifiable after a plugin update changes the adapter or a Codex
update changes the CLI. Execution requires the installed adapter runtime to
match the route's pinned runtime. A route record is stale when the runtime that
it pins is not equal to the installed runtime, as `review-run` compares the
two. `review-assignment`, `review-probe`, `review-run` and
`review-output-correction` on a stale route are refused with
`review_route_runtime_stale` before any call and before any record is written.
`review-assignment` refuses every new assignment there: a first turn, a next
turn, a replacement and the child of a staged review. The refusal means that
the plugin or the Codex CLI now installed differs from the one the route was
recorded with. It says nothing about the earlier probes, attempts and output
corrections of the route, which keep their standing. Every plan names route
records that take their commands. So `review-series` plans the steps for a head
on a stale route before it executes a command there (the [CLI
reference](research-cli.md#review-chains-and-review-series), the row of
`review_route_runtime_stale`). New reviews run on a route record with the same
route identity (adapter, model, endpoint and configuration) that pins the
installed runtime. Record such a route with a new id and probe it, or probe one
that the store already holds. An assignment on the stale route cannot run, and
its chain takes no next turn there. For a refused session turn, the replacement
runs on the new route record, and `review-series` plans it ("The renewal of the
route"). The output correction and the new chain of a stopped chain also run on
the new route record. For every other head on the stale route, the plan is the
stale-route procedure, and the handoff lists its steps in their order. For a
bar, a slate and a result, the order is this. First retire the stale route.
Then probe the new route record. Then continue the slot through a context
repair, as described below. The probe must come after the retirement. This
order also applies to an assignment without an observed output. The same
reviewer is not assigned again in its slot, so the slot continues through the
repair. For a verification, a manuscript review, a standalone review and an
adjudicator without parts, the steps assign the role again on the new route
record. Every plan and `review-assignment` read the installed runtime as
`review-run` does. While the installed runtime of a route cannot be read, for
example while
the Codex CLI is missing, `review-assignment` records a new assignment as
before, and `review-run` then refuses it with `review_runtime_missing`. Under
`record-check` the reading of an HTTPS route holds its adapter and the hash of
its transport file alone, and these two members are compared with the same two
members of the pinned runtime. A change of the host, the platform or the Python
version of an HTTPS route then shows at the command and not in the check. The
0.66.0 release changed the bytes of the three Codex transports, so every Codex
route recorded before it is stale.
The `openai_responses_v1` route pins the SHA-256 of the shared transport module
`research_harness/review_transport.py`, with the host name, the platform and
the Python version of the recording process. The 0.67.0 release changed the
bytes of that module, so every HTTPS route recorded before it is stale: record
a new route with the same model, endpoint and configuration, probe it, and
assign new reviews on it. The Claude transport and the three Codex transports
are unchanged in 0.67.0, so their routes keep their pins. The 0.85.1 release
changed the bytes of the three Codex transports again, so every Codex route
recorded before it is stale.

The subscription-backed route uses this shape:

```json
{
  "id": "codex-route-001",
  "adapter": "codex_cli_v1",
  "model": "gpt-6.1-sol",
  "endpoint": "codex://local",
  "configuration": {"max_output_tokens": 4000, "timeout_seconds": 300}
}
```

Its inspected startup contract is for Codex CLI 0.159.2 and 0.162.1, since the
0.85.1 release for Codex CLI 0.167.0, since the 0.95.0 release for Codex CLI
0.174.0 (audited 2026-12-09), and since the 0.95.2 release for Codex CLI 0.177.4
(audited 2026-12-18 against the codesign-verified OpenAI `codex` binary SHA-256
`6d04966587a2a8e4673cb93d1e2ea42c750b272b30abfa03c69e70a32012dd53`), with user
configuration and rules disabled, at the reasoning effort of the route (`effort`
in its configuration, `high` without the member). It accepts text evidence only.
The adapter checks actual recorded input and rejects uninspected startup
declarations, additional context and tool events. All three Codex CLI adapters
(`codex_cli_v1`, `codex_cli_framed_v1`, and `codex_cli_visual_v1`) share this
single audited declaration table, and earlier 0.159.2, 0.162.1, 0.167.0, and
0.174.0 rollouts remain verifiable offline. Codex CLI 0.167.0 records two startup inputs in the
rollout that 0.162.1 does not record. The first is the model's tool list, an
`additional_tools` item, and the adapter accepts it only when its digest is
the audited digest. Since 0.93.0 the comparison leaves out the model listing
in the description of `spawn_agent`. The listing is the run of lines after
`Available model overrides (optional; inherited parent model is preferred):`,
one line for each model of the provider's catalog. The provider changes these
lines when its catalog changes. They hold no context of the project or of the
user, and they are part of the provider's service configuration, which the
route state names as not audited. Every other character of the tool list stays
pinned. The evidence of a call records the digest of the list as the CLI
delivered it. Codex CLI 0.167.0 gives the model `gpt-6.2-astra` one more tool,
`send_message_to_user_async`, and another `<multi_agent_role>` text than the
earlier models. The audit of 2026-11-22 read a rollout of `gpt-6.2-astra`; the
model catalog gives `gpt-6.2-sol` the same tool and role text. In Codex CLI
0.177.4, `spawn_agent` replaced its inline model listing with a pointer to
`functions.list_agent_models` (so raw and listing-free tool digests are
identical), added deferred tool namespaces (`mcp`, `web_search`, `plugins`,
`apps`, `browser`, `computer_use`) while keeping MCP, plugins, apps, web search,
browser, and computer use disabled under the harness isolation flags, and
tightened the compact `<skills_instructions>` preamble. Two clean 5-tuples are
pinned for 0.177.4: one for `gpt-6.3-astra`, `gpt-6.2-astra`, and `gpt-6.2-sol`,
and one for `gpt-6-astra` and `gpt-6.1-sol`. Unisolated runs with user rules or
MCP servers enabled produce distinct unpinned digests and continue to fail
closed. The second is a
developer message with the review instructions, and the adapter accepts it
only when its text is exactly the instructions of the request. Other runtime
contexts remain unverified until inspected and probed. The route starts the
CLI with the shell tool, multi-agent work, plugins, apps, hooks, memories,
skill discovery, browser and computer use, web search and MCP servers
disabled, and since 0.66.0 with the five code-mode settings
`features.code_mode`, `features.code_mode_host`, `features.code_mode_only`,
`features.js_repl` and `features.js_repl_tools_only` set to false, checked on
Codex CLI 0.163.0. These settings stop code execution. They do not remove the
`exec` tool from the model's tool list: a call of it returns "code-mode host
is disabled" and runs nothing.

A tool call in the recorded rollout is the issue `tool_call:<name>` in
`context_evidence.issues` of the attempt's response, for example
`tool_call:exec`; any other item that is neither a message nor reasoning is
`unknown_or_tool_input`. Either issue leaves the attempt unverified: it is no
observed output of its assignment, and the assignment can be run again. Since
0.67.0 one case is a notice instead. When every tool call of the rollout is an
`exec` call with its own call id, and each is answered later by exactly one
recorded output that is exactly `code-mode host is disabled`, the attempt keeps
its verification and lists the calls under `context_evidence.notices`, each with
its `event_index` and the original call. Any other tool, an `exec` call with
another output, with no output, with an output before the call or with a
repeated call id, and any other unknown item keep the issues, and another issue
of the rollout still leaves the attempt unverified. The notice is decided when
the response is saved, from the rollout as recorded; an attempt saved earlier is
not rewritten, and the Codex transports and the pins of their routes are
unchanged.

The packet text of a Codex route is limited to 1,048,576 characters. A larger
request is refused by `review-run` before an invocation exists, with the error
code `review_input_too_large` and `phase: "dispatch_preflight"`, and nothing
is recorded; the CLI receives nothing. When the CLI exits with a nonzero code or at
the timeout, `execution.stderr_tail` of the attempt's response keeps the last 20
lines of its standard error, at most 4,096 UTF-8 bytes; it is empty after a zero
exit. Read it before a retry: it holds what the CLI printed, which the attempt
record did not keep before 0.66.0. `timeout_seconds` is a hard wall-time
limit, positive and at most 3,600 (600 before 0.93.0). `max_output_tokens` is
checked after generation; it is not a provider-side token reservation or a
guarantee against spending beyond that value. Binary evidence requires a
separately configured and verified supported route. The `openai_responses_v1`
adapter uses an HTTPS endpoint and an API credential; its existence does not
authorize paid calls or establish live route verification.

The reviewer of a Claude Code session is the Claude Code CLI itself, on the
owner's subscription:

```json
{
  "id": "claude-route-001",
  "adapter": "claude_cli_v1",
  "model": "claude-opus-5-5",
  "endpoint": "claude://local",
  "configuration": {"effort": "max", "max_output_tokens": 20000, "timeout_seconds": 1800}
}
```

Each invocation runs `claude -p` as its own process in an empty working
directory, in safe mode (no CLAUDE.md, skills, plugins, hooks, MCP servers or
auto memory), with no built-in tools, a system prompt replaced by the canonical
review prompt, no session persistence and no permission prompts. The packet goes
in as one stream-json user message that the CLI echoes back, and the adapter
verifies the observed stream: the session initialization reports no tools, MCP
servers, skills or commands and the configured model; the echoed input equals
the request; no tool use, tool result, hook output, compaction or second turn
appears; and the result is one successful turn. Two system events of the CLI are
notices, not issues, and stay in `context_evidence.notices`. The first is a
`ui_invalidate` render notification whose fields are exactly `type`, `subtype`,
`event` equal to `ui.render`, `uuid` and `session_id`. The second is an `api_retry`
provider-retry notice with exactly nine fields: `type`, `subtype`, `attempt`,
`max_retries`, `retry_delay_ms`, `error_status`, `error`, `uuid` and `session_id`.
Its counters are integers, its status is an integer or null, its error is one of
the CLI's categories, and its identifiers are nonempty. A retry notice is accepted
only when the stream proves one generation. That proof is one `result` event, last
in the stream, one successful turn, assistant text equal to the result text, and
valid usage counts. `result_evidence` records that result's output digest and
usage, and verification compares them with the response. A notice subtype with
an extra or missing field, the optional `no_response` payload included, is an
issue. `init`, whose content the initialization check above covers, and
`thinking_tokens`, which reports the thinking budget that the turn used, are
neither notices nor issues. Every other system subtype is an issue,
`system_event_` followed by the subtype, for example
`system_event_compact_boundary`, and a second result is an issue. A notice
never removes another issue. The response retains the original
bytes of every system event, in order, under `execution.system_events`, up to
4,096 events and 4 MiB. It records the bounds, the observed and retained counts and
bytes, a truncation flag and the digest of the list. Inspection continues over the
whole stream after retention stops. `inspect_retained_system_events` in
`research_harness.review_claude_transport` classifies the retained events again,
offline, without the CLI and without changing the recorded result. It refuses a
response without retention (`review_system_events_unavailable`) and a retention
that fails its digest or bounds (`review_system_events_invalid`). A truncated
prefix says nothing about the omitted events. `effort` is one of `low`,
`medium`, `high`, `xhigh` or `max`; `timeout_seconds` is at most 3600. The
route limit is 1,300,000 characters of input; a larger request is refused before
an invocation exists, with `review_input_too_large` and `phase:
"dispatch_preflight"`, and nothing is recorded. The recorded runtime names the
isolation flags, not the installed CLI version, which is recorded with each
invocation instead, so a CLI update does not invalidate earlier reviews. The
runtime also names the digest of the adapter module, which the route pins. After
a plugin update that changes the module, record and probe a new Claude route.
Reviews bound on earlier routes stay verifiable against their own pins. Like
the Codex route it accepts text evidence only. The API credentials of the parent
session are not passed to the reviewer process.

On the local routes the packet is labelled as JSON, a binary artifact is named
without its bytes, and a packet that carries problem evidence asks the transport
to replay the session's earlier turns without long evidence bodies, without the
packets of a scientific history and without the parts the current packet
repeats. The Codex route additionally elides re-delivered and prioritized text
bodies until the input fits the app-server limit of 1,048,576 characters. An
input that no elision fits is refused before an invocation exists, with
`review_input_too_large` and `phase: "dispatch_preflight"`, and nothing is
recorded; the visual route counts its native text and image wrappers against
the same limit.

A route can be retired: an account closes, a model is withdrawn, or the owner
forbids the route. Record `review-context` with `kind: "route_retired"` on the
slot's last observed assignment, `source: "owner"` or the actual cause, a
reason, and the owner's instruction as the evidence artifact. From then on the
route accepts no new assignment and no run (`review_route_retired`), an
assignment on it that never produced an observed output is dead and holds no
slot, and the observed outputs on it stay verified. A corrected output is an
observed output. If a later record retires its route or the route of its
correction, the assignment keeps the corrected output. The slot continues
through the context-repair path: probe another route after the retirement, then
assign
the same role with `context.context_repair` naming the retirement event, its
evidence and the probe. The repair packet carries the cause under
`context_repair.cause`, so the replacement reviewer reads why it reassesses.

`source-impact` has exactly `id`, `decision_id` and `source_impact`. An empty
source delta uses this payload shape:

```json
{
  "id": "source-impact-001",
  "decision_id": "decision-001",
  "source_impact": {
    "sources": [],
    "aspects": {
      "nearest_work": "unchanged",
      "scope": "unchanged",
      "transfer": "unchanged",
      "bar": "unchanged"
    }
  }
}
```

For a nonempty delta, `sources` has exactly one object per actual changed source:
`source_id` (stored source ID), `impact` (`unrelated`, `material` or `unresolved`),
`reason` (scientific explanation), and `evidence` (actual supported evidence
references). Each of the four `aspects` accepts `unchanged`, `material` or
`unresolved`. The declaration must cover the exact current delta. Material or
unresolved impact refuses consumption of old approval and requires an affected
dossier/assessment refresh; it cannot be cleared by assigning another native
objective ID. Use the same structure for a target commitment's source impact.

Old round commands adapt this same decision. Continue means investigate or pivot
with a next tranche; stop separately records branch closure, supported manuscript
preparation or authorized delivery. `round-review` records/displays the same
assessment, not a second approval, and `round-assess` retains the round's factual
result. Preserve the old seven continue assurances: consequence, demand, prior
work, adequacy/resources, distinctness, inheritance and Grand Challenge relation.
The old stop/demand assurances remain evidence-based closure and alternative
comparison, including rejection of unsupported infeasibility claims.

For a managed canonical decision, `round`, `round-review` and `round-admit` accept the
compact adapter payload `{"id": "round-record-id", "research_decision_id":
"decision-id", "reason": "Evidence-based reason for this operation."}`. Its
approval comes from the referenced canonical decision and original findings.
Historical full round records remain readable, and unmanaged/native workflows
retain their own contracts.

`round-assess` also requires the factual `outcome` (`answered`, `failed`,
`exhausted` or `unresolved`), `cycle_ids` and actual `evidence`. It binds assessed
cycles in the original tranche. A prospective approval and a generic reason
cannot establish a factual result. Recording a failed outcome requires no new
strategic approval; a successor dossier can cite the retained factual assessment.

Contribution analysis can record `refresh.status` as `current` with a reason,
evidence and the scientific questions checked when existing verified findings
still answer those questions. That permits an empty new investigation or reuse
of its original captured responses; `refresh_required` names the work still
needed. Bind each `reviewer_changes[].work_item_id` and each adopted
`steps[].work_item_id` to the exact stable work record. A scientifically justified
pivot may cite `inherited_failures` instead of inventing positive `builds_on`
claims. When current investigation shows no supported next step and no adopted
request is left without a step, preserve that reason and an empty `steps` list;
do not manufacture follow-up work to close the branch. Managed reviewer-change
coverage includes soundness, presentation and contribution requests, each with
its own work-item classification. Keep actual source-reading and measured-bundle
requirements current.

## Migration and limits

Continue existing studies with their evidence and results. A study may retain
Version 6 without constitution revalidation and keep its configuration,
foundation and synthesis reports byte-identical. A research study may adopt
Version 7 explicitly; adoption alone changes no claim. Verification workspaces
retain Version 6; their Version 7 adoption is out of scope for this release.

Claim currency follows objective, scope, assumptions, plan, executions, exact
supporting evidence and its source records, inheritance, validations, strategy
failures and authorizations. Full dependency maps remain available for audit.
Unrelated global preparation, configuration, constitution, foundation inventory
and synthesis changes leave the claim current. Declare relevant source changes
through `source-impact`; changed decisive evidence requires affected assessment.
Validate historical digests against recorded inputs before comparing their claim
projections. Reconstruct every missing historical field from retained evidence
and verify the original digest. Managed per-record history supplies the original
revision's inputs; `claim_reassessment_required` names any record whose inputs
cannot be recovered or authenticated. The
[workflow upgrade procedure](research-workflow.md#studies-in-progress) describes
the compatibility mechanics.

Apply new direction and Q1 obligations at the next relevant commitment. Recorded
decisions and approved tranches keep their historical standing. Stores that never
recorded strategic assessment can remain `legacy_unassessed` until that next
commitment. Reconcile pending executions once under their frozen authority.
Preserve completed manuscripts and receipts and repeat scientific work only when
required validation needs it.

A review attempt on a Claude route pinned to the adapter of 0.60.0 through 0.63.0
can authenticate with `input_verified: false`. Its issue list must be exactly
`["system_event_ui_invalidate"]`, and every other provenance and context check
must hold. This keeps the attempts that a local repair of those releases bound
with that issue. It applies in any objective with the same pinned adapter and
evidence shape. The rule applies to attempts only; a failed probe stays unverified. Those streams were not retained,
so the rule states nothing about their event fields. A draft adapter, the current
adapter, a different issue list and a malformed UI event under the current adapter
cannot use it. A review recorded on any earlier route, including a route pinned to
a local draft adapter, verifies against that route's own pin.

This workflow preserves scientific support, source provenance and user authority.
It does not guarantee an important discovery. Report software correctness,
operational usefulness and scientific efficacy separately. Higher manuscript
scores or fewer written papers alone do not establish more scientific knowledge.

## Problem result evidence in parts

A result review of a problem record receives the whole current problem
evidence in its packet, and the post gate checks that the reviewer's actual
request delivered it. On 2026-10-31 the first result assignment of the
unknotting record failed in 0.017 s with `review_input_too_large`, and the CLI
received nothing. Its packet measured 4,731,060 characters as canonical JSON,
against the input limit of 1,300,000 characters of the Claude route. The
`evidence` bodies, which the reductions withhold, were 2,423,099 characters in
14 bodies. The `problem_evidence`, which no reduction touches, was 2,196,840:
`passages` 1,085,104 (333 inline passages of 23 readings, 15 per reading; the
15 passages of one reading alone 272,258), `assessment_evidence` 366,613,
`readings` 363,234, `openness_searches` 313,287, and the frame (claim,
openness, value, assessment, attempt, results, citations and delivery) about
68,400. The bars and own bars added 105,450. The KMP record is behind it: its
`describe_evidence` gave 876,908 characters before its openness finding
(passages 314,320), and the 29 searches that its openness minimum binds have
1,462,365 characters, so its `openness_searches` alone will exceed the limit
once the finding is recorded; the largest search with its source records has
239,152 characters. Its `computations` was not measured. From the record sizes
it is estimated at about 400,000 characters, because the value cites one
execution four times and each citation lists the admission, the execution and
the 93,640-character cycle assessment.

A shorter projection of the large keys cannot make the packet fit. `passages`
and `readings` together are 1,448,338 characters, above the limit before the
frame, the bars and the history are added, and each is the inspected text or
the reading record that the coverage check is about. The inspected spans
barely overlap: their text is 1,016,870 characters and their union per version
1,016,769, so removing overlap saves nothing. Of `assessment_evidence`, 279,665
characters repeat the six `literature_search` records that `openness_searches`
carries; removing them saves part of one turn. A projection also changes the
expected value of every projected record, so every recorded result review then
needs a rule for its earlier projection, and a compact search record loses the
disposition of every found work that `openness_searches` promises.

The reductions withhold evidence bodies and replayed history, and none of them
reduces `problem_evidence`. The modules that fit and send a request are pinned
by every route's runtime, so a new reduction step or a higher limit makes every
recorded route stale and needs a new probe of each. The planner therefore
works at assignment time and outside those modules. It builds the request that
the transport sends, measures it with the route adapter's own `packet_text`,
and freezes in each turn's packet what that turn delivers. A part packet is an
ordinary saved packet, its request is built and authenticated by the unchanged
transport, and, while a session is not a series, a packet that fits is built
as before, byte for byte. A part turn delivers at most 800,000 characters of
items and owned bodies, inside the input that the longest verified turns of
the openness reading chain used, about 650,000 tokens. On the unknotting
record's openness chain, 34 Opus runs on a 3,600-second route took 394 to
1,090 seconds each; wall time followed the output tokens (correlation 0.93),
not the input tokens (-0.02). The 2026-10-28 evidence above, a
956,141-character reading turn stopped at the 600-second limit, concerns the
Codex routes. The notes of a part turn have at most 60,000 characters, where a
reading turn of the openness chain has 20,000 for 120,000 new characters.

The coverage of a review of a series counts an item of the current evidence
when an equal item reached the reviewer under the same index in the
authenticated actual request of a valid turn of the same series, a reading
range when the inline passages of those requests cover it, and an owned
artifact when one of them attached its complete bytes; the final turn's
receipt must name exactly those turns. The citations of the review are
checked against the same counted turns, together with the completed earlier
series of the slot that the 0.69.19 rule admits; the coverage of the current
evidence counts the current series alone. This guarantees that the reviewer
received the current value of every item in an authenticated turn of the same
session. It does not guarantee what the model call that wrote the review held.
That call holds the items of the earlier turns only through the reviewer's
own notes, its verified excerpts and the earlier packets that the replayed
history still holds. This is the standard of the openness reading chain, whose
chain check counts a unit delivered complete in an observed reading turn, and
it applies only to a session that is a series. A session becomes a series when
a first packet does not fit one input; a changed evidence digest or a refresh
is measured again, and the session stays in parts only when the complete
request does not fit. A session that
is not a series delivers the whole evidence in one request, as before.

This delivery served a first result request that did not fit one input, or
whose fitted request would withhold an evidence body, and it still serves a
session that is already a series. 0.70.0 staged such a request when it was
assigned, and 0.71.0 returned it to this delivery: a staged review has no
passing quality measurement, so its result cannot post, while a series
completes (owner decision 2, task D1-1, of
`misc/harness-improvement/20261101173008-release-0-71-0-remaining-records` in
the exactory repository). Since 0.72.0 a new oversized request of a result
review, a focused adjudication or a context repair is delivered as a series
of fresh-input turns under `exactory-review-parts-v2` (the next section), and
only a recorded series continues under this protocol. A session that an
explicit upgrade moves is a staged review, described after that. A context
repair of a part series keeps its part turns as intermediate outputs in the
scientific history. Repeated records inside a series, for example the search
records that both `openness_searches` and `assessment_evidence` carry, are
still delivered under each index.

## Reviews in fresh parts

The part delivery above kept the reviewer's session: every turn replayed the
conversation of the earlier turns, and the final turn carried every
objection's evidence at once. Measured on 2026-11-03 on copies of the record
stores, on the code of 0.71.3: in series 4 of the random cokernel record the
replayed history of turns 1 to 8 was 385,563 to 545,411 characters, and in
series 4 of the quantum codes record 402,278 to 514,046; the current packet of
such a turn was 700,000 to 1,070,000 characters; the final turn of slot A of
the quantum codes record carried 904,820 characters, of which
`material_objections` 502,196 in 14 objections, and that of the random
cokernel record 773,411, of which `material_objections` 399,885. A focused
adjudication was never delivered in parts, so six adjudications, four in the
Sidorenko record and two in the quantum codes record, were refused with
`review_input_too_large` and left their objections without a disposition on
the ordinary `review-run` path (an explicit `staged_upgrade` remained
available). The measured high-effort turns approached or exceeded the output
cap: part turns of the unknotting
record returned 102,927 to 123,721 output tokens against a cap of 128,000, and
the bar repairs of the KMP and unknotting records ended over the cap at
187,401 to 217,901 tokens (`review_incomplete`). The replayed history and the objection evidence took
most of a turn's input, not the problem evidence frame, and a turn has to be
sized against the output cap as well as the input limit.

Since 0.72.0 an oversized review enters `exactory-review-parts-v2` when its
role and packet have an applicable adapter and its route is `claude_cli_v1`,
`codex_cli_v1` or `codex_cli_framed_v1` with a local input limit. The
[CLI reference](research-cli.md#reviews-in-fresh-parts) states the entry
conditions and the exceptions. The decisions:

- Every turn is a fresh input. Its request carries no replayed conversation.
  What a later turn needs from the earlier turns travels inside its packet as
  records that the harness builds from the authenticated outputs of those
  turns, never from a caller's payload.
- The reviewer reads the originals in chunks and keeps the critical statements
  verbatim. A unit is one splittable packet entry with its attached artifact
  contents, and a card is the structured record that the reviewer returns for
  it. A read turn returns one card per unit; the harness verifies every
  statement of a card against the text that the turn delivered and carries
  only the verified ones, each with its location. The combine turn works over
  the cards and names the joint questions and the exact originals to read;
  the check turn reads those originals; the final turn carries every card,
  combination and finding and can request any original again. This is the
  direction the owner approved on 2026-10-31.
- Sizes come from the route and from the series' own observed outputs, never
  from a fixed claim count, card count or character-to-token ratio. The read
  allowance follows the output tokens of earlier read turns. The planner
  budgets the carried state against the measured final frame and checks each
  proposed turn before it records the assignment. A series can be refused at
  entry or during continuation, with a typed code, when the remaining material
  or state no longer fits.
- One engine serves every role through adapters: the problem result review,
  the focused adjudication, the context repairs, the study verification and
  readiness reviews and the native mathematics review. Each adapter declares
  its splittable collections, its targets, its series key and the citations
  of a unit; the role's own validator judges the final.
- The inventory is append-only, so an objection whose evidence the other
  slot's final adds while a series runs becomes a late unit instead of a
  restart; a changed or removed unit ends the series.
- A slot reviewed in fresh parts can post. Posting through a 0.69.x series was
  never gated by a quality measurement, and parts v2 adds checks to what that
  series did. The quality of a parts v2 review against a single-input review
  on the same evidence is not measured: the tooling (synthetic records with
  planted defects, a runner that forces parts on fitting evidence, a scorer)
  is in the release record, its dry run of 36 paired cases planned 180 parts
  turns without a model call, and the paid run waits for the owner's budget
  (276 calls under the assumption of five parts turns per case, one turn for
  each ordinary review and repeat, and one route probe per case; the actual
  count depends on continuations and failures). Equal review quality stays an
  expectation. The paid run measures regressions on these synthetic fixtures;
  its automatic scores need blinded human assessment of the reasoning and do
  not establish general quality equivalence.

Recorded 0.69.x series continue under their protocol while their reduced
continuations fit; since 0.73.0, when the v1 planner still refuses with
`review_input_too_large`, `review-assignment` starts a parts v2 successor in
the same slot ([Problem evidence in parts](research-cli.md#problem-evidence-in-parts)).
Frozen 0.70.0 staged epochs continue under their frozen contracts, and an
explicit `staged_upgrade` still enters staged v2. The eleven modules that a
route pins by their bytes are unchanged. The design, its independent review
and the measurements are recorded in
`misc/harness-improvement/20261103013817-release-0-72-0-oversized-reviews-in-fresh-parts`
of the exactory repository.

## Staged problem reviews

A problem result review or a focused adjudication can be performed in stages.
0.70.0 staged every such review whose request did not fit one input of a
local route, or whose fitted request would withhold an evidence body, when it
was assigned; since 0.71.0 a staged review starts only through an explicit
`staged_upgrade` of a recorded slot, the slots that 0.70.0 staged continue,
and an oversized result request is delivered in parts. The design, its reviews
and the owner's direction are recorded in
`misc/harness-improvement/20261031190348-part-delivery-quality-equivalence` of
the exactory repository, and the
[CLI reference](research-cli.md#staged-problem-reviews) states the commands,
the records and the codes. This section states the contract that the
reviewer's delivery and the harness's checks keep.

One frozen epoch, fresh inputs. The review is one epoch: a frozen record of
the subject, the evidence currency, the slot, the reviewer, the route, the
author and the budgets, with a manifest that names every source (each frame
field, item and artifact body as text, with its length and the SHA-256 of its
bytes), every occurrence of the evidence lists with the bodies it owns, every
claim of the frame with the context it needs, and the inherited material
objections. The work is tasks: frame, read, combine, original check,
integrate, answer and final. Each task is one call with an empty history. What
earlier tasks established reaches a task only as records in its packet, which
the harness built from accepted outputs: the compact cards, the receipts and
the findings. The reviewer compresses the sources, not the author: a card
states what one original establishes, under which conditions, with the
decisive statements quoted character for character, and the harness binds
every quotation to its span in the source or gives the record that carries it
no credit. The originals are read again at an original check and can be
requested again at integration and at the final, so a summary never replaces
a reading that a question needs. The reviewer texts of every task type were
written for this release and are the constants of
`research_harness/review_staged_prompts.py`.

The harness plans, the operator runs. The harness freezes the frame tasks
when it records the controller and plans every later task from the accepted
outputs: it partitions the originals by claims and by spans so that each task
fits the route's input limit, its output budget and its running time, places
the compact cards together when they fit and otherwise in blocks that meet
pairwise, plans one original check per selected combination, the rereads that
a task requests, the integration, the final and, when the final does not fit,
the answer pages. The operator follows `next`: a planning command that
assigns the next task, the run of that task, and at the end the recording of
the review. No step asks the operator to build a task, and no step repeats a
call whose outcome the record already holds.

Scale that the task contracts cannot carry. The contracts of this release
require one full card to judge every claim of the epoch and later tasks to
carry every claim id and context root. Before the epoch of an upgrade is
frozen, the harness measures that envelope against the route's input limit
and the smallest such card against the output allowance (`max_output_tokens`
minus the planner's margin). An upgrade of a slot that cannot fit is refused
with `review_staged_scale_unsupported`, and nothing is written; the slot keeps
its delivery, a result slot in parts and a focused adjudication or a context
repair with its ordinary packet. The details of the refusal carry `claims`,
`occurrences`, `envelope_characters`, `input_limit`, `card_output_tokens` and
`output_allowance`, so the operator can see which bound was exceeded and by how
much. The measured shape that met this limit, 15,389 frame leaves and 106
occurrences of one record, is in the
[0.70.0 release note](releases/0.70.0.md#known-limits); the design for that
scale is section 19 of the design record and is planned for a later release.

Raw observations and effective results. The harness keeps two interfaces
apart. The raw observation of a task is the exact object that the call
returned, with the digests of its request, response and output and its
instrumented provenance; authentication, refusal classification and output
correction read it and nothing else. The effective result of the review is the
scientific object assembled from the accepted tasks: the review that an
ordinary staged final returned beside its staged records, or the pages and the
terminal of a paged final assembled under their composition root. Recording,
the independence check, coverage, objection processing, context repair and the
export read the effective result. `value-review` and `review-adjudication`
record it exactly and write its binding on the record (`effective_binding`:
the kind, the effective output digest, the composition version and root, the
selected observations root, the completion root, the terminal attempt and its
raw output digest), so a later check can tell whether the effective result
still selects the same accepted work. An ordinary review is the identity
case: its raw output is its effective result.

The composition root. When the final does not fit one input, the text fields
of the review are written in answer pages and its scalar choices in one
terminal task. Each page owns exact fields or string ranges: one owner per
field, lists by frozen ordinals and stable keys, string segments joined in
order without added characters, empty lists explicit, no overlapping or missing
range, and a revision names the exact page it replaces. The composition root is
the digest of the ordered page set together with the epoch, the role, the
subject, the currency, the slot, the schema, the ownership plan, the selected
observations root, the integration root and the findings. The terminal
authorizes that root and chooses only the scalar values that the completed
record permits: the value status, the five assurance statuses and the rubric
grades of a result review, or the disposition and the correction admissibility
of an adjudication. The effective result is assembled from the pages and the
authorized choices. A page or a terminal is never read as the review on its
own, and a correction of a raw page invalidates the root and needs a new
authorization. A page's grounds are checked against what its task received:
a quotation lies inside the delivered spans and matches the source, and a
record ground is the exact accepted, resolved record that the packet carried.
When a final task returned a complete review that the route could not carry
whole, the pages are planned from that observed output, and each page copies
its owned fragments; the planner synthesizes no scientific text.

Coverage across the task graph. The post gate's result coverage check reads
the accepted task graph of the epoch: the actual packet of every accepted
task, authenticated against its frozen request and its committed capture. The
completion check must be complete, and the frozen packet must carry the
current evidence digest. The completion report (`exactory-review-completion-v2`)
states each kind of missing work once: the exact count of its rows, the digest
of the exact sorted set and at most 20 examples. Completeness is decided from
the exact set, which `iter_completion_issues` reads row by row, never from the
examples. An entry of a material objection that no accepted observation has
delivered yet is `review_objection_evidence_pending`; an entry delivered with
the wrong digest is `review_objection_evidence_invalid`. Every frame field,
item and owned body must have reached a task as exact text, and the check
records that coverage per source.
The guarantee is this: every item of the current evidence reached the reviewer
in an authenticated task of the epoch; every claim of the frame was judged
against every unit in a cell with a grounded reason or an explicit unresolved
status; every selected combination was checked against its originals; every
condition and conclusion of a full card was accounted for at integration,
each resolved from its own grounds and dependencies; a condition the reviewer
marked unsatisfied blocks every assurance that depends on it; every claim,
condition and unresolved item that a frame task returned entered the claim
graph and was answered; and the final's choices agree with that record. The
limit is this: the checks establish shape, identity, delivery and quotation,
not scientific truth. Whether a staged review finds what a single-input review
finds is the subject of the measurement below.

Joint and segmented scope. Every cell and every combination states the scope
in which it was judged. `joint_original` means that the whole unit, every
owned body, the claim and its context were in one input together.
`segmented_original` means a reconciliation over segments read in separate
tasks; it never counts as joint presence. `joint_card` means that the compact
cards were in one input together, and `segmented_card` a reconciliation over
card segments, used for a pair of cards that fit alone but not together.
`unresolved` means that no input could hold the scope the judgment needs. A
reviewer makes no statement about the whole of a source it saw in part; the
question goes to `unresolved` with the segment or the unit that must settle
it. The record therefore says, for every judgment, what the reviewer had in
front of it. When a reviewer finds that a claim needs a span it did not have,
the harness records a new version of that claim's context, plans the work
again under the current version, and keeps the superseded task in the record
as history; a judgment made under an older context does not stand for the
current one.

Completion without dead ends. A staged review ends in one of two outcomes, and
the harness names the next step in every state between. The complete outcome
is the effective result. The incomplete outcome, `assessment_incomplete`, is a
distinct record: it occupies the slot, names the unresolved scope (each entry
with its claims, units or decision, its cause, the decisions it blocks, the
tasks that tried it, the scope of the last attempt, and the research or
recovery work that would finish it), keeps the earlier adverse findings in
force, and states no status, grade or disposition. It is not a negative
review, and the gate does not ask for an unrelated second reviewer in its
place. It has two origins. A reviewer returns it when a required assessment
cannot be completed from the evidence that reached the epoch and no rereading
within the bound of two rereads of an unchanged question can complete it. The
harness records it when the execution is exhausted: two attempts per task,
one identical retry after a refused output and then a smaller task, a bounded
number of subdivisions, calls and reread rounds, a day of elapsed time, an
unknown outcome of a worker that died before its capture, a binary original
that the route cannot deliver, or a frame that no call can carry. One
reviewer call runs at a time by default, counted together with the ordinary
reviewer calls, probes and corrections of the store; a worker has at most 600
seconds to bind its process identity to its reservation, and a handshake that
does not
complete leaves the reservation to be reconciled
(`review_worker_reconciliation_required`), never a lost call; a worker's
capture is the committed observation; an acceptance resumes after an
interruption without a second call; and no result is ever reconstructed from a
file. `next` lists the
exact command for executable work and the research that addresses
incompleteness, and never a repeat of an exhausted call. A new assessment of
the slot is an authorized successor epoch, which installs a pending slot
before any call, inherits the adverse findings of the earlier epoch, and is
bounded to two epochs for one evidence currency, so an earlier favorable
review cannot keep the slot ready and an exhausted scope cannot be retried
without new evidence.

What is measured and what is projected. Measured on frozen copies of the two
records (serialized planner counts, not request lengths): 401 occurrences and
2,357,491 characters of items and bodies for the unknotting record at revision
854; 169 occurrences and 4,412,891 characters with bodies counted once for the
KMP record at revision 745, whose largest unit is 921,500 characters; ten
reported Opus max part turns lasted 689.8 to 1,099.6 seconds, 885.5 on
average. Projected under stated assumptions (twenty claims per occurrence,
500,000 characters of originals per read task, 40,000 output characters and
600-character compact cards): 18 to 56 calls per slot for the unknotting
record and 17 to 29 for the KMP record, 7.63 serial hours for an unknotting
slot at the Opus max mean and 2.71 hours with four concurrent calls. None of
these projections was run. The sizing profiles of this release are bootstrap
estimates that the observed usage of each route refines; they carry the
calibration version `unqualified-planning-v1` and qualify nothing. The
measurement that would establish equal quality (a paired comparison of the
same reviewer on evidence that fits one input, once as one input and once
forced into stages; option A for calibration, then option C with 150 held-out
fixtures, where a staged incomplete outcome counts as a regression when the
single-input review reaches a correct required assessment) has not run. Until
it passes for a configuration, no equal-quality claim is made, and the staged
mode decides no posting (`review_quality_measurement_pending`). The
full-history validation of the store on every authoritative read is unchanged,
measured at 2.041 seconds for the unknotting copy and 1.707 for the KMP copy,
so no history-independent command latency is claimed.

## Openness reading chains v5

A problem binds one search per formulation, and every material search stays
bound, so a record that records its searches again adds a full copy of each.
Measured on 2026-11-03 on the bunkbed record (plugin 0.71.7): the openness
minimum bound 15 search records, three generations for each of five
formulations, with 4,301,964 characters of canonical JSON but only two
distinct `dispositions` lists (ten records shared one list of 339 judgments,
five shared one list of 271). The reading chain delivered each record whole,
so about 36 of its about 45 turns read repeated text. In another chain of the
same record the export bound `native_reviews`; the selected representations of
all twelve source versions were then protected in the final turn, and turn 19
was refused with `review_input_too_large` at a mandatory floor of 1,303,063
characters against a limit of 1,300,000. The protected floor was already
about 1.08 million characters at turn 1.

Since 0.72.1 new problem chains use `exactory-openness-reading-v5`. The
decisions:

- Repeated search fields travel once. The exact canonical values of
  `dispositions`, `queries`, `responses` and `scope` that two or more bound
  records share travel as shared bodies, and each record travels as a residual
  that names them. The harness gives a search credit only when the
  authenticated turns of the chain delivered its residual and every part of
  every shared body it uses, and the exact original bytes and digest rebuild.
  Every bound search keeps its digest in the minimum and the finding, and the
  openness audit still visits each of them.
- Supersession of older searches was rejected: it changes which evidence is
  material, and it leaves one copy per formulation. A shared screening record
  was rejected because it changes stored records. Deduplication of parts by
  hash was rejected because a differing field shifts the later part
  boundaries.
- A selected source text that earlier turns of the same chain delivered
  completely counts as delivered for the final turn, because those turns are
  requests of the same review. Required proof bytes, screening evidence and
  every other protected role keep their final-input rule, and validation
  derives the coverage again from the actual requests.
- Each assignment reports the final-input headroom before the call, so a
  chain that will not fit is visible at its start. Only a sound floor above
  the limit is refused.
- A chain that an earlier release started continues under its own protocol,
  and result reviews receive the complete original search rows as before.
