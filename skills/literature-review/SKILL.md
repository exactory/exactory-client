---
name: literature-review
description: Use when a research question needs literature search, source reading, citation expansion or source-grounded synthesis at any stage.
---

# Literature review and synthesis

Read the [research constitution](../../RESEARCH_CONSTITUTION.md) and execute the
[managed research workflow](../../docs/research-workflow.md). It contains the
actual acquisition, reading, synthesis, gate, and continuation commands; the
[CLI reference](../../docs/research-cli.md) gives complete payload shapes.
Start with `exactory research status --summary` and `next --summary`, and retain the current profile,
complete objective or exact target, original source versions, and resource limits.

## State the tool call

Use this tool at any stage. Before work, state the question and scope, how many
distinct works to survey, how many to read at abstract depth only and how many
to read in full. Also state hits per query, source providers, expansion direction
and levels, required units and resource allowance. Explain the selection and
stopping rule. Record the effective amounts, actual completed counts, captured
coverage, gaps, stopping reason and cost. The caller can revise depth within its
authorized budget; a research default change uses `depth` with a reason and
consuming calls accept applicable overrides.

The [tool catalog](../../docs/research-tools.md) gives the shared contracts.
Preparation policies supply presets. Research `read-batch` calls keep
`depth: "abstract"` and put loop, round-loop and search-hit amount overrides
in `depth_values`; the saved batch records `effective_depth`.
Tool records grant no approval; a claim's
fixed minimum and independent assessment determine sufficiency. Managed
`status` marks preparation `advisory: true` and `next` names the current
milestone's missing condition. A verification raises only its hits per query,
its search readings and its core full texts, through a depth plan with
`profile: verification`, a reason and a stopping criterion, and never below
their defaults.

## Search, read and expand

Population work can supply candidates whenever useful. Select one to five
exact root families when establishing a literature scope; a dependent direction
claim requires them read in full with their complete bibliographies. Choose the few papers that the
claims actually rest on. Under `lineage-v1` and `sampled-v1` the foundation
rests on three kinds of sources, and the references of a full-read paper are
inventoried for identity without owing an abstract reading.

- The lineage is the line of results this research continues. Name each entry
  with `require-fulltext` under purpose `lineage`, give it the claim or entry it
  serves in `depends_on`, and read it in full.
- The classics are the foundational papers that line rests on, named the same
  way under purpose `classic`. Every lineage and classic entry is cited in the
  pinned manuscript bibliography (`lineage_citation_missing` at the manuscript
  gate).
- The recent work is read at abstract depth by the bounded loop below. A paper
  that a claim comes to rest on leaves the loop through `require-fulltext`:
  purpose `contradiction` for a source that opposes a claim, and purpose `core`
  for a verification's decisive papers, at most ten of them
  (`core_limit_reached` beyond that).

Under `exhaustive-v1` and `screened-v1` the references of a full-read paper are
Tier 3 and owe an abstract reading, until you select one with `require-fulltext`
for a consequential claim, novelty, innovation, or validity dependency; a
selected reference is Tier 2 wherever it appears, read in full with its complete
bibliography, and its own references become Tier 3. Under `screened-v1`, Tier 3
families are screened by family with their citation context before reading;
promoted, doctrine and pending families are read at abstract depth, excluded
families are sampled and audited, and `require-fulltext` families and unresolved
references keep their obligations whatever the screen says.

Use `exactory research query --list-providers` to check live search support.
Acquire a work by provider and exact identifier. To import a locally saved
full text, use the same work identity and the real acquisition history.
For example, replace the placeholders with the saved file's provenance.

```sh
exactory research acquire --provider arxiv --identifier 2301.00001 --request-id acquire-001
exactory research import-fulltext --identifier arxiv:2301.00001 --file original.pdf \
  --saved-by WHO --obtained-from URL --obtained-at RFC3339 --statement "HOW_THE_FILE_WAS_OBTAINED" \
  --request-id import-001
```

The Rust CLI has no generic provider-response import, resumable full-text
job or main-capture selector. Retain original responses, including partial
publisher excerpts, and mark gaps in coverage. Resolve ambiguous identities
against the evidence for each occurrence. Keep conflicting provider
assertions and the original versions.

Inspect the required text, proofs, equations, figures, tables, appendices,
bibliography and supplements. Check extraction quality against the original.
Use `exactory research read` or `exactory research read-batch` with the exact
work, version, inspected locations and source-grounded notes. A download or
a partial extraction alone earns no full reading credit.

