# Standalone cycle problem

Generated once with the native release executable from `exactory--v0.95.2`
(`db60c4215e7e378d8369780df48dd82340effa4e`). The binary reported
`exactory 0.95.2`. Its SHA-256, the hashes of every workspace file and the
read-only results are in `expected.json`. This attack has no parent research
store or search controller. The first move retains an infinite-path example
that explains why a local counting argument fails.

## Reproduction

Set `B` to the absolute path of the release executable. Start here and use a
new directory. The checked-in authored inputs cover the 100 questions from
the 15 strategy files. Only the barrier strategy was selected for this study.
The release journal writer adds the problem digest.

```sh
set -eu
export EXACTORY_UPDATE_MODE=off
test "$("$B" --version)" = "exactory 0.95.2"
source_dir="$PWD/workspace/attack/demo"
cd "$(mktemp -d)"
"$B" math init demo
cp -R "$source_dir"/{problem.json,preconditions.json,ranking.json,novelty.md,proof,study} attack/demo/
"$B" math check-problem demo
"$B" math plan demo
"$B" math rank demo
move=$(python3 -c 'import json,sys; m=json.load(open(sys.argv[1])); del m["problem_digest"]; print(json.dumps(m))' "$source_dir/journal.jsonl")
"$B" math journal add demo --json "$move"
"$B" math task add demo 'Test the local argument'
"$B" math task done demo 1
"$B" math task add demo 'Apply maximality of a longest path'
"$B" math status demo
"$B" math budget demo
"$B" math task list demo
```

Use Bash or Zsh for the brace expansion. Read-only tests run on disposable
copies. Never run the current writer against this directory.
