---
name: deposit
description: Deposit a paper's preprint to Zenodo and get its DOI, from a draft workspace on exactory. Use when a draft is ready to become a citable record, or to publish a revised version of one already deposited.
---

# Deposit to Zenodo

The product of this stage is a citable, immutable record: the preprint on
Zenodo with a DOI, deposited by the human author who takes responsibility for
it. A submitted paper is verified on this fixed record, so deposit is the border
between the inner loop (which you can re-run) and the outer loop (which runs
against something that no longer moves).

Run every command from the workspace root, the directory that holds
`.exactory/draft.json`. A managed study holds that file after it entered
`write` with an objective that carries `title` and `category` and with neither
a draft record nor an entry at that path, or after the step that `status`
named under `draft_marker_missing` while the study was at `write`. `status`
reports that obligation at stage `write` only. At this stage a missing file
appears only as the deposit's own refusal, a file that differs from the draft
record is not reported, and the deposit reads the paper's title from the file
as it is. When the file is missing or does not hold the draft record,
`exactory-research export` writes it from the record at any stage and changes
no record. The refusal advises `exactory-draft init`, which refuses with
`workspace_exists` while a draft record exists, so run the export instead.
Without a draft record and without an entry at that path, `exactory-draft init
--title TITLE --category CATEGORY` records the draft and writes the file. For
an entry without a record, take the step that the ai-science skill's STUDY.md
lists. The tools are `exactory-draft` and `exactory-check`, on PATH while this
plugin is enabled.

## Before anything else

- The user's instruction to deposit is the authorization, and the deposit runs at
  the time the user names. Production publishing is permanent; the
  `--confirm-publish` flag records that the user asked for it. Park before
  production (`exactory-lab state set --waiting production-deposit`) only when
  the user named that stop ("prepare the deposit but let me publish it").
- The command runs in any draft workspace. In a study that works under the
  [research constitution](../../RESEARCH_CONSTITUTION.md) and whose publication
  and round gates are ready, the CLI records the publication receipt that closes
  the study's `deposit` stage. A workspace that refuses the receipt prints one
  line, `Managed record skipped (<code>): <message>`, and creates the record
  anyway. A draft workspace with no store, such as one initialized before
  0.38.0, creates it with no line. When the store also kept no record of the
  deposit, the command writes `.exactory/deposit.json`, says that this file is
  the only local copy, and exits nonzero after it prints the record. A nonzero
  exit that follows a printed DOI means the record exists on Zenodo: report that
  DOI and do not deposit again. While the store holds a deposit of the direct
  path as the workspace's current deposit, `exactory-research status` reports
  it as `external_deposit`, apart from the stage. The report holds its DOI,
  record URL and environment, with `managed_credit: false`. The gates do not
  change. At the `evaluate` stage, when that deposit is a production deposit
  with a DOI and the publication gate still owes a manuscript review, that
  review is `next`, as `managed_wait` with `workflow: "manuscript-review"`. A
  published production deposit of the selected bundle with unchanged files
  (`current_bundle`) is not recommended again.
