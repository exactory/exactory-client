# Managed cycle problem

Generated with the same `exactory 0.95.2` release as the standalone fixture
at tag `exactory--v0.95.2` (`db60c4215e7e378d8369780df48dd82340effa4e`).
The research store is at revision 1 with one local artifact. The controller
is at revision 6 with one charged move, an isolated same-family proposal
review and pending `proposal-000002`. All review inputs are synthetic test
data. The release binary validated and recorded them.

`expected.json` pins the binary and workspace SHA-256 values and historical
JSON fields. It omits the mutable summaries of the two review packets and
the body of the default objective packet. Both envelopes and digests and the
full pending proposal are pinned. Transient locks, writer-runtime.json and
the machine-specific absolute-path discovery registry are omitted. The
store, tree, journal, review artifact and CAS object retain their exact bytes.

## Reproduction

Set `B` to the absolute release executable path. Run from here in Bash or
Zsh. The request identifiers, authored files and flat specs are significant.

```sh
set -eu
export EXACTORY_UPDATE_MODE=off
test "$("$B" --version)" = "exactory 0.95.2"
source_dir="$PWD/workspace"
root=projects/graphs/attacks
cd "$(mktemp -d)"
cp -R "$source_dir/work" .
"$B" research init --dir .
"$B" research --workspace . artifact --id near-miss --file work/observation.md \
  --media-type text/markdown --request-id fixture-artifact --expected-revision 0
run_math() { "$B" math --workspace-root . --attack-root "$root" "$@"; }
run_math search init --spec work/contract.json --request-id fixture-contract --expected-revision 0
cp -R "$source_dir/$root/demo"/{problem.json,preconditions.json,ranking.json,novelty.md,study,proof} "$root/demo/"
run_math check-problem demo
run_math plan demo
run_math rank demo
run_math search propose --spec work/main.json --request-id fixture-main --expected-revision 1
run_math search review-packet proposal-000001 --json
run_math search review --spec work/review.json --request-id fixture-review --expected-revision 2
run_math search admit proposal-000001 --request-id fixture-admit --expected-revision 3
run_math search begin node-000001 --spec work/begin.json --request-id fixture-begin --expected-revision 4
move=$(python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); del m["problem_digest"]; print(json.dumps(m))' "$source_dir/$root/demo/journal.jsonl")
run_math journal add demo --json "$move"
run_math task add demo 'Test the local argument'
run_math task done demo 1
run_math task add demo 'Apply maximality of a longest path'
run_math search propose --spec work/pending.json --request-id fixture-pending --expected-revision 5
"$B" research --workspace . record-check
run_math search status --json
run_math search review-packet proposal-000002 --json
```

The tests always inspect temporary copies and never regenerate the records.

The two entries under `control_variants` in `expected.json` are separate
release-generated continuations. To reproduce one, start with a fresh copy
at revision 6. Use its event's `payload.command`, `payload.spec` and
`request_id` with `--expected-revision 6`. Capture the last tree event and
the output of `search next --json`. Neither continuation is in the base tree.
