# Historical controller continuations

These files extend the CLI managed fixture with the same release executable
and request IDs of the form `fixture-<prior revision>`. Each JSON tree is
an unedited copy of the release writer's `.search/tree.json`.

* `cashout.json` is revision 29. Begin moves 2 through 24 on node 1 as
  `writer`, appending each row from `journal.jsonl` without the derived
  `problem_digest`. The resulting journal has three passes of eight moves.
  Every move pays object and obligations. Even moves also pay constructivity.
* `disposed.json` is revision 35. From revision 29 record two obstruction
  checkpoints on the same journal prefix with separate result reviews
  (revise, then approve). The reviewed artifacts are `work/result-1.json`
  and `work/result-2.json`. Set aside each checkpoint separately using the
  v2 control schema without provenance. The exact flat inputs, targets and
  request IDs for these six operations are in the six final events.

Using a frozen second tree exercises scheduling of historical dispositions
even when the writer rejects the new provenance field.