The five-purpose preparation preset covers `direct`, `originals`, `theory`, `adjacent`,
and `recent`. Choose the purposes the question needs, retaining original
queries, every captured response, bounded or complete coverage, versions,
dates, scope, judgments, and gaps. Judge every found work with a disposition
(relevant, contradictory, potentially relevant, out of scope, duplicate,
unresolved) and a reason; a later search for the same purpose carries its
contradictory and unresolved findings forward or resolves them by name. A
judgment is reassessed when its scope, the content of the works it rests on, or
the citation frontier changes, not when an unrelated reference gains a version.
Retain a captured empty result when a search finds nothing. Distinguish earlier original results from later validation,
improvement, or use; a later paper is not evidence that its content existed earlier.
Under the bounded presets, research uses the call's effective hit count
(default 10). Save requested, returned and inspected counts per query, captured
page positions, provider and request ordering, and completeness evidence.
`complete` requires enumeration evidence, `top_k` ordering evidence, and
`bounded_unordered` describes inspection without that ordering. Author labels
supply neither. Bounded inspection leaves results beyond it unknown; parser or
capture errors remain integrity gaps for research. Verification keeps every recorded enumeration
pending item and its `search_pending` obligation, including under the current
coverage schema. Legacy captures retain established
coverage and use `unspecified` only when ambiguous. See the
[coverage contract](../../docs/research-tools.md#search-coverage).

A search may state a provisional `question` before roots exist, retaining
`scope_digest: null` and `provisional: true`. It appears in status and
remains exploratory. A later scoped search can reuse those captured responses
through a recorded binding. Claim minimums count searches bound to current scope.
Under `sampled-v1`, the five purposes remain optional; verification uses
targeted searches and its existing fixed amounts.

In a development round, inspect what the next scientific decision needs from the
four consequence purposes: `downstream` (whose bottleneck remains), `next_step`
(whether the result is already known), `exemplars` (how related work advanced),
and `changes` (what evidence changed). Refresh affected purposes when the admitted
question, scope or sources require it, and reuse verified sources and findings
that still answer them. Do not produce new searches solely to obtain another
receipt. Retain actual captured queries, decisive passages and reading evidence.
A scooped or contradicted goal returns to the canonical research decision with
its original evidence retained.

When an exemplar is scientifically needed, read its primary source in full and
analyze the transferable mechanism as an innovation case. State the effective candidate and case amounts and preserve each section's
recorded counts. A new amount changes the call's depth; it grants no claim approval.
Refresh affected rationale, context, innovation and dependent judgments with
explicit carried findings. The [decision lifecycle](../../docs/research-decisions.md)
keeps those source judgments distinct from independent support/value approval.

### The five-purpose loop (lineage-v1)

Combine the five captured searches with two more sources. Query stored
works with `exactory research population-query --terms TERM --limit 50`.
Choose terms from the objective and parent paper. Follow each non-null
`next_cursor` with `--cursor` on the same query. Also inspect papers that cite
the parent within the window. Preserve the provider's exact query, date
filter, responses and any gaps. Keep external captures distinct from
queries observed by the harness.

Read each selected abstract. Use `exactory research example read-batch`
to prepare `exactory research read-batch --file notes.json --request-id loop-read-001`.
Retain the purposes, disposition and source (search, population, citing or
author). A purpose is covered when a relevant or contradictory reading
answers it or two distinct captured queries returned no relevant hit.
For uncovered purposes, capture a new query and read up to 20 more abstracts.
Stop when all purposes are covered, a round adds no relevant or contradictory
paper for an uncovered purpose, or the effective limit is reached (default
100 for a study and 40 for a development round).

Record all five outcomes, queries, limits, stopping reason and remaining
gaps in the synthesis notes. Revisit them after new readings or searches.
The Rust CLI has no reader batch export or loop closure command. Keep any
required formal closure pending. Use `exactory research require-fulltext`
for papers that support a claim.

## Synthesis notes and direction evidence

Record challenges ahead with `grand-challenge`: ultimate and nearer goals,
advance criteria and full-read source evidence. Retain the current record until
evidence changes the direction. Read field lineage, reviews, open problems and
posted Grand Challenges as source material when useful.

Ai-science's direction minimum requires a scoped valid `direct` search with
explicit bounded or complete coverage, accounted dispositions and resolved
integrity gaps; full readings of every relevant or contradictory hit and root;
selected standards with valid own sources and resolved applicability; and a
current Grand Challenge record. A deferral leaves a decisive reading missing.
The complete preparation report remains advisory.

Use the [direction decision contract](../../docs/research-decisions.md#before-target-commitment)
when the orchestration commits a direction. Two assessors establish the Q1 bar
before receiving the slate. Recording a version-2 investigate/pivot decision and
committing a target require the minimum and source content actually delivered
in the request of each reviewer's own authenticated review. Complete inspected
ranges and every image asset named by an inspection are required. Missing
ranges or image bytes keep `direction_evidence_unassessed`. Inventory, reading
notes, chronology and saved packets that the request did not carry supply no
delivery coverage; a qualifying historical attachment remains usable when the
request carried it. The decision binds `direction_evidence_digest`; newly read decisive
evidence needs a new decision with reviews that saw it. `q1_venue` assesses
potential in slate reviews and realized supported advance at results.
Target commitment retains its exact approved content and source-impact declaration.
Native mathematical objectives and external verification hold their own gates.

Record source-grounded field standards and cohort doctrine, And/But/Therefore
rationale, innovation studies, and scientific context. Under
`lineage-v1` the default innovation depth is ten abstract-read candidates and
five full-read cases. State effective amounts for the call and record them.
Register each candidate with `innovation_candidate: true`
in its abstract reading (`innovation_candidates_missing` until the effective
count is read), and choose the effective number of external cases among them
(`innovation_case_not_candidate`, `external_cases_insufficient`,
`external_cases_excess`); the lineage supplies the within-field case. Under
`exhaustive-v1` and `screened-v1`, a new section uses the recorded
`innovation_cases` as its minimum external-family count and
`max(10, innovation_cases)` as its maximum, alongside a within-field case.
Historical sections without recorded depth retain five to ten external families. Analyze each mechanism,
original constraint, evidence, transfer assumptions, limits, distinguishing
test, and failure signal. Several versions or case labels of one paper do not
create more families. Shared examples can suggest papers but must be reread and
assessed for the current objective.

Investigate beneficiaries, downstream scientific capabilities, social connections,
barriers, and uncertainty. Basic science can have unknown immediate applications.
Record quantitative conditions accurately and keep unknown or inapplicable
dimensions with reasons. Separate a source's support or contradiction from an
independent scientific proof, replication, or refutation.

For a verification profile, bind the exact original target and complete the same
source network, readings, and applicable standards; every policy except
`sampled-v1` also requires the five searches. Under `sampled-v1` the population
work is the drawn sample, and prior-art evidence for a specific finding comes
from targeted searches, at most 20 abstract readings per verification, each
carrying `search_hit: true` (`search_reading_limit_reached`
beyond that). Respect the historical cutoff for prior-art judgments. Judge the
paper independently of author ambitions and prior verdicts; author innovation and
impact goals are not verifier requirements.

## Return and resume

Return the completed work, actual coverage and remaining gaps to the caller.
The orchestration evaluates its current gate. In managed research
`gate direction` lists the minimum's missing evidence before a cycle decision
exists and governs completing literature and entering investigation planning;
`gate execution` governs admission to experiment. `gate preparation` remains
an advisory preparation report there. Native mathematical research can use an
optional common foundation; verification retains its required preparation.
A refused gate is passed as
[Stops and overrides](../../docs/research-workflow.md#stops-and-overrides) describes:
on the user's instruction, or by the automatic pass of a stop that the harness
classifies as its own defect, which that section bounds.

When relevant sources or claim scope change, revisit affected evidence and its
gate. Unrelated reading, synthesis or constitution changes leave a claim current.
Preserve full dependency maps and historical inputs for audit and compatibility.
Resume retained collection IDs at eligible retry times and preserve failed access
and reading gaps. A `rate_limited` refusal sends nothing and names the provider
group and the next eligible time; the arXiv interval and every `Retry-After`
cooldown are shared by all processes and workspaces of this user on the machine. A pause, availability
qualification, old receipt, or completed form does not discharge current work.

If acquisition returns `store_busy`, check the recorded state before
retrying. Reuse the original request ID, expected revision and payload for
an interrupted request. For a new operation, read the current revision and
use a new ID. Preserve the last successful capture and avoid duplicating
a request that another process has completed.