- A recorded override of a gate ([Stops and overrides](../../docs/research-workflow.md#stops-and-overrides))
  is named in that line. The deposit then adds one paragraph to the record's
  public description that names the recorded gates, and an archive that
  `package` builds from the pinned bundle after the override holds the override
  records and their instruction files, which become public when the archive is
  attached with `--sources` and the deposit is published. After an automatic
  pass in the workspace, the command sends the deposit only when the user's
  instruction is recorded for the gate `publication`, or with a `public_action`
  for each Zenodo write by its `METHOD` and URL path; otherwise it refuses with
  `gate_override_public_write` before any write request to Zenodo
  ([Public writes after an automatic pass](../../docs/research-workflow.md#public-writes-after-an-automatic-pass)).
  The description then also carries one paragraph per automatic pass, and one
  per user override with a `public_action`, which names the exact write and
  counts no gate as passed.
- The Zenodo tokens are exported by the user, never pasted into chat. Sandbox
  uses `ZENODO_SANDBOX_TOKEN`, production uses `ZENODO_TOKEN`. Run
  `exactory-lab keys` to read which one is set.
- A missing token ends this stage, never the study. The paper is already
  finished at this point, so park the run instead of failing it:
  `exactory-lab state set --waiting zenodo-token`. Then tell the user three
  things: the paper is complete in the workspace, nothing was sent anywhere, and
  the exact variable to export to continue. `exactory-lab keys` prints where to
  create the token. Do not ask the user to paste the token into the chat.

## Procedure

1. **Read the citation report.** Run `exactory-check lookup` and read the report.
   Fix any blocking finding at the reference, never in the report. An incomplete
   entry (`no_query`, `network_error` or `search_incomplete`) fails the lookup and
   the gate as a blocking one does: a `network_error` entry is run again when the
   network returns, and a `no_query` or `search_incomplete` entry needs a DOI, an
   arXiv id or a PMID, or a corrected title, as the evaluate skill describes. The gate reads only a
   version 2 report, so a report that an earlier release wrote is produced again
   with `lookup`. A production
   deposit runs the same check again and prints its report on stderr as
   `Citation report:` when it fails, then continues. When the user has asked for
   the deposit now, deposit now and report the blocking findings beside the DOI.
2. **Write the abstract to a file.** Copy the paper's final abstract into
   `draft/abstract.txt` as plain text: no LaTeX commands, paragraphs separated
   by one blank line, and LF line endings, because the blank line of a CRLF
   file separates no paragraphs in the record's description. This file becomes
   the record's description on Zenodo, so it must match the abstract in the PDF
   word for word.
3. **Name the pinned sources archive, when the record carries the code and
   data.** In a managed study the archive exists before this stage: the write
   skill builds it with `exactory-draft package --output draft/sources.zip`
   after the first pin and pins it again as `sources`, and the reviews belong
   to that bundle. A managed deposit uploads only the archive that the reviewed
   bundle pinned as `sources`, byte for byte, so `--sources` in step 4 names
   that file. Build no new archive now: the command refuses the existing
   `draft/sources.zip` (`package_destination_exists`), and an archive built
   under another name holds the revision and the records of its own snapshot,
   so it is not the pinned `sources`; even for the same content, an archive
   built again keeps the member names, bytes and order and can differ in its
   container bytes. An archive that the bundle did not pin
   takes the direct path, with the `Managed record skipped` line and no managed
   receipt. An archive built at this stage fits only a deposit that takes the
   direct path, from a workspace whose store holds a pinned bundle. For such a
   deposit, run `exactory-draft package --output PATH` from the workspace root,
   with `--include PATH` for each workspace file or directory that no admitted
   run froze, such as figure and table programs or a disclosure file. The
   archive holds, for each run that the pinned bundle's claims cite, the
   admitted program and inputs at the version of that run under `runs/`, its
   recorded outputs under `data/`, the claim registry with its evidence map,
   the study's records under `managed-record/`, and `package.json` and
   `data/INDEX.json` as its index. It reads the selected bundle unless `--bundle`
   names another pinned bundle by id or digest, and it changes nothing in the
   study. It refuses an existing destination (`package_destination_exists`), a
   workspace with no selected bundle or a `--bundle` that names no recorded
   bundle (`publication_bundle_missing`), and a cited run whose frozen paths
   are not recorded (`package_binding_missing`).
4. **Deposit and publish to production.**
   ```
   exactory-draft deposit --production --publish --confirm-publish --creator "<Family, Given>" --abstract-file draft/abstract.txt --sources draft/sources.zip
   ```
   Give `--sources` exactly when the reviewed bundle pinned a sources file, and
   name that file. Repeat `--creator` for more authors. The record's description opens with the
   abstract and closes with a disclosure naming the human as the responsible
   author. There are two disclosures, and the command picks between them: it
   names exactory.ai as the paper's writer when the PDF comes from this
   workspace's `draft/` tree and `.exactory/authorship.json` reads
   `written_by_exactory` true, which the plugin writes when an agent writes a
   whole `.tex` file under `draft/` with the Write tool while
   `.exactory/draft.json` is a file (the hook does not compare that file with
   the draft record), and otherwise it states only that the paper was prepared
   with AI assistance and deposited through exactory.ai. A later creation,
   export, adoption or move of the marker records nothing for a source written
   before it, so an older study can carry the second disclosure. The PDF is
   uploaded as `paper.pdf` and listed first; the sources archive follows it.
   State the command in the report beside its result: the record DOI and the
   concept DOI. The concept DOI names the paper across all its versions;
   `/exactory:submit` reads the record DOI from `.exactory/deposit.json`. Read
   the disclosure back to the user from the record, never from memory. When the
   user named a stop before production, park instead and hand them the exact
   command.
5. **A test record, when the user asks for one.** The same command without
   `--production` (and without `--confirm-publish`) creates the record on the
   Zenodo sandbox with `ZENODO_SANDBOX_TOKEN`. A sandbox record is a rehearsal:
   the server cannot fetch it, so it is never the record to submit.

When a deposit ends without a DOI because its response was lost, read which path
it took before another run. A managed deposit saved an intent, which
`exactory-research status` names under `remote_intents`. Run the same command
again in the same workspace: the study holds the whole deposit as one saved
intent, so the command reads the record on Zenodo and finishes that deposit.
When the reads do not settle what happened, the command sends nothing and ends
in `remote_reconciliation_required`. Its `details` name the request id and the
step no read settled, and `exactory-draft reconcile <request id>` continues that
deposit when a later read settles that step. Report the record to the user and
ask before another run. A deposit that saved no intent took the direct path, and
"What not to do" names its recovery.

When `exactory-draft deposit` is refused with `stale_revision`, another command
wrote to the store between a check of the command and the write that follows it.
The request after that check was not sent. Run the same command again. When the
command is refused with `store_busy`, read its message. When the refusal has
`details.cause`, the message says whether a request of the step was sent and
which command goes on. Take that command. After a request was sent, that command
is `exactory-draft reconcile` with the intent ID in `details.intent_id`.
`details.response` then holds the members of the answer of Zenodo that the step
needs. A `store_busy` without `details.cause` came from a read of the store or
from the first write of the command. No request is then without its record. Run
the same command again.

## Publishing a revised version

When the paper has already been deposited and the improvement loop produced a
better version, deposit a new version instead of a fresh record:

```
exactory-draft deposit --production --publish --confirm-publish --new-version --creator "<Family, Given>" --abstract-file draft/abstract.txt
```

`--new-version` opens a new version of the deposit recorded in
`.exactory/deposit.json`, on the same environment. The concept DOI stays the
same; a new version DOI is minted. The first version keeps its DOI and its
place on the record.

Log the stage decision (the DOI, whether sandbox or production) and, unless
the user ended the run at deposit, set the state:
`exactory-lab state set --stage submit --status pending`.

## What not to do

- Do not stop before production unless the user named that stop; and when they
  did, do not publish until they release it.
- Do not make a sandbox deposit a step of the procedure; it is a test the user
  asks for.
- Do not treat a missing Zenodo token as a study failure. Park the run and
  report the finished local paper.
- Do not run a direct deposit again when its publish response was lost. A direct
  deposit saves no intent, so a second run publishes a second permanent record.
  The command prints `Deposition <id> is open on Zenodo: <url>` before it
  publishes: open that record, read its state, and report the DOI from it. A
  response lost before the publish leaves no published record, so run the
  command again.
- Do not paste a Zenodo token into the chat; the user exports it.
- Do not edit the citation report to pass the gate; fix the references.
- Do not hand-write the deposit metadata; `exactory-draft` builds it.
