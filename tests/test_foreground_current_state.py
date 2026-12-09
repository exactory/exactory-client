"""Foreground requests own immutable inputs and at most two preparations."""
from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
import sqlite3
import subprocess
import sys
import threading
import tempfile
import time
import unittest
from unittest.mock import patch

from research_harness import check_mode, cli, operations, overrides, review_protocol, storage
from research_harness.artifacts import ArtifactStore
from research_harness.errors import ResearchError


INSTRUCTION = b"Continue through the gate and preserve every missing review.\n"
CODES = ("problem_candidate_unselected", "problem_decision_missing", "problem_openness_missing",
         "problem_review_pair_required", "problem_rubric_below_threshold", "review_parts_pending",
         "review_sources_pending")
OBLIGATIONS = [dict(code=code, explanation="Retain the missing evidence for " + code + ".") for code in CODES]


class ForegroundTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / "record"
        self.store = storage.Store(self.root, create=True)
        self.artifacts = ArtifactStore(self.root)
        (self.root / "context").mkdir()
        (self.root / "context/owner.txt").write_bytes(INSTRUCTION)
        self.payload = dict(id="foreground", gate="readiness", instruction="context/owner.txt", reason="Owner instruction")
        self.version = dict(sha256=hashlib.sha256(INSTRUCTION).hexdigest(), size=len(INSTRUCTION))
        self.put("review_assignment", "competitor", dict(id="competitor", role="standalone", route_id="route",
            reviewer_id="other", author_id="author", dossier_id=None, context={}, recorded_revision=1,
            prompt=dict(template_id="fixture/standalone")))
        sentinel = patch("research_harness.review_transport.send_request", side_effect=AssertionError("No reviewer send"))
        sentinel.start()
        self.addCleanup(sentinel.stop)
        report = patch.object(cli, "build_gate_report", return_value=dict(obligations=copy.deepcopy(OBLIGATIONS)))
        report.start()
        self.addCleanup(report.stop)

    def put(self, kind, key, value):
        revision = self.store.revision
        return self.store.mutate("fixture", dict(kind=kind, key=key, value=value),
            lambda tx: tx.put(kind, key, value), expected_revision=revision, request_id="seed-" + str(revision))

    def compete(self):
        revision = self.store.revision
        return review_protocol.record_attempt(self.store, dict(id="competing-" + str(revision),
            assignment_id="competitor", status="failed", output=None, reason="Offline contention control", usage=None),
            expected_revision=revision, request_id="competing-" + str(revision))

    def current(self, **kwargs):
        return overrides.record_override_current_state(self.store, self.payload,
            request_id="foreground", instruction_version=self.version, **kwargs)

    def refused(self, code, action):
        with self.assertRaises(ResearchError) as caught:
            action()
        self.assertEqual(caught.exception.code, code, caught.exception.as_dict())
        return caught.exception

    def files(self):
        return {p.relative_to(self.root).as_posix(): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}

    def test_explicit_commit_contention_reports_commit_phase(self):
        revision = self.store.revision
        mutate = self.store.mutate
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override":
                self.compete()
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate", side_effect=barrier):
            error = self.refused("stale_revision", lambda: overrides.record_override(self.store, self.payload,
                expected_revision=revision, request_id="foreground"))
        context = (error.details or {}).get("operation_context", {})
        self.assertEqual(context.get("phase"), "commit")
        self.assertEqual(context.get("conflict_kind"), "commit_revision")
        self.assertIsNone(self.store.committed_request("foreground"))
        self.assertIsNotNone(self.store.committed_request("competing-" + str(revision)))

    def test_idle_and_replay_after_source_removal_preserve_authoritative_receipt(self):
        first = self.current()
        receipt = first["receipt"]
        self.assertEqual(receipt["result"]["recorded_revision"], receipt["revision"])
        self.assertEqual(receipt["result"]["obligations"], OBLIGATIONS)
        self.assertEqual(first["operation_context"]["preparations_started"], 1)
        self.compete()
        (self.root / self.payload["instruction"]).unlink()
        before = self.files()
        with patch.object(overrides, "read_override_instruction", side_effect=AssertionError("Replay cannot read input")):
            replay = self.current()
            self.assertEqual(replay["receipt"], receipt)
            self.assertEqual(replay["operation_context"]["preparations_started"], 0)
            self.version["sha256"] = "a" * 64
            self.refused("request_id_conflict", self.current)
        self.assertEqual(self.files(), before)

    def test_one_conflict_reprepares_with_frozen_input_and_new_obligation_explanations(self):
        mutate = self.store.mutate
        attempts = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override":
                attempts.append(True)
                if len(attempts) == 1:
                    self.compete()
                    (self.root / self.payload["instruction"]).write_bytes(b"Edited owner text")
            return mutate(operation, *args, **kwargs)
        def report(*args):
            return dict(obligations=[dict(row, explanation=row["explanation"] + str(len(attempts))) for row in OBLIGATIONS])
        with patch.object(self.store, "mutate", side_effect=barrier), patch.object(cli, "build_gate_report", side_effect=report):
            result = self.current()
        self.assertEqual(len(attempts), 2)
        self.assertEqual(result["operation_context"]["retries_used"], 1)
        self.assertEqual(result["receipt"]["result"]["instruction"]["text"], INSTRUCTION.decode())
        self.assertTrue(result["receipt"]["result"]["obligations"][0]["explanation"].endswith("1"))
        self.assertEqual(len(result["operation_context"]["attempts"]), 2)

    def test_persistent_contention_stops_after_two_preparations(self):
        mutate = self.store.mutate
        attempts = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override":
                attempts.append(self.compete())
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate", side_effect=barrier):
            error = self.refused("stale_revision", self.current)
        context = error.details["operation_context"]
        self.assertEqual(context["preparations_started"], 2)
        self.assertEqual(context["exhausted_limit"], "max_preparations")
        self.assertEqual(len(attempts), 2)
        self.assertIsNone(self.store.committed_request("foreground"))
        for receipt in attempts:
            self.assertEqual(self.store.committed_request(receipt["request_id"])["response"], receipt)

    def test_input_mismatch_and_fallback_authority_refuse_before_preparation(self):
        self.version["size"] += 1
        error = self.refused("gate_override_instruction", self.current)
        self.assertEqual(error.details["reason"], "input_version_mismatch")
        self.assertEqual(error.details["operation_context"]["preparations_started"], 0)
        self.version["size"] -= 1
        (self.root / ".exactory/unrecorded-overrides.jsonl").write_bytes(b"unreadable historical instruction")
        before = self.files()
        self.refused("current_state_unversioned_authority", self.current)
        self.assertEqual(before, self.files())

    def test_preview_uses_one_snapshot_and_has_zero_effects(self):
        before = self.files()
        result = check_mode.check_current_state_mutation(self.store, overrides.record_override_current_state,
            self.payload, request_id="foreground", instruction_version=self.version)
        self.assertEqual(result["preview"]["recorded"], False)
        self.assertEqual(result["operation_context"]["preparations_started"], 1)
        self.assertEqual(before, self.files())

    def test_unsupported_assignment_selectors_refuse_before_artifacts_or_preparation(self):
        for selected, selector, reason in ((dict(role="result", scheduler=None), "scheduler", "scheduler_second_mutation"),
                (dict(role="result", controller_assignment_id=None), "controller_assignment_id", "controller_frontier"),
                (dict(role="standalone"), "role", "unsupported_role")):
            with self.subTest(selector=selector), patch.object(self.store, "build_artifact_store", side_effect=AssertionError("No artifacts")):
                error = self.refused("current_state_unsupported_operation", lambda:
                    review_protocol.record_result_assignment_current_state(self.store, selected, request_id="foreground"))
                self.assertEqual(error.details["selector"], selector)
                self.assertEqual(error.details["reason"], reason)
                self.assertEqual(error.details["operation_context"]["preparations_started"], 0)


    def test_explicit_stale_revision_refuses_without_preparation(self):
        revision = self.store.revision
        self.compete()
        with patch.object(overrides, "read_override_instruction", side_effect=AssertionError("No preparation")):
            error = self.refused("stale_revision", lambda: overrides.record_override(self.store, self.payload,
                expected_revision=revision, request_id="foreground"))
        context = error.details["operation_context"]
        self.assertEqual((context["phase"], context["conflict_kind"]), ("before_preparation", "prepare_revision"))
        self.assertEqual(context["preparations_started"], 0)
        self.assertEqual(context["observed_revision_source"], "preparation_snapshot")
        error = self.refused("stale_revision", lambda: check_mode.check_mutation(self.store, overrides.record_override,
            self.payload, expected_revision=revision, request_id="foreground", bounded_payload=self.payload))
        self.assertTrue(error.details["operation_context"]["check"])

    def test_statement_change_refuses_silent_retargeting(self):
        statement = dict(id="statement", statement="The original scope", resolution_criteria="Prove the original claim")
        self.put("problem_statement", "statement", statement)
        self.put("problem_selection", "current", dict(statement_id="statement"))
        mutate = self.store.mutate
        calls = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override" and not calls:
                calls.append(True)
                self.put("problem_statement", "statement", dict(statement, statement="A different scope"))
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate", side_effect=barrier):
            error = self.refused("current_state_target_changed", self.current)
        self.assertIn("$.statement_digest", error.details["changed_paths"])
        self.assertEqual(error.details["operation_context"]["phase"], "during_preparation")
        self.assertIsNone(self.store.committed_request("foreground"))

    def test_database_authority_is_verified_and_old_unretained_versions_are_refused(self):
        first = overrides.record_override(self.store, dict(self.payload, id="earlier"),
            expected_revision=self.store.revision, request_id="earlier")["result"]
        self.current()
        first["instruction"].pop("artifact")
        self.put("gate_override", "earlier", first)
        self.payload["id"] = "another"
        error = self.refused("current_state_unversioned_authority", lambda:
            overrides.record_override_current_state(self.store, self.payload, request_id="another", instruction_version=self.version))
        self.assertEqual(error.details["reason"], "retained_instruction_unverifiable")
        self.assertEqual(error.details["record"], "earlier")

    def test_fallback_append_after_binding_cannot_supply_a_lift(self):
        instruction = b"Lift the earlier condition.\n"
        (self.root / self.payload["instruction"]).write_bytes(instruction)
        self.version = dict(sha256=hashlib.sha256(instruction).hexdigest(), size=len(instruction))
        self.payload["lifts"] = [dict(override_id="local", basis="named", part=0, quote="Lift the earlier condition.")]
        read = overrides.read_override_instruction
        def bind(*args):
            bound = read(*args)
            (self.root / ".exactory/unrecorded-overrides.jsonl").write_text(json.dumps(dict(id="local", authority="user",
                gate="readiness", condition=dict(text="condition", part=0, check=None))) + "\n")
            return bound
        with patch.object(overrides, "read_override_instruction", side_effect=bind):
            self.refused("gate_override_invalid", self.current)
        self.assertIsNone(self.store.committed_request("foreground"))

    def test_domain_concurrency_code_is_not_storage_retry_authority(self):
        with patch.object(cli, "build_gate_report", side_effect=ResearchError("stale_revision", "Domain refusal")):
            # A gate error is retained as an obligation, not treated as a commit conflict.
            receipt = self.current()["receipt"]
        self.assertEqual(receipt["result"]["obligations"], [dict(code="stale_revision", explanation="Domain refusal")])

    def test_contended_preview_retains_the_owned_view_without_foreground_effects(self):
        read = self.store._read_preparation
        revisions = []
        def barrier(*args):
            snapshot = read(*args)
            if args and not revisions:
                revisions.append(snapshot.revision)
                self.compete()
            return snapshot
        before = self.store.revision
        files_before = self.files()
        with patch.object(self.store, "_read_preparation", side_effect=barrier):
            result = check_mode.check_current_state_mutation(self.store, overrides.record_override_current_state,
                self.payload, request_id="foreground", instruction_version=self.version)
        self.assertEqual(revisions, [before])
        self.assertEqual(result["preview"]["revision"], before)
        self.assertEqual(self.store.revision, before + 1)
        self.assertIsNone(self.store.committed_request("foreground"))
        self.assertEqual({key: value for key, value in self.files().items() if key != ".exactory/research.sqlite3"},
                         {key: value for key, value in files_before.items() if key != ".exactory/research.sqlite3"})

    def test_instruction_version_shape_and_native_path_rules(self):
        for version in (None, {}, dict(self.version, size=True), dict(self.version, size=0),
                        dict(self.version, size=65537), dict(self.version, sha256="A" * 64), dict(self.version, extra=1)):
            with self.subTest(version=version):
                self.refused("gate_override_instruction", lambda: overrides.record_override_current_state(
                    self.store, self.payload, request_id="foreground", instruction_version=version))
        for path, data in (("context/empty.txt", b" "), ("context/utf8.txt", b"\xff"),
                           ("context/large.txt", b"x" * 65537)):
            (self.root / path).write_bytes(data)
            self.payload["instruction"] = path
            self.refused("gate_override_instruction", self.current)

    def test_current_cli_never_falls_back_after_storage_failure(self):
        payload_file = self.root / "payload.json"
        payload_file.write_text(json.dumps(self.payload))
        arguments = ["gate-override", "--workspace", str(self.root), "--file", str(payload_file),
                     "--current-state", "--request-id", "foreground", "--instruction-sha256", self.version["sha256"],
                     "--instruction-size", str(self.version["size"])]
        with patch.object(cli, "Store", side_effect=ResearchError("storage_io", "Cannot open store")), \
                patch.object(overrides, "append_unrecorded_override", side_effect=AssertionError("No fallback authority")):
            self.refused("storage_io", lambda: cli.run(cli.build_parser().parse_args(arguments)))
        self.assertFalse((self.root / ".exactory/unrecorded-overrides.jsonl").exists())

    def test_one_deadline_prevents_a_second_preparation_after_conflict(self):
        mutate = self.store.mutate
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override":
                self.compete()
                time.sleep(.025)
            return mutate(operation, *args, **kwargs)
        with storage.wait_for_store_locks(.01), patch.object(self.store, "mutate", side_effect=barrier):
            error = self.refused("stale_revision", self.current)
        context = error.details["operation_context"]
        self.assertEqual(context["exhausted_limit"], "wait_deadline")
        self.assertEqual(context["preparations_started"], 1)

    def test_uncertain_commit_requires_reconciliation_without_repreparation(self):
        commit = storage._commit
        def lost_ack(connection):
            changed = connection.total_changes
            commit(connection)
            if changed:
                raise ResearchError("storage_io", "Lost commit acknowledgement")
        with patch.object(storage, "_commit", side_effect=lost_ack):
            error = self.refused("storage_io", self.current)
        self.assertEqual(error.details["operation_context"]["outcome"], "reconciliation_required")
        self.assertEqual(error.details["operation_context"]["attempt_commit_status"], "unknown")
        self.assertEqual(error.details["operation_context"]["preparations_started"], 1)
        original = self.store.committed_request("foreground")["response"]
        self.assertEqual(self.current()["receipt"], original)

    def test_guard_exit_failure_preserves_acknowledged_receipt_without_retry(self):
        conflict = storage._UncommittedConflict("stale_revision", "Cleanup conflict", {}, "commit_revision")
        conflict.rollback_confirmed = True
        interruption = KeyboardInterrupt("/private/sentinel/path")
        interruption._commit_uncertain = True
        for index, error in enumerate((ResearchError("storage_io", "/private/sentinel/path",
                                                    dict(path="/private/sentinel/path")),
                                       OSError("/private/sentinel/path"), conflict, interruption)):
            request_id = "guard-exit-" + str(index)
            exits = []
            class Guard:
                def __enter__(guard):
                    return guard
                def __exit__(guard, *args):
                    exits.append(operations._OPERATION_CONTEXT.get().describe())
                    raise error
            def attempt(snapshot, payload, event, bound, resources, target):
                resources.enter_context(Guard())
                return operations.prepared_mutation(self.store, "research.gate_override", payload,
                    lambda records, selected: ([], dict(ok=True)), expected_revision=snapshot.revision,
                    request_id=request_id, _snapshot=snapshot, _event_payload=event)
            with self.subTest(error=type(error).__name__):
                def invoke():
                    return operations.run_current_state(self.store, "research.gate_override", "gate-override", {},
                        request_id=request_id, admit=lambda *args: None, bind=lambda *args: None, attempt=attempt)
                if isinstance(error, Exception):
                    result = invoke()
                else:
                    with self.assertRaises(KeyboardInterrupt) as caught:
                        invoke()
                    self.assertIs(caught.exception, error)
                    result = getattr(error, "operation_result", {})
                original = self.store.committed_request(request_id)["response"]
                self.assertEqual(result["receipt"], original)
                self.assertEqual(len(exits), 1)
                for context in (exits[0], result["operation_context"], result["operation_context"]["attempts"][-1]):
                    self.assertEqual(context["attempt_commit_status"], "committed")
                    self.assertEqual(context["outcome"], "committed")
                    self.assertEqual(context["committed_revision"], original["revision"])
                    self.assertEqual(context["preparations_started"], 1)
                    self.assertEqual(context["retries_used"], 0)
                self.assertIn("cleanup_error", result)
                self.assertNotIn("/private/sentinel/path", json.dumps(result["cleanup_error"]))
                if isinstance(error, ResearchError):
                    self.assertEqual(result["cleanup_error"]["code"], error.code)

    def test_uncertain_completion_survives_source_connection_cleanup_failure(self):
        source = storage.Store(self.root.parent / "source", create=True)
        opened, commit = source._open, storage._commit
        for index, interruption in enumerate((KeyboardInterrupt(), ResearchError("storage_io", "Lost acknowledgement"))):
            interruption._commit_uncertain = True
            request_id = "uncertain-cleanup-" + str(index)
            closes = []
            class Connection:
                def __init__(connection, original):
                    connection.original = original
                def __getattr__(connection, name):
                    return getattr(connection.original, name)
                def close(connection):
                    connection.original.close()
                    closes.append(True)
                    raise OSError("/private/sentinel/path")
            def open_connection(*args, **kwargs):
                return Connection(opened(*args, **kwargs))
            def lost_ack(connection):
                changed = connection.total_changes
                commit(connection)
                if changed:
                    raise interruption
            def attempt(snapshot, payload, event, bound, resources, target):
                connection = resources.enter_context(source._connection())
                connection.execute("SELECT revision FROM metadata").fetchone()
                return operations.prepared_mutation(self.store, "research.gate_override", payload,
                    lambda records, selected: ([], dict(ok=True)), expected_revision=snapshot.revision,
                    request_id=request_id, _snapshot=snapshot, _event_payload=event)
            def invoke():
                return operations.run_current_state(self.store, "research.gate_override", "gate-override", {},
                    request_id=request_id, admit=lambda *args: None, bind=lambda *args: None, attempt=attempt)
            with self.subTest(interruption=type(interruption).__name__):
                with patch.object(source, "_open", side_effect=open_connection), \
                        patch.object(storage, "_commit", side_effect=lost_ack), \
                        self.assertRaises(type(interruption)) as caught:
                    invoke()
                self.assertIs(caught.exception, interruption)
                self.assertEqual(closes, [True])
                context = interruption.operation_context
                for diagnostics in (context, context["attempts"][-1]):
                    self.assertEqual(diagnostics["attempt_commit_status"], "unknown")
                    self.assertEqual(diagnostics["outcome"], "reconciliation_required")
                    self.assertEqual(diagnostics["preparations_started"], 1)
                    self.assertEqual(diagnostics["retries_used"], 0)
                    self.assertIn("original request ID", diagnostics["next_action"])
                cleanup = interruption.cleanup_error
                self.assertEqual(cleanup["code"], "storage_io")
                self.assertNotIn("/private/sentinel/path", json.dumps(cleanup))
                if isinstance(interruption, ResearchError):
                    self.assertEqual(interruption.as_dict()["details"]["cleanup_error"], cleanup)
                original = self.store.committed_request(request_id)["response"]
                self.assertEqual(invoke()["receipt"], original)

    def test_transaction_completion_interrupt_attaches_reconciliation_context(self):
        commit = storage._commit
        for current in (True, False):
            request_id = "interrupted-current" if current else "interrupted-explicit"
            interruption = KeyboardInterrupt()
            def lost_ack(connection):
                changed = connection.total_changes
                commit(connection)
                if changed:
                    raise interruption
            def invoke():
                payload = dict(self.payload, id=request_id)
                if current:
                    return overrides.record_override_current_state(self.store, payload, request_id=request_id,
                        instruction_version=self.version)
                return overrides.record_override(self.store, payload, request_id=request_id,
                    expected_revision=self.store.revision)
            with self.subTest(current=current):
                with patch.object(storage, "_commit", side_effect=lost_ack), self.assertRaises(KeyboardInterrupt) as caught:
                    invoke()
                self.assertIs(caught.exception, interruption)
                self.assertTrue(getattr(interruption, "_commit_uncertain", False))
                context = getattr(interruption, "operation_context", {})
                self.assertEqual(context.get("attempt_commit_status"), "unknown")
                self.assertEqual(context["outcome"], "reconciliation_required")
                self.assertEqual(context["request_id"], request_id)
                self.assertEqual(context["operation"], "research.gate_override")
                self.assertEqual(context["preparations_started"], 1)
                self.assertEqual(context["retries_used"], 0)
                self.assertIn("original request ID", context["next_action"])
                original = self.store.committed_request(request_id)["response"]
                replay = invoke()
                self.assertEqual(replay["receipt"] if current else replay, original)

    def test_marked_rollback_confirmed_conflict_never_reprepares(self):
        error = storage._UncommittedConflict("stale_revision", "Completion unavailable", {}, "commit_revision")
        error.rollback_confirmed = True
        error._commit_uncertain = True
        with patch.object(self.store, "mutate", side_effect=error) as mutate:
            self.assertIs(self.refused("stale_revision", self.current), error)
        context = error.details["operation_context"]
        self.assertEqual(mutate.call_count, 1)
        self.assertEqual(context["attempt_commit_status"], "unknown")
        self.assertEqual(context["outcome"], "reconciliation_required")
        self.assertEqual(context["preparations_started"], 1)
        self.assertEqual(context["retries_used"], 0)
        self.assertIsNone(self.store.committed_request("foreground"))

    def child(self, mode):
        code = """
import json, sqlite3, sys
from pathlib import Path
from research_harness import review_protocol, review_transport
from research_harness.storage import Store
from unittest.mock import patch
root, mode = Path(sys.argv[1]), sys.argv[2]
with patch.object(review_transport, 'send_request', side_effect=AssertionError('No reviewer send')):
    store = Store(root)
    if mode in ('writer', 'reader', 'exclusive'):
        connection = sqlite3.connect(str(root / '.exactory/research.sqlite3'), isolation_level=None)
        assert connection.execute('PRAGMA journal_mode').fetchone()[0] == 'delete'
        connection.execute('BEGIN EXCLUSIVE' if mode == 'exclusive' else 'BEGIN IMMEDIATE' if mode == 'writer' else 'BEGIN')
        connection.execute('SELECT * FROM metadata').fetchall()
        print('ready', flush=True)
        sys.stdin.readline()
        connection.rollback()
        connection.close()
    else:
        print('ready', flush=True)
        sys.stdin.readline()
        revision = store.revision
        receipt = review_protocol.record_attempt(store, dict(id='process-competitor', assignment_id='competitor',
            status='failed', output=None, reason='Offline process barrier', usage=None),
            expected_revision=revision, request_id='process-competitor')
        print(json.dumps(receipt), flush=True)
"""
        process = subprocess.Popen([sys.executable, "-c", code, str(self.root), mode], stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        def cleanup():
            if process.poll() is None:
                process.kill()
            process.communicate(timeout=10)
        self.addCleanup(cleanup)
        self.assertEqual(process.stdout.readline().strip(), "ready")
        return process

    def finish_child(self, process):
        output, errors = process.communicate("go\n", timeout=10)
        self.assertEqual(process.returncode, 0, errors)
        return json.loads(output) if output.strip() else None

    def test_two_process_barrier_before_explicit_preparation(self):
        revision = self.store.revision
        receipt = self.finish_child(self.child("compete"))
        error = self.refused("stale_revision", lambda: overrides.record_override(self.store, self.payload,
            expected_revision=revision, request_id="foreground"))
        self.assertEqual(error.details["operation_context"]["phase"], "before_preparation")
        self.assertEqual(self.store.committed_request("process-competitor")["response"], receipt)

    def test_two_process_barrier_before_current_commit(self):
        child = self.child("compete")
        mutate = self.store.mutate
        receipts = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override" and not receipts:
                receipts.append(self.finish_child(child))
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate", side_effect=barrier):
            result = self.current()
        self.assertEqual(result["operation_context"]["preparations_started"], 2)
        self.assertEqual(self.store.committed_request("process-competitor")["response"], receipts[0])
        self.assertEqual(self.store.committed_request("foreground")["response"], result["receipt"])

    def test_two_process_lock_timeout_preserves_history_and_shared_deadline(self):
        before = self.store.revision
        child = self.child("writer")
        started = time.monotonic()
        with storage.wait_for_store_locks(.05):
            error = self.refused("store_busy", self.current)
        elapsed = time.monotonic() - started
        context = error.details["operation_context"]
        self.assertEqual((context["phase"], context["conflict_kind"]), ("commit", "store_lock"))
        self.assertEqual(context["preparations_started"], 1)
        self.assertLess(elapsed, .8)
        self.finish_child(child)
        self.assertEqual(self.store.revision, before)
        self.assertIsNone(self.store.committed_request("foreground"))

    def test_two_process_read_lock_wait_has_the_same_absolute_deadline(self):
        child = self.child("exclusive")
        with storage.wait_for_store_locks(.04):
            error = self.refused("store_busy", self.current)
        self.assertEqual(error.details["operation_context"]["preparations_started"], 0)
        self.assertEqual(error.details["operation_context"]["phase"], "before_preparation")
        self.finish_child(child)
        self.assertIsNone(self.store.committed_request("foreground"))

    def test_busy_commit_retries_the_same_transaction_without_repreparing(self):
        child = self.child("reader")
        def release():
            child.stdin.write("go\n")
            child.stdin.flush()
        timer = threading.Timer(.1, release)
        timer.start()
        try:
            with storage.wait_for_store_locks(.5), patch.object(storage, "_BUSY_TIMEOUT_SECONDS", .02):
                result = self.current()
        finally:
            timer.join(5)
        child.wait(timeout=10)
        self.assertEqual(child.returncode, 0)
        self.assertEqual(result["operation_context"]["preparations_started"], 1)
        self.assertEqual(self.store.committed_request("foreground")["response"], result["receipt"])


    def test_preview_snapshot_failure_has_before_preparation_diagnostics(self):
        with patch.object(self.store, "_read_preparation", side_effect=ResearchError("store_busy", "Snapshot lock refused")):
            error = self.refused("store_busy", lambda: check_mode.check_current_state_mutation(
                self.store, overrides.record_override_current_state, self.payload,
                request_id="foreground", instruction_version=self.version))
        self.assertEqual(error.details["operation_context"]["phase"], "before_preparation")
        self.assertEqual(error.details["operation_context"]["preparations_started"], 0)

    def test_later_eight_category_control_is_distinct_from_historical_seven(self):
        later = OBLIGATIONS + [dict(code="review_task_pending", explanation="A later controller task remains pending.")]
        with patch.object(cli, "build_gate_report", return_value=dict(obligations=later)):
            result = self.current()
        self.assertEqual(len(CODES), 7)
        self.assertEqual(result["receipt"]["result"]["obligations"], later)

    def test_transactional_replay_is_reported_without_duplicate_effect(self):
        mutate = self.store.mutate
        original = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override" and not original:
                with patch.object(self.store, "mutate", side_effect=mutate):
                    original.append(self.current()["receipt"])
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate", side_effect=barrier):
            result = self.current()
        self.assertEqual(result["receipt"], original[0])
        self.assertEqual(result["operation_context"]["outcome"], "replayed")
        self.assertEqual(self.store.revision, 2)


    def test_domain_validator_cannot_forge_a_retryable_storage_conflict(self):
        def domain_refusal(*args):
            raise ResearchError("review_task_dependency_changed", "Domain admission refused", dict(dependencies=[]))
        with patch.object(overrides, "validate_override_bindings", side_effect=domain_refusal):
            error = self.refused("review_task_dependency_changed", self.current)
        self.assertEqual(error.details["operation_context"]["preparations_started"], 1)
        self.assertEqual(error.details["operation_context"]["phase"], "during_preparation")
        self.assertIsNone(self.store.committed_request("foreground"))

    def test_failed_rollback_requires_reconciliation_and_never_retries(self):
        mutate, open_connection = self.store.mutate, self.store._open
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override":
                self.compete()
            return mutate(operation, *args, **kwargs)
        class Connection:
            def __init__(self, original):
                self.original = original
            def __getattr__(self, name):
                return getattr(self.original, name)
            def rollback(self):
                raise OSError("Rollback acknowledgement unavailable")
        def opened(*args, **kwargs):
            connection = open_connection(*args, **kwargs)
            return Connection(connection) if kwargs.get("writable") else connection
        with patch.object(self.store, "mutate", side_effect=barrier), patch.object(self.store, "_open", side_effect=opened):
            error = self.refused("storage_io", self.current)
        self.assertEqual(error.details["operation_context"]["outcome"], "reconciliation_required")
        self.assertEqual(error.details["operation_context"]["preparations_started"], 1)

    def test_unsafe_or_missing_fallback_is_a_typed_authority_refusal(self):
        path = self.root / ".exactory/unrecorded-overrides.jsonl"
        path.symlink_to(self.root / self.payload["instruction"])
        error = self.refused("current_state_unversioned_authority", self.current)
        self.assertEqual(error.details["reason"], "local_fallback_unreadable")

    def test_cli_flags_select_only_supported_commands_and_preserve_check_mode(self):
        path = self.root / "payload.json"
        path.write_text(json.dumps(self.payload))
        common = ["gate-override", "--workspace", str(self.root), "--file", str(path), "--request-id", "foreground"]
        for arguments in (("--current-state",), ("--expected-revision", "1", "--instruction-sha256", self.version["sha256"])):
            self.refused("invalid_input", lambda: cli.run(cli.build_parser().parse_args(common + list(arguments))))
        args = cli.build_parser().parse_args(common + ["--current-state", "--check", "--instruction-sha256", self.version["sha256"],
                                                      "--instruction-size", str(self.version["size"])])
        before = self.files()
        self.assertFalse(cli.run(args)["preview"]["recorded"])
        self.assertEqual(self.files(), before)
        with patch("sys.stderr"):
            for arguments in (["--current-state", "--expected-revision", "1"], []):
                with self.assertRaises(SystemExit):
                    cli.build_parser().parse_args(common + arguments)


    def test_override_preview_missing_version_is_the_same_typed_refusal_as_a_write(self):
        error = self.refused("gate_override_instruction", lambda: check_mode.check_current_state_mutation(
            self.store, overrides.record_override_current_state, self.payload, request_id="foreground"))
        self.assertEqual(error.details["operation_context"]["preparations_started"], 0)

    def test_preview_external_effect_refusal_retains_its_preparation_phase(self):
        from research_harness.artifacts import _CheckEffectRequired
        with patch.object(cli, "build_gate_report", side_effect=_CheckEffectRequired()):
            error = self.refused("check_unsupported", lambda: check_mode.check_current_state_mutation(
                self.store, overrides.record_override_current_state, self.payload, request_id="foreground",
                instruction_version=self.version))
        self.assertEqual(error.details["operation_context"]["phase"], "during_preparation")

    def test_post_commit_connection_exit_failure_requires_receipt_reconciliation(self):
        open_connection = self.store._open
        class Connection:
            def __init__(self, original):
                self.original = original
            def __getattr__(self, name):
                return getattr(self.original, name)
            def close(self):
                self.original.close()
                raise OSError("Connection exit acknowledgement unavailable")
        def opened(*args, **kwargs):
            connection = open_connection(*args, **kwargs)
            return Connection(connection) if kwargs.get("writable") else connection
        with patch.object(self.store, "_open", side_effect=opened):
            error = self.refused("storage_io", self.current)
        self.assertEqual(error.details["operation_context"]["outcome"], "reconciliation_required")
        self.assertEqual(self.current()["receipt"], self.store.committed_request("foreground")["response"])

    def test_retry_snapshot_cannot_start_domain_preparation_after_the_deadline(self):
        read, mutate = self.store._read_preparation, self.store.mutate
        snapshots = []
        def snapshot(*args):
            result = read(*args)
            snapshots.append(result)
            if len(snapshots) == 2:
                time.sleep(.25)
            return result
        receipts = []
        def barrier(operation, *args, **kwargs):
            if operation == "research.gate_override" and not receipts:
                # The competing operation owns its own preparation, outside this counted hook.
                with patch.object(self.store, "_read_preparation", side_effect=read):
                    receipts.append(self.compete())
            return mutate(operation, *args, **kwargs)
        with storage.wait_for_store_locks(.2), patch.object(self.store, "_read_preparation", side_effect=snapshot), \
                patch.object(self.store, "mutate", side_effect=barrier):
            error = self.refused("stale_revision", self.current)
        self.assertEqual(error.details["operation_context"]["exhausted_limit"], "wait_deadline")
        self.assertEqual(error.details["operation_context"]["preparations_started"], 1)
        self.assertEqual(len(error.details["operation_context"]["attempts"]), 1)
        self.assertTrue(all(item.records is None for item in snapshots))



class ResultAssignmentTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        from test_research_problem_delivery import ProblemDeliveryCase
        from research_harness import review_codex_invocation, review_transport, bar_sources
        from research_harness.evidence import digest
        cls.fixture = ProblemDeliveryCase()
        cls.addClassCleanup(cls.fixture.doCleanups)
        cls.fixture.setUp()
        sentinel = patch.object(review_transport, "send_request", side_effect=AssertionError("No reviewer send"))
        sentinel.start()
        cls.addClassCleanup(sentinel.stop)
        released = patch.object(review_protocol, "NEW_SESSION_RULES", (bar_sources.PROTOCOL_V3,))
        released.start()
        cls.addClassCleanup(released.stop)

        def authored_observation(route, request, credential):
            packet = json.loads(request["input"][0]["content"].removeprefix(review_transport.PACKET_LABEL))
            if "allowed_control" in packet:
                output = {key: packet[key] for key in ("allowed_control", "evidence_control")}
                output["excluded_controls"] = []
            else:
                output = cls.fixture.build_review_output(packet["role"])
            return dict(status="completed", response=cls.fixture.build_provider_response(output), output=output,
                request_digest=digest(request), route_digest=digest(route), runtime=route["runtime"], error=None,
                usage=dict(input_tokens=1000000, output_tokens=12, cost_usd=None, wall_seconds=.001),
                provider_response_id="authored", observed_model=route["model"])

        with patch.object(review_codex_invocation, "observe", side_effect=authored_observation), \
                patch.object(review_protocol, "_observe_https_capacity_probe", side_effect=authored_observation):
            cls.fixture.initialize_problem()
            cls.fixture.record_candidate()
            cls.fixture.observe_bars()
            cls.fixture.record_slate()
            cls.fixture.select_statement(candidate_id="candidate-1")

    def setUp(self):
        import shutil
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name) / "record"
        shutil.copytree(self.fixture.root, self.root)
        self.store = storage.Store(self.root)
        self.payload = dict(id="foreground-result", route_id="route", dossier_id=None, role="result",
                            reviewer_id="first", author_id="problem-author", context={})

    def current(self):
        return review_protocol.record_result_assignment_current_state(self.store, self.payload, request_id="foreground-result")

    def test_idle_full_result_admission_commits_one_scoped_mutation(self):
        before = self.store.revision
        result = self.current()
        receipt = result["receipt"]
        self.assertEqual(receipt["revision"], before + 1)
        self.assertEqual(receipt["result"]["recorded_revision"], before + 1)
        self.assertIsNotNone(receipt["result"]["packet"])
        self.assertEqual(result["operation_context"]["preparations_started"], 1)

    def test_full_result_preview_and_replay_have_zero_effects(self):
        before = {p.relative_to(self.root): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
        result = check_mode.check_current_state_mutation(self.store,
            review_protocol.record_result_assignment_current_state, self.payload, request_id="foreground-result")
        self.assertFalse(result["preview"]["recorded"])
        self.assertEqual({p.relative_to(self.root): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}, before)
        receipt = self.current()["receipt"]
        with patch.object(review_protocol, "_prepare_assignment", side_effect=AssertionError("Replay cannot prepare")):
            replay = self.current()
            checked = check_mode.check_current_state_mutation(self.store,
                review_protocol.record_result_assignment_current_state, self.payload, request_id="foreground-result")
        self.assertEqual(replay["receipt"], receipt)
        self.assertEqual(checked["receipt"], receipt)

    def test_cli_projection_failure_keeps_the_receipt_replayable(self):
        path = self.root / "payload.json"
        path.write_text(json.dumps(self.payload))
        args = cli.build_parser().parse_args(["review-assignment", "--workspace", str(self.root), "--file", str(path),
            "--current-state", "--request-id", "foreground-result"])
        with patch.object(cli, "describe_review_receipt", side_effect=ResearchError("storage_io", "Projection unavailable")):
            result = cli.run(args)
        self.assertIn("projection_error", result)
        self.assertEqual(result["projection_error"], dict(code="storage_io", message="Projection unavailable"))
        self.assertEqual(result["operation_context"]["outcome"], "committed")
        self.assertEqual(self.current()["receipt"], result["receipt"])

    def test_cli_unexpected_projection_error_does_not_expose_internal_paths(self):
        receipt = self.current()["receipt"]
        path = self.root / "payload.json"
        path.write_text(json.dumps(self.payload))
        args = cli.build_parser().parse_args(["review-assignment", "--workspace", str(self.root), "--file", str(path),
            "--current-state", "--request-id", "foreground-result"])
        with patch.object(cli, "describe_review_receipt", side_effect=OSError("/private/sentinel/path")):
            result = cli.run(args)
        self.assertEqual(result["receipt"], receipt)
        self.assertEqual(result["operation_context"]["attempt_commit_status"], "committed")
        self.assertNotIn("/private/sentinel/path", json.dumps(result["projection_error"]))
        self.assertEqual(result["projection_error"]["code"], "projection_failed")
        self.assertEqual(result["projection_error"]["message"], "Receipt projection is unavailable.")
        self.assertEqual(result["projection_error"]["exception_type"], "OSError")

    def put(self, kind, key, value):
        revision = self.store.revision
        return self.store.mutate("fixture", dict(kind=kind, key=key, value=value), lambda tx: tx.put(kind, key, value),
                                 expected_revision=revision, request_id="change-" + str(revision))

    def competitor(self):
        revision = self.store.revision
        return review_protocol.record_assignment(self.store, dict(id="competing-" + str(revision), role="standalone",
            route_id="route", dossier_id=None, reviewer_id="other", author_id="problem-author",
            context=dict(artifact_refs=[ArtifactStore(self.root).put(b"Competing evidence.", "text/plain")])),
            expected_revision=revision, request_id="competing-" + str(revision))

    def test_explicit_unrelated_scoped_commit_stamps_the_actual_revision(self):
        self.payload = dict(self.payload, role="standalone", context=dict(artifact_refs=[
            ArtifactStore(self.root).put(b"Standalone foreground evidence.", "text/plain")]))
        mutate = self.store.mutate_scoped
        receipts = []
        def barrier(operation, *args, **kwargs):
            if operation == "review.assignment" and kwargs["request_id"] == "foreground-result":
                receipts.append(self.competitor())
            return mutate(operation, *args, **kwargs)
        before = self.store.revision
        with patch.object(self.store, "mutate_scoped", side_effect=barrier):
            receipt = review_protocol.record_assignment(self.store, self.payload,
                expected_revision=before, request_id="foreground-result")
        self.assertEqual(receipt["revision"], before + 2)
        self.assertEqual(receipt["result"]["recorded_revision"], before + 2)
        self.assertEqual(self.store.committed_request(receipts[0]["request_id"])["response"], receipts[0])

    def test_result_single_dependency_conflict_uses_a_fresh_preparation(self):
        mutate = self.store.mutate_scoped
        attempts = []
        route = self.store.snapshot()["records"]["review_route"]["route"]
        def barrier(operation, *args, **kwargs):
            if operation == "review.assignment":
                attempts.append(True)
                if len(attempts) == 1:
                    self.put("review_route", "route", route)
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate_scoped", side_effect=barrier):
            result = self.current()
        self.assertEqual(result["operation_context"]["preparations_started"], 2)
        self.assertEqual(result["operation_context"]["attempts"][0]["conflict_kind"], "commit_dependency")
        self.assertEqual(len(attempts), 2)

    def test_result_persistent_dependency_conflicts_have_no_third_preparation(self):
        mutate = self.store.mutate_scoped
        route = self.store.snapshot()["records"]["review_route"]["route"]
        def barrier(operation, *args, **kwargs):
            if operation == "review.assignment":
                self.put("review_route", "route", route)
            return mutate(operation, *args, **kwargs)
        with patch.object(self.store, "mutate_scoped", side_effect=barrier), self.assertRaises(ResearchError) as raised:
            self.current()
        self.assertEqual(raised.exception.code, "review_task_dependency_changed")
        context = raised.exception.details["operation_context"]
        self.assertEqual((context["preparations_started"], context["exhausted_limit"]), (2, "max_preparations"))
        self.assertIsNone(self.store.committed_request("foreground-result"))

    def test_changed_statement_packet_route_capacity_and_head_are_never_accepted_from_old_preparation(self):
        import shutil
        for dependency in ("statement", "packet", "route", "capacity", "head"):
            with self.subTest(dependency=dependency):
                # Each schedule has the same authenticated immutable prerequisites.
                shutil.rmtree(self.root)
                shutil.copytree(self.fixture.root, self.root)
                self.store = storage.Store(self.root)
                mutate = self.store.mutate_scoped
                changed = []
                def barrier(operation, *args, **kwargs):
                    if operation == "review.assignment" and not changed:
                        changed.append(True)
                        records = self.store.snapshot()["records"]
                        if dependency in ("statement", "packet"):
                            row = dict(records["problem_statement"]["statement-1"])
                            row["statement" if dependency == "statement" else "title"] += " Changed target"
                            self.put("problem_statement", "statement-1", row)
                        elif dependency == "route":
                            row = copy.deepcopy(records["review_route"]["route"])
                            row["configuration"]["max_output_tokens"] += 1
                            self.put("review_route", "route", row)
                        elif dependency == "capacity":
                            row = copy.deepcopy(records["review_route_probe"]["probe"])
                            row["usage"]["input_tokens"] = 1
                            row["capacity_evidence"] = None
                            self.put("review_route_probe", "probe", row)
                        else:
                            row = dict(records["review_assignment"]["bar-first"], reassessment_required=True)
                            self.put("review_assignment", "bar-first", row)
                    return mutate(operation, *args, **kwargs)
                with patch.object(self.store, "mutate_scoped", side_effect=barrier), self.assertRaises(ResearchError) as raised:
                    self.current()
                self.assertIn(raised.exception.details["operation_context"]["phase"], ("during_preparation", "commit"))
                self.assertLessEqual(raised.exception.details["operation_context"]["preparations_started"], 2)
                self.assertIsNone(self.store.committed_request("foreground-result"))

    def test_assignment_payload_conflict_precedes_removed_packet_source(self):
        receipt = self.current()["receipt"]
        self.payload["context"] = dict(changed=True)
        with patch.object(review_protocol, "_prepare_assignment", side_effect=AssertionError("No input reopening")), \
                self.assertRaises(ResearchError) as raised:
            self.current()
        self.assertEqual(raised.exception.code, "request_id_conflict")
        self.assertEqual(self.store.committed_request("foreground-result")["response"], receipt)


class ScopedDependencyMatrixTests(unittest.TestCase):
    def test_scoped_predicates_remain_bound_through_current_state_repreparation(self):
        for predicate in ("key", "same_bytes", "absent_key", "absent_kind", "membership", "filtered_transient",
                          "blind_write", "operation_write", "history"):
            with self.subTest(predicate=predicate), tempfile.TemporaryDirectory() as directory:
                store = storage.Store(Path(directory) / "record", create=True)
                def put(kind, key, value):
                    revision = store.revision
                    return store.mutate("fixture", {}, lambda tx: tx.put(kind, key, value),
                        expected_revision=revision, request_id="seed-" + str(revision))
                put("review_attempt", "own", dict(assignment_id="own", status="failed"))
                mutate = store.mutate_scoped
                submissions = []
                def barrier(operation, *args, **kwargs):
                    submissions.append(True)
                    if len(submissions) == 1:
                        if predicate in ("key", "same_bytes"):
                            put("review_attempt", "own", dict(assignment_id="own", status="completed" if predicate == "key" else "failed"))
                        elif predicate in ("absent_key", "absent_kind", "blind_write", "operation_write"):
                            kind = {"absent_key": "review_attempt", "absent_kind": "missing", "blind_write": "accepted",
                                    "operation_write": "literature_operation"}[predicate]
                            put(kind, "foreground", dict(other=True))
                        elif predicate == "filtered_transient":
                            put("review_attempt", "transient", dict(assignment_id="own"))
                            put("review_attempt", "transient", dict(assignment_id="foreign"))
                        else:
                            put("review_attempt", "sibling", dict(assignment_id="foreign"))
                    return mutate(operation, *args, **kwargs)
                def attempt(snapshot, payload, event, bound, resources, target):
                    def prepare(records, value):
                        if predicate in ("key", "same_bytes"):
                            records["review_attempt"]["own"]
                        elif predicate in ("absent_key", "absent_kind"):
                            records.get("review_attempt" if predicate == "absent_key" else "missing", {}).get("foreground")
                        elif predicate == "membership":
                            list(records["review_attempt"])
                        elif predicate == "filtered_transient":
                            storage.read_filtered_records(records, "review_attempt", assignment_id="own")
                        elif predicate == "history":
                            # This historical interface deliberately binds the conservative global revision.
                            records.read_revision()
                        return [("accepted", "foreground", dict(ok=True))], dict(ok=True)
                    return operations.prepared_task_mutation(store, "review.assignment", payload, prepare,
                        expected_revision=snapshot.revision, request_id="foreground", _snapshot=snapshot, _event_payload=event)
                with patch.object(store, "mutate_scoped", side_effect=barrier):
                    result = operations.run_current_state(store, "review.assignment", "review-assignment", dict(role="result"),
                        request_id="foreground", admit=lambda p, v: None, bind=lambda p, v: None, attempt=attempt)
                self.assertEqual(result["operation_context"]["preparations_started"], 2)
                self.assertEqual(result["operation_context"]["attempts"][0]["conflict_kind"], "commit_dependency")
                self.assertEqual(len(submissions), 2)
                self.assertEqual(store.committed_request("foreground")["response"], result["receipt"])


if __name__ == "__main__":
    unittest.main()
