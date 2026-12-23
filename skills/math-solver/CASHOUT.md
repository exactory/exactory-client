# Cash-out: from the state of an attack to publishable units

A publishable unit makes a new, correct, non-trivial claim. Use the
[Stage 7 inventory](SKILL.md#stage-7-cash-out) to decide which claims stand.
For a managed node, follow `search next`. At `action: "local_cashout"`, finish
any closing consolidation before the `inventory` step. Run `exactory math stall SLUG`
only when a [native trigger](SKILL.md#the-budget) applies. The Stage 7 command
writes `units/INVENTORY.md` and advances the local record to Stage 8.

Leave the generated walk, journal digest, failure and closing flags, move tables
and cost ledger between `<!-- exactory:inventory:v1 begin -->` and
`<!-- exactory:inventory:v1 end -->` intact. Write claims, evidence and unresolved
questions in **Candidate units and evidence**. Under **Used probes** give each
probe's `id`, `question` and actual `elapsed_seconds`, including failed attempts,
or write `None`. Regeneration preserves these authored sections. Probe results
remain exploratory.

## What every unit contains

A unit is the directory `units/<n>/` in the attack workspace. Its `unit.json` holds the six fields `check-unit` validates:

1. `statement`: one sentence, every quantifier explicit, every hypothesis named.
2. `form`: one of the labels below.
3. `evidence` is a required JSON array of nonempty strings relative to `<attack-root>/<slug>/`. Name each proof file or deterministic step that supports the claim.
4. `novelty`: the queries and hits for this statement, citing `study/problem.md` and the unit-level queries run at stage 7 with the unit's statement as the query.
5. `moves`: the journal move numbers that produced it.
6. `costs` is the sorted unique union of `costs_paid` across the listed moves.

For example, from a workspace with `attack/root/problem.json`, save the following
as `attack/root/units/1/unit.json` if move 1 paid no costs and both files exist.

```json
{
  "statement": "Every object in the stated class satisfies the improved bound.",
  "form": "quantitative-improvement",
  "evidence": ["units/1/proof.md", "proof/appendix.md"],
  "novelty": "See study/problem.md and the comparison in novelty.md.",
  "moves": [1],
  "costs": []
}
```

Run `exactory math check-unit root 1` from the workspace root. A proof beside
`unit.json` needs `units/1/proof.md`. A copy only in `work/` cannot satisfy
this path. Use confined regular files without absolute paths, empty components,
`.` or `..` segments, backslashes, symlinks or special files.

For a deterministic result, list `deterministic/step-1`. A bare `step-1` selects
the step when present, otherwise an existing direct file. Do not list
`deterministic/step-1/result.json` directly. The step needs a readable
`result.json` with a nonempty `status`. Any status other than `pass` requires
`counterexample-or-computational-evidence`. For compatibility `[]` is valid
and binds zero files. It supplies no proof-content assurance.

### Check the evidence before drafting

Keep a position note and a journal excerpt with failure signals beside the unit.
A successful check writes and prints the following fields of `check-unit.json`.

| Field | What it binds |
|---|---|
| `unit_sha256` | Exact raw `unit.json` bytes, including whitespace and the final newline. |
| `evidence_manifest` | One `{path, sha256, size_bytes}` per resolved file, deduplicated and sorted by normalized attack-relative path. Hash the raw bytes. Steps include `result.json` and existing `inspection.log` and `verification-receipt.json` files. |
| `evidence_sha256` | SHA-256 of canonical compact JSON for that manifest, with sorted object keys and no trailing newline. |

Editing only a proof changes the evidence digest while the metadata digest stays
the same. **Re-run `check-unit` after any change to metadata or bound evidence.**
Write `draft.md` and `evaluation.md` separately from evidence edits, after the
check. `finish` revalidates the units, drafts, evaluations and descendants.
A finish receipt records the outcome and unit numbers. It does not pin a
specific proof version after a later recheck.

A legacy stamp with only a matching `unit_sha256` has metadata-only standing.
Read-only inspection leaves it unchanged. Only an explicit successful
`check-unit` upgrades it. A partial, malformed or stale evidence stamp fails.
Keep legacy unit semantics and verify them again at finish.

### Inspect evidence without changing it

```sh
exactory math --workspace-root . --attack-root attack audit --slug root \
  --markdown attack/SEARCH_TREE.md --index work/COMPILATION.md --json
exactory math audit --slug root --source attack/root/units/1/proof.md work/original.md \
  --expect attack/root/units/1/proof.md "$SHA256" --human
```

Supply an independent lowercase SHA-256 in `SHA256`. Repeat `--slug` to select
subtrees, or omit it for all native attacks. Repeat `--markdown` (alias `--index`)
to include authored indexes. Each `--source` pairs listed evidence with an
original for byte comparison. Each `--expect` pairs evidence with a reference
digest. All these file arguments are workspace-relative. Markdown links resolve
from the containing document. The audit checks local targets without fetching
external links or crawling arbitrary documents.

`exactory math audit` makes zero writes, including activity logs. It launches
no interpreter or verifier and leaves the interpreter guard unchanged. Use
`--json` for compact output or `--human` for a table and findings. Check `ok`
and `complete`. A legacy `not_recorded` digest cannot prove unchanged bytes.
Use `exactory math search audit --json` separately for the managed objective.

These are native local checks. They do not accept controller evidence or close the
original objective. A result contributes to an obligation only through the exact
checkpoint, independent result review, manifest and policy audit, and acceptance
in [Checkpoints and accepted results](SEARCH.md#checkpoints-and-accepted-results).
For an analytical result supply `analytical_artifacts` entries with `path`, `size`
and `sha256` and matching raw `evidence_digests`. Review the `analytical_evidence`
bytes exported by `search review-packet CHECKPOINT`. The unit manifest digest
cannot substitute for a checkpoint artifact digest. Follow
[Final closure](SEARCH.md#final-closure-and-local-delivery) for the original objective.

The form labels `check-unit` accepts: `conditional-or-special-case`, `quantitative-improvement`, `reduction-or-equivalence`, `barrier`, `counterexample-or-computational-evidence`, `new-machinery`, `survey-or-problem-paper` (the seven publication forms, numbered 1 to 7 in this order), `counterexample`, `algorithm`, `formalisation`, `formal-proof-write-up` (the standalone units), and `full-proof` and `second-proof` (the closing forms).

## The claim test

A unit's statement has one of these shapes:

- for all X with property P, Q holds;
- there exists X with Q, and X is exhibited;
- A implies B, or A holds if and only if B holds;
- every argument with property P proves Q for the modified problem, where Q is false;
- for every parameter below N, Q holds, with a certificate;
- the following object satisfies Q, with an independent verification.

A statement of the shape "we studied", "we tried", "we explored", or "we attempted", or a narrative of the moves, describes activity and is not a unit. Its content goes into the problem paper.

## What the ledger decides

The inventory counts a cost once per move that paid it. A unit instead lists
each cost once across its cited moves, in sorted order. `check-unit` rejects
mismatches. Use actual payments even when a strategy declares more possible
costs. An empty union gives `costs: []`.

The ledger decides the form the unit takes and what its statement says. The rules compose: a unit carrying two costs answers to both.

- `object`: the unit is a result about the statement the attack reached, not about the claim. A full proof whose ledger carries `object` is two units: a conditional-or-special-case unit on the statement that was proved, and a reduction-or-equivalence unit for the deduction between that statement and the claim, or for the part of it that is proved.
- `effectivity`: the unit is not a quantitative improvement stated with an explicit constant; it states the bound with the constant left unspecified.
- `axioms`: the unit names the base theory its evidence needs, and states the claim relative to it.
- `implication`: the unit states which direction is proved.
- `constructivity`: the unit is not an algorithm unit and not a counterexample unit; it states that the object exists and does not exhibit one.
- `bound_quality`: the unit states the bound in the type its evidence reached, and names the type the claim asks for.
- `obligations`: the unit names the statements its evidence still owes as hypotheses of its statement, and takes the conditional-or-special-case form while any of them stands unproved. An obligation the attack later discharged is not in this ledger, because the move that discharged it paid nothing.

A unit carrying both `object` and `obligations` is the conditional-or-special-case unit of the first rule, with the second rule's hypotheses named in its statement, plus the reduction-or-equivalence unit. A `full-proof` unit carries neither: a proof of the claim itself pays no `object`, and a proof that still owes a statement is conditional, not full.

## Converting the attack state into each form

### Form 1 - Conditional or special-case result

Sources: condition-on-the-one-missing-input (a proved implication with its threshold); prove-the-special-case-where-the-method-is-stronger (a theorem on the subclass); relax-to-the-averaged-or-fractional-version (a result on average or for the fractional version); isolate-a-model-problem (the model theorem); enumerate-small-cases-to-locate-the-threshold (the settled parameters); prove-the-subcritical-or-asymptotic-version-first (the critical statement in the regime where the passage holds); embed-the-object-in-a-family-and-move-along-it (the property at every member reachable by known transports); reduce-existence-to-one-algebraic-obstruction (the parameter values decided); adjoin-the-wanted-object-by-generic-approximation and iterate-the-construction-and-bookkeep-every-candidate (consistency relative to the base theory or to a forcing axiom); diagonalise-against-every-candidate-under-a-guessing-principle (a counterexample under a hypothesis); vary-the-side-parameter-the-construction-fixed (joint consistency); test-independence-under-two-opposite-axioms (one direction proved).

The unit states the exact hypothesis or subclass, the threshold (how much of the hypothesis is needed), why the hypothesis is credible or the subclass natural, and what the bootstrap to the full statement still needs.

### Form 2 - Quantitative improvement

Sources: make-the-bound-explicit-then-attack-the-lossiest-step; choose-the-auxiliary-weight-or-certificate; replace-counting-by-an-algebraic-invariant; iterate-a-structure-versus-randomness-increment; strengthen-the-inductive-hypothesis; bound-failure-by-random-restriction-and-encoding; seed-and-amplify and pin-the-extremal-candidate-first (lower bounds); optimise-the-certificate-family-numerically (a numerical bound made rigorous); prove-the-subcritical-or-asymptotic-version-first (the asymptotically sharp bound); vary-the-side-parameter-the-construction-fixed (the range of the side quantity).

The unit states the previous record with its reference, the new constant or exponent, the ledger of where the gain comes from, and the step that now dominates.

### Form 3 - Reduction or equivalence

Sources: reduce-to-finite-witnesses; reduce-to-one-generating-instance; reduce-dependent-events-to-pairwise-overlaps; extract-structure-from-a-hypothetical-counterexample; attach-an-auxiliary-object-to-each-solution; change-the-ambient-space; strengthen-the-target (the implication); split-into-components-with-explicit-interfaces (the interface statements); relax-to-the-averaged-or-fractional-version (original equals relaxed plus rounding); reduce-the-counterexample-to-a-combinatorial-principle; reduce-existence-to-one-algebraic-obstruction (existence if and only if the obstruction vanishes); embed-the-object-in-a-family-and-move-along-it (the transport statement); prove-the-subcritical-or-asymptotic-version-first (critical equals weakened plus passage); diagonalise-against-every-candidate-under-a-guessing-principle (the extracted principle).

The unit states both statements, proves the implication, and says what the reduced statement gains (fixed data, a finite parameter, a different theory) and what it loses (a constant factor, generality).

### Form 4 - Barrier

Sources: axiomatise-the-method-and-build-a-near-miss; modify-the-problem-inside-the-methods-invariance; test-independence-under-two-opposite-axioms (an independence theorem: the admissible class is every proof from the base theory, and the two models are the near misses); the ceiling reported by a bound entry's failure signal, once it is proved.

The unit defines the admissible class precisely (the axioms the method uses, or the invariance the proofs share), exhibits the near-miss object or the modified problem with proof, states the exact value of the ceiling, lists the known arguments inside and outside the class, and names the property the next method must use. A barrier is a theorem; "approach X did not work" is not one.

### Form 5 - Counterexample or computational evidence

Sources: test-strengthenings-by-counterexample; seed-and-amplify (a counterexample); enumerate-small-cases-to-locate-the-threshold; predict-the-value-and-test-it-numerically; decide-the-direction-from-construction-cost (the record table); optimise-the-certificate-family-numerically (numerical evidence of exactness); diagonalise-against-every-candidate-under-a-guessing-principle (a counterexample under a hypothesis).

The unit gives the object or the data, the independent verification, the exact statement refuted or supported, the range searched, and what is needed to reproduce it (code and inputs). When the unit is evidence rather than proof, it also explains why the conjecture is interesting, what prior work led to it, what follows from it, which special cases are provable, and how to reproduce the experiments. A single counterexample is a standalone unit.

A controlled run is evidence-only until its terminal result is interpreted and its
exact evidence is independently accepted under `SEARCH.md#computation-admission-and-mandatory-interpretation`.
Successful exit, a native `result.json` status, or a journal `closes` flag is not
acceptance. A computational theorem-level unit needs either an admitted objective
obligation or the controller's separately reviewed standalone significance. A
necessary diagnostic may be cited as evidence but does not become a theorem unit.

### Form 6 - New machinery

Sources: export-the-lemma-to-sibling-problems (a lemma with generic hypotheses); the substitutes from carry-the-model-argument-back; the weight family from choose-the-auxiliary-weight-or-certificate; the encoding lemma from bound-failure-by-random-restriction-and-encoding; the pipeline from certify-the-finite-residue-by-computation; measure-size-by-entropy; the preservation class and iteration scheme from iterate-the-construction-and-bookkeep-every-candidate; the principle stated as an axiom from reduce-the-counterexample-to-a-combinatorial-principle; the finer invariant from reduce-existence-to-one-algebraic-obstruction.

The unit states the lemma in its widest true form, gives at least one application outside the target, and states where the lemma stops. It is judged on its own merits; being produced while attacking a famous problem earns nothing.

### Form 7 - Survey or problem paper

Source: the residue after the inventory: the journal, the map of ceilings, a corrected conjecture, a strengthened conjecture with its evidence.

The unit contains the problem-shape record, every route with where it stops and why (with the barrier theorems where they exist), the neighbouring statements marked known true or false, and the open sub-questions in one sentence each. This is the one form where "where every known approach breaks down" is acceptable content. When the content is too thin for a survey, it goes to a preprint, a research blog, or, when the problem is posted in the exactory Mathematics section, to the problem's discussion as a progress note that says how far the attack got. Activity and unproved evidence stay in the discussion. A statement the attack proved is a unit of its own form, and its post to a posted problem takes the claim, `proves`, `disproves` or `partial`, that "Preparing a post to a posted problem" gives it from the exact posted statement.

### Full proof

Source: the local closing of the attack (a move whose output is a proof of the admitted node claim, or a counterexample to it that decides that claim), with consolidate-the-proof and formalise-while-fresh as the sources of what the unit contains beyond a partial form. `full-proof` is a local form label; only accepted support for the exact original claim and successful `search complete` close the root.

The unit contains, beyond what every unit contains:

1. The complete argument, from the claim to its conclusion, with every lemma stated and proved in the text or cited with a reference.
2. Every deterministic run the argument depends on, as the exact frozen input and terminal output records accepted by the controller, plus the native step directory with its code, inputs, outputs, `README.md`, and `result.json`. A terminal run without accepted policy and completeness evidence makes the unit a counterexample-or-computational-evidence unit, not a full proof.
3. The independent verification: the formal check's requested declaration, requested type, toolchain inventory, inspection source, axiom lists and review; or the independent certificate checker, coverage argument, output and review. The verification schemas are in `SEARCH.md#immutable-evidence-manifests`.
4. The consolidation record from consolidate-the-proof (`units/consolidation.md`): the steps marked as unexplained, what replaced each, the rewritten proof with each step's role visible, and the general statement the proof proves.
5. The formalisation record from formalise-while-fresh when it ran: the blueprint, the checked theorem stated exactly with its constants, and the errors found with which were gaps and which were slips.
6. The direction decided (`true` or `false`) and the mode the proof is in (`existence`, `construction`, `computation`, or `certificate`), as `problem.json` records them at closing.

### Second proof

Source: consolidate-the-proof, step 4 (an independent second route to a conclusion already proved), applied to a proof in the attack or in the literature.

The unit contains everything a full-proof unit contains, for the second route, and in addition: the existing proof it is independent of, with its reference; the first step at which the two arguments diverge, named as an intermediate object in each; and the features of the first proof the second one shows to be inessential, which is what a second proof is for. A second route that shares the first proof's hardest step is an exposition (the survey-or-problem-paper form, or a formal-proof-write-up), not a second proof.

### A heuristic argument that predicts a value

Source: predict-the-value-and-test-it-numerically (the derived prediction with its assumptions, and the corrected conjecture with its correction factor); optimise-the-certificate-family-numerically (the exactness conjecture).

A heuristic argument proves nothing, so it is never the evidence of a full-proof or quantitative-improvement unit. It takes one of two paths:

- When it rests on a deterministic run that tested it (an enumeration run or a numerical optimisation run whose README records the instances compared and the agreement or the discrepancy), it is a counterexample-or-computational-evidence unit with the run as its evidence, stated as a conjecture with the predicted value, the assumptions of the heuristic (which events were treated as independent, which terms were dropped), and the range over which it was tested.
- Otherwise it is content of the survey-or-problem-paper form: the conjecture with its predicted value and the heuristic's assumptions, placed with the neighbouring statements and the open sub-questions.

### Standalone units

A single counterexample; an algorithm from a constructive proof or a search procedure, with its correctness proof; a formalisation from formalise-while-fresh; a human-readable write-up of an existing formal proof from consolidate-the-proof.

## Decomposition into units

Several results become one unit when one implies the other, when one is the input to the other's interface (split-into-components-with-explicit-interfaces), or when they share a hypothesis and a narrative. Otherwise each result is its own unit: a barrier and a special case of the same problem are two papers; a lemma exported to a sibling problem is its own paper, judged on the sibling's merits. The venue follows the unit's position relative to the target, not its form.

## Self-check before writing

- Can the claim be stated in one sentence?
- Is it a claim, or a description of activity?
- Does it follow from known literature in a few lines? If so, it is not a unit.
- Has someone already proved it? Search hardest here, by statement.
- Is it on the path to the target, or off to the side? This decides the venue, not whether it is publishable.
- Does every claim in the unit point to a proof or to a deterministic run?

## Preparing a post to a posted problem

When the objective is a problem posted in the exactory Mathematics section, a unit can go to that problem's Proofs tab through the `math-section` skill, as a complete proof, a disproof, or a partial result. This section prepares the post. It posts nothing: the harness runs none of the commands it writes down, and the post follows the user's instruction.

Prepare a unit whose result the controller accepted through its independent result review and `search accept` (`SEARCH.md#checkpoints-and-accepted-results`). A unit that is only locally finished (`units/FINISHED.json`) is not prepared here; the user can still post it through the `math-section` skill.

The problem id comes from the user's instruction, or from the `posted.json` that the `math-conjecturer` skill wrote when it posted the problem. The attack records no problem id.

Write `summary.md` and `command.txt`, and for a partial result `statement.md`, under `proof-posts/<attack-slug>/unit-<n>/` in the directory that holds the controller root (beside `attack/` by default), outside the attack workspace, so that no frozen or digested unit file changes:

1. `statement.md`: for a partial result, the unit's `statement` in TeX, 20 to 5,000 characters, self-contained, every quantifier and hypothesis explicit, the problem's notation defined or referenced.
2. `summary.md`: the brief explanation, 100 to 20,000 characters: what the result establishes, how it bears on the problem, and where its evidence is.
3. `command.txt`: the exact commands, one per line, in order, every file they read named by its quoted absolute path, so that no command depends on the current directory. When the unit has neither a deposited write-up nor a Lean solution, the first line is the deposit of its write-up, under the `deposit` skill and the deposit section of the `math-section` skill: `cd "<draft workspace root>" && exactory draft deposit --creator "<creator>" --pdf "<absolute path>/paper.pdf" --abstract-file "<absolute path>/abstract.txt" --math-problem <problem-id>`, where the root is the directory of the write-up's draft workspace that holds `.exactory/draft.json`, and `--pdf` and `--abstract-file` name their files by absolute path; a production deposit is permanent and keeps its own approval rule (`--confirm-publish`). The next line is `exactory post-proof <problem-id>` with `--claim`, `--method`, `--statement-file "<absolute path>/statement.md"` for a partial result, `--summary-file "<absolute path>/summary.md"`, both this unit's prepared files, and `--writeup <arxiv-id-with-version-or-DOI>`, or `--lean-url <commit-pinned-url>` with `--lean-theorem <name>` for a partial result and with `--formal-statement-version <n>` for a complete claim.

The claim follows what the unit's evidence proves, read against the exact posted statement:

- `full-proof` or `second-proof` of the exact posted claim: `proves` when the direction is `true`, `disproves` when it is `false`. A `counterexample` unit that refutes the exact posted claim: `disproves`.
- `conditional-or-special-case`, `quantitative-improvement`, `reduction-or-equivalence`, `barrier`, a `counterexample` of a stronger or neighbouring statement, and a `new-machinery` unit whose lemma bears on the problem: `partial`.
- `counterexample-or-computational-evidence`: `partial` only when its computation proves a stated finite statement, exhaustive and with exact or certified arithmetic, and that statement is the unit's `statement`. Otherwise the unit is evidence: it goes to the problem's discussion or to a linked paper, not to the Proofs tab.
- `survey-or-problem-paper`: never a proof. It goes to a linked paper.
- `formalisation` and `formal-proof-write-up`: the claim of the result they formalize or write up.
- `algorithm`: the claim of the statement its correctness proof establishes, under the same reading.

The method follows the unit's evidence, not its form: `written-proof` for a human-readable argument; `counterexample` for an exhibited object with its verification; `computer-assisted` for an argument that depends on an exhaustive or certified computation (a deterministic step with `result.json` status `pass` among the unit's evidence); `formal-proof` for a Lean proof with no separate human-readable argument as the main evidence.

A partial result never resolves the problem.

## Granular Lean and Mathlib cashout inventory

Every attack can record a granular Lean cashout inventory without changing
existing stopping rules or Stage 7 admission rules. An empty verified inventory
is valid when an attack finishes or stalls with no verified Lean declarations.

1. Run `exactory math verify lean-declaration SLUG STEP --module MODULE --declaration NAME`
   for each safe definition or theorem that serves as reusable source material.
   The command writes an authenticated `exactory-lean-declaration-receipt-v1`
   record under the external verifier ledger (`verified-declarations/`), and
   never writes inside `deterministic/STEP/`.
2. Optionally add a `lean_cashout` object to `units/N/unit.json` with author
   proposal fields only (`unit_kind`, `statement_summary`, optional `step_dir`,
   `module`, `declaration_name`, `lineage_ids`, `compression_rationale`,
   `upstream_readiness`, `unformalized_reason`, `expected_verified`). Never add
   verification, axiom, attestation, kernel, dependency, or receipt fields to
   `unit.json`. Independent Lean-first audit attestations live in
   `problem_lean_first_audit` via `exactory problem lean-first-audit`.
3. Never list nested `deterministic/STEP/file.lean` paths inside `evidence[]`.
   List `deterministic/STEP` instead so the step manifest and confined Lean
   source inventory both stay valid.
4. Run `exactory math --workspace-root W --attack-root A cashout-export --slug SLUG --json`
   to emit a read-only `exactory-lean-cashout-bundle-v1` bundle covering
   evidence-bound units, standalone verified Lean steps, and standalone
   declaration receipts. Unresolved attacks can export valid bundles without
   triggering Stage 7 or creating synthetic units.
