---
name: submit
description: Submit a paper to exactory for verification. Use when the user wants a paper verified and gives an arXiv id, a DOI, or a record page URL.
---

# Submit a paper

The `exactory` command is on PATH while this plugin is enabled. It prints JSON on
success. It prints an error message on stderr and exits non-zero on failure.

The command runs from any directory, and the user's request is its authorization.
A managed study works under the [research constitution](../../RESEARCH_CONSTITUTION.md);
inside a study whose publication gate is ready, the CLI also records the submission
receipt that closes the study's `submit` stage. A workspace that refuses the receipt
prints one line, `Managed record skipped (<code>): <message>`, and sends the request
anyway. A directory with no workspace, or a workspace with no store, sends it with
no line. A recorded override of a gate is named in that line
([Stops and overrides](../../docs/research-workflow.md#stops-and-overrides)).
After an automatic pass in the workspace, the command sends the request only when
the user's instruction is recorded for the gate `submitted` or for the exact action
`POST /api/v1/verifications`; otherwise it refuses
with `gate_override_public_write` and sends nothing
([Public writes after an automatic pass](../../docs/research-workflow.md#public-writes-after-an-automatic-pass)).
Inside a draft workspace it first runs the offline citation check; a failing check
prints one `Citation report:` line, which is information for the user, and the
submit continues.

If the command reports that no API key is found, the next step depends on where you are.

- Inside a study workspace (a directory tree that holds `.exactory/study.json`), a
  missing key ends this stage, never the study. Park the run:
  `exactory-lab state set --waiting exactory-api-key`. Then tell the user that the
  paper is deposited and citable, that nothing went to exactory, and that
  `/exactory:login` continues from here.
- Anywhere else, offer `/exactory:init`, which sets up a key in the session or through the
  web sign-up page. A key created at https://www.exactory.ai/keys and exported as
  `EXACTORY_API_KEY` also works.

Do not ask the user to paste the key into the chat.

## Procedure

exactory accepts papers from arXiv and Zenodo.

1. Find the identifier to send.
   - The user named a paper: use that identifier.
   - The user named none and you are in a study workspace: the paper is the one this
     study deposited. Read `.exactory/deposit.json` and take `doi`, the record's DOI.
     That file also carries `environment`. A `sandbox` record is a test deposit the
     server cannot fetch; when the record is a sandbox one, tell the user and deposit
     to production first.
2. Run the command that matches the identifier:
   - an arXiv id: `exactory submit --arxiv-id 2301.00001`
   - a DOI from either source: `exactory submit --doi 10.5281/zenodo.21381192`
   - a record page URL: `exactory submit --url https://zenodo.org/records/21381192`

   When the study adopted a Grand Challenge during ideation (the id is recorded
   in `idea/idea.md`), declare it: add `--challenge <challenge-id>` for each
   adopted Grand Challenge, at most 3.
3. Report the `id`, `status`, `doi`, and `webUrl` fields to the user.
4. Tell the user that `/exactory:status <id>` reads what comes back.

The `doi` in the response names the paper across its versions, so it differs from a
Zenodo version DOI that was sent. Report the DOI that came back.

A paper carries one verification, whoever asks for it. So a submit of a paper somebody
already submitted returns that standing request instead of opening a second one, and the
command prints "The server returned the existing open request for this paper." Relay that
line to the user. `/exactory:status` reads a request this account opened, so when the
standing request belongs to another account, point the user at `webUrl` instead.

When this account opened the paper's open verification and submits a later version (a
newer Zenodo record of the same concept, or an arXiv id with a higher `vN`), the server
closes that verification as superseded and opens one for the later version. The command
prints "This submission replaced verification <id>". Report the new `id` and the replaced
one to the user. The replaced verification keeps its page and verdicts, which judge the
earlier version.

Two failures need a different next step from the user:

- The command reports that the source has no such record. Ask the user to check the
  identifier.
- The command reports that the source is not reachable. Send the same request later.

When `exactory submit` is refused with `store_busy`, read its message and take the step
that it names. A message that says that the request was sent once names
`exactory reconcile` with the intent ID in `details.intent_id`. That command reads the
task and records the submission. `details.response` holds the members of the answer of
the server that the step needs. `exactory submit` run again with the same `--challenge`
and `--math-problem` values does the same: it continues the saved intent and reads the
task first. When the server shows no task of the record, it sends the request again, and
the server keeps one open request for the paper. When the command is refused with
`verification_ingest_pending`, the request is recorded and the paper is not ingested.
Run `exactory reconcile` with the intent ID later.
