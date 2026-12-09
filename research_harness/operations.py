"""Prepare domain mutations outside short, nonreentrant Store callbacks.

The domain receipt permits replay before validating today's source selection.
Store remains authoritative for original-result replay, request conflicts and
CAS. Preparation may verify/create immutable artifacts but cannot publish state.
Callbacks only apply the prepared record patch and receipt through Transaction.
"""

from __future__ import annotations

import contextvars
import copy
import json
import time
from contextlib import ExitStack, contextmanager
from functools import wraps
from datetime import date, datetime
import math

from .errors import ResearchError
from .storage import (_canonical, _digest, _PreparedSnapshot, _ScopedPreparation, _text,
                      _UncommittedConflict, observe_mutation_replay, operation_wait_deadline)


_OPERATION_CONTEXT = contextvars.ContextVar("foreground_operation_context", default=None)


class _OperationContext:
    def __init__(self, operation, request_id, revision=None, *, current=False, check=False):
        self.wall, self.cpu = time.monotonic(), time.process_time()
        self.attempts = []
        self.attempt_wall, self.attempt_cpu = self.wall, self.cpu
        self.value = dict(schema="exactory-operation-diagnostics-v1", operation=operation, request_id=request_id,
            mode="current_state" if current else "explicit_revision", check=check, attempt=0,
            max_preparations=1 if check or not current else 2, preparations_started=0, retries_used=0,
            phase="before_preparation", conflict_kind=None, requested_revision=revision, prepared_revision=None,
            observed_revision=None, observed_revision_source=None, committed_revision=None,
            changed_dependencies=None, attempt_commit_status="not_committed", outcome="refused",
            exhausted_limit=None, next_action=None)

    def describe_attempt(self):
        return dict(self.describe(include_attempts=False), wall_seconds=time.monotonic() - self.attempt_wall,
                    cpu_seconds=time.process_time() - self.attempt_cpu)

    def snapshot(self, snapshot):
        self.value.update(prepared_revision=snapshot.revision, observed_revision=snapshot.revision,
                          observed_revision_source="preparation_snapshot")

    def preparing(self):
        self.value.update(phase="during_preparation", conflict_kind=None)
        self.value["preparations_started"] += 1

    def committing(self):
        self.value.update(phase="commit", observed_revision=None, observed_revision_source=None)

    def describe(self, *, include_attempts=True):
        result = dict(self.value, wall_seconds=time.monotonic() - self.wall, cpu_seconds=time.process_time() - self.cpu)
        if include_attempts and self.attempts:
            result["attempts"] = copy.deepcopy(self.attempts)
        return result

    def failure(self, error):
        details = (error.details or {}) if isinstance(error, ResearchError) else {}
        code = error.code if isinstance(error, ResearchError) else None
        phase = self.value["phase"]
        kind = ("commit_validation" if phase == "commit" else
                "prepare_dependency" if phase == "during_preparation" else "input_binding")
        if isinstance(error, _UncommittedConflict):
            kind = error.conflict_kind
        elif code == "store_busy":
            kind = "store_lock"
        elif details.get("reason") == "snapshot_identity_mismatch":
            kind = "commit_identity" if phase == "commit" else "snapshot_identity"
        elif code == "stale_revision" and phase == "before_preparation":
            kind = "prepare_revision"
        elif code == "request_id_conflict":
            kind = "request_identity"
        elif code == "current_state_unsupported_operation":
            kind = "unsupported_operation"
        elif code == "current_state_target_changed":
            kind = "target_binding"
        elif code in ("gate_override_instruction", "current_state_unversioned_authority"):
            kind = "input_binding"
        if (phase == "commit" and (isinstance(error, _UncommittedConflict) or kind == "commit_identity")
                and type(details.get("revision")) is int):
            self.value.update(observed_revision=details["revision"], observed_revision_source="committing_transaction")
        changed = details.get("dependencies")
        if getattr(error, "global_revision_changed", False):
            changed = list(changed or []) + [dict(predicate="global_revision")]
        self.value.update(conflict_kind=kind, changed_dependencies=changed)
        if getattr(error, "_commit_uncertain", False):
            self.value.update(conflict_kind="commit_uncertain", attempt_commit_status="unknown",
                              outcome="reconciliation_required")
            action = "Reconcile the original request ID before any new work."
        elif code == "current_state_target_changed" or details.get("reason") == "input_version_mismatch":
            action = "Inspect the new target or input and use a new request identity if the intended request changes."
        elif code == "current_state_unversioned_authority":
            action = "Inspect and authoritatively resolve the named instruction dependency through the explicit workflow."
        elif code == "current_state_unsupported_operation":
            action = "Inspect current state and use the existing explicit command with --expected-revision."
        elif code == "stale_revision" and self.value["mode"] == "explicit_revision":
            action = "Inspect current state and deliberately prepare a request using the intended revision."
        elif isinstance(error, _UncommittedConflict):
            action = ("Retry the unchanged current-state request after contention subsides."
                      if self.value["mode"] == "current_state" else
                      "Inspect current state and deliberately prepare a request using the intended revision.")
        else:
            action = details.get("recovery", error.message) if isinstance(error, ResearchError) else "Inspect the operation failure."
        self.value["next_action"] = action
        error.operation_context = self.describe()
        if isinstance(error, ResearchError):
            error.details = dict(details, operation_context=error.operation_context)


def _diagnose_explicit(function):
    @wraps(function)
    def invoke(store, operation, payload, prepare, **kwargs):
        inherited = _OPERATION_CONTEXT.get()
        if (inherited is not None and inherited.value["operation"] == operation
                and inherited.value["request_id"] == kwargs.get("request_id")):
            return function(store, operation, payload, prepare, **kwargs)
        context = _OperationContext(operation, kwargs.get("request_id"), kwargs.get("expected_revision"),
                                    check=bool(getattr(store, "_diagnostic_check", False)))
        context.value["attempt"] = 1
        token = _OPERATION_CONTEXT.set(context)
        try:
            return function(store, operation, payload, prepare, **kwargs)
        except BaseException as error:
            if (operation in ("research.gate_override", "review.assignment")
                    and (isinstance(error, ResearchError) or getattr(error, "_commit_uncertain", False))):
                context.failure(error)
            raise
        finally:
            _OPERATION_CONTEXT.reset(token)
    return invoke


def _changed_paths(before, after, path="$"):
    if isinstance(before, dict) and isinstance(after, dict):
        result = []
        for key in sorted(set(before) | set(after)):
            if key not in before or key not in after:
                result.append(path + "." + key)
            else:
                result.extend(_changed_paths(before[key], after[key], path + "." + key))
        return result
    return [] if before == after else [path]


def _cleanup_diagnostic(error):
    return dict(code=error.code if isinstance(error, ResearchError) else "cleanup_failed",
                message="Operation guard cleanup failed.", exception_type=type(error).__name__)


@contextmanager
def _completion_resources():
    uncertain = None
    try:
        with ExitStack() as resources:
            try:
                yield resources
            except BaseException as error:
                # Capture completion failures before a source guard can replace them.
                if getattr(error, "_commit_uncertain", False):
                    uncertain = error
                raise
    except BaseException as error:
        if uncertain is not None and error is not uncertain:
            uncertain.cleanup_error = _cleanup_diagnostic(error)
            if isinstance(uncertain, ResearchError):
                uncertain.details = dict(uncertain.details or {}, cleanup_error=uncertain.cleanup_error)
            raise uncertain from None
        raise


def run_current_state(store, operation, command, payload, *, request_id, instruction_version=None,
                      admit, bind, attempt):
    """Own request identity, input versions, attempts and one storage wait allowance."""
    from .artifacts import _CheckEffectRequired
    from .payload_paths import normalize_payload_paths
    context = _OperationContext(operation, request_id, current=True,
                                check=bool(getattr(store, "_current_state_preview", False)))
    token = _OPERATION_CONTEXT.set(context)
    frozen_target = []

    def target(value):
        value = json.loads(_canonical(value))
        if not frozen_target:
            frozen_target.append(value)
        elif frozen_target[0] != value:
            raise ResearchError("current_state_target_changed", "The prepared authorization target changed; inspect the new scope",
                dict(changed_paths=_changed_paths(frozen_target[0], value),
                     prepared_target_digest=_digest(_canonical(frozen_target[0])), target_digest=_digest(_canonical(value))))

    def replay(event):
        original = store.committed_request(request_id)
        if original is None:
            return None
        if original["operation"] != operation or _canonical(original["payload"]) != _canonical(event):
            raise ResearchError("request_id_conflict", "Request ID was already committed with different inputs",
                                dict(request_id=request_id))
        context.value.update(outcome="replayed", attempt_commit_status="committed",
                             committed_revision=original["response"]["revision"], next_action="Use the original authoritative receipt.")
        return dict(receipt=original["response"], operation_context=context.describe())

    try:
        with operation_wait_deadline() as deadline:
            text(request_id, "Request ID")
            if not isinstance(payload, dict):
                raise ResearchError("invalid_input", "A domain mutation requires a JSON object")
            owned = json.loads(_canonical(payload))
            owned = normalize_payload_paths(store.root, command, owned, check_filesystem=False)
            if instruction_version is not None:
                instruction_version = json.loads(_canonical(instruction_version))
            event = dict(schema="exactory-current-state-request-v1", payload=owned,
                         inputs=dict(owner_instruction=instruction_version))
            original = replay(event)
            if original is not None:
                return original
            admit(owned, instruction_version)
            from .storage import check_command_bounds
            check_command_bounds(owned)
            bound = bind(owned, instruction_version)
            previous_conflict = None
            for index in range(1, context.value["max_preparations"] + 1):
                acknowledged = None
                context.attempt_wall, context.attempt_cpu = time.monotonic(), time.process_time()
                context.value.update(attempt=index, retries_used=index - 1, phase="before_preparation",
                    conflict_kind=None, prepared_revision=None, observed_revision=None, observed_revision_source=None)
                try:
                    if index > 1 and time.monotonic() >= deadline:
                        previous_conflict._retry_deadline_expired = True
                        raise previous_conflict
                    original = replay(event)
                    if original is not None:
                        return original
                    with _completion_resources() as resources:
                        scoped = operation == "review.assignment" and not context.value["check"]
                        snapshot = store._read_scoped_preparation() if scoped else store._read_preparation()
                        resources.callback(lambda: snapshot.release_proof() if snapshot.records is not None else None)
                        context.snapshot(snapshot)
                        if index > 1 and time.monotonic() >= deadline:
                            previous_conflict._retry_deadline_expired = True
                            raise previous_conflict
                        context.preparing()
                        with observe_mutation_replay(operation, request_id) as observation:
                            response = attempt(snapshot, copy.deepcopy(owned), event, bound, resources, target)
                            # Record the destination acknowledgement before any guard can fail on exit.
                            preview = isinstance(response, dict) and response.get("check") == "accepted"
                            context.value.update(outcome="preview_accepted" if preview else "replayed" if observation["replayed"] else "committed",
                                attempt_commit_status="not_committed" if preview else "committed",
                                committed_revision=None if preview else response["revision"],
                                next_action="Inspect the preview." if preview else "Use the authoritative receipt.")
                            acknowledged = {"preview" if preview else "receipt": response}
                    context.attempts.append(context.describe_attempt())
                    return dict(acknowledged, operation_context=context.describe())
                except BaseException as error:
                    if acknowledged is not None:
                        cleanup_error = _cleanup_diagnostic(error)
                        context.attempts.append(context.describe_attempt())
                        result = dict(acknowledged, operation_context=context.describe(), cleanup_error=cleanup_error)
                        if isinstance(error, Exception):
                            return result
                        error.operation_context = result["operation_context"]
                        error.operation_result = result
                        raise
                    if not isinstance(error, ResearchError):
                        raise
                    if getattr(error, "_retry_deadline_expired", False):
                        context.value = {key: value for key, value in error.details["operation_context"].items()
                                         if key not in ("attempts", "wall_seconds", "cpu_seconds")}
                        context.value["exhausted_limit"] = "wait_deadline"
                        raise
                    context.failure(error)
                    context.attempts.append(context.describe_attempt())
                    eligible = (isinstance(error, _UncommittedConflict) and error.rollback_confirmed
                                and not getattr(error, "_commit_uncertain", False))
                    if eligible:
                        exhausted = ("wait_deadline" if time.monotonic() >= deadline else
                                     "max_preparations" if index >= context.value["max_preparations"] else None)
                        if exhausted is None:
                            # Keep refusal evidence without retaining the discarded patch and preparation frames.
                            previous_conflict = error.with_traceback(None)
                            continue
                        context.value["exhausted_limit"] = exhausted
                    context.failure(error)
                    raise
    except _CheckEffectRequired as cause:
        error = ResearchError("check_unsupported", "Check mode cannot prepare external tool effects")
        context.failure(error)
        raise error from cause
    except ResearchError as error:
        context.failure(error)
        raise
    except BaseException as error:
        if getattr(error, "_commit_uncertain", False) and context.value["attempt_commit_status"] != "committed":
            context.failure(error)
            context.attempts.append(context.describe_attempt())
            context.failure(error)
        raise
    finally:
        _OPERATION_CONTEXT.reset(token)


# The JSON type that a refusal names for each Python type of a decoded value.
JSON_TYPE_NAMES = {dict: "object", list: "array", str: "string", type(None): "null",
                   bool: "boolean", int: "number", float: "number"}


def describe_json_type(value):
    """Name the JSON type of a decoded value, or the Python type of any other value."""
    return JSON_TYPE_NAMES.get(type(value), type(value).__name__)


def fields(value, required, optional=(), *, code="invalid_input", path=None):
    if (not isinstance(value, dict) or not set(required) <= value.keys()
            or optional is not None and not value.keys() <= set(required) | set(optional)):
        details = None
        if path is not None:
            received = set(value) if isinstance(value, dict) else set()
            details = {"path": path, "expected_type": "object",
                       "received_type": describe_json_type(value),
                       "missing_fields": sorted(set(required) - received),
                       "unexpected_fields": sorted(received - set(required) - set(optional)) if optional is not None else []}
        raise ResearchError(code, "Expected fields: " + ", ".join(sorted(required)) +
                            ("; optional: " + ", ".join(sorted(optional)) if optional else ""), details)


def text(value, name, *, code="invalid_input"):
    _text(value, name, code)
    return value


def normalized_text(value):
    """Casefolded text with every run of whitespace collapsed to one space, for comparing statements."""
    return " ".join(value.casefold().split())


def strings(value, name, *, nonempty=False, code="invalid_input"):
    if not isinstance(value, list) or nonempty and not value:
        raise ResearchError(code, name + " must be an array" + (" with at least one entry" if nonempty else ""))
    for item in value:
        text(item, name, code=code)
    if len(set(value)) != len(value):
        raise ResearchError(code, name + " cannot contain duplicates")
    return value


def is_finite_number(value):
    """Whether value is an int or a float, not a bool, with a finite float value. An integer beyond the float range
    (about 1.8e308) has none, and math.isfinite raises OverflowError for it."""
    try:
        return type(value) in (int, float) and math.isfinite(value)
    except OverflowError:
        return False


def describe_received_value(name, value):
    """A received value by name for refusal details when it is a boolean or a finite number; any other value, which
    could nest beyond the store's bounds, is named only by the path of the error."""
    return {name: value} if type(value) is bool or is_finite_number(value) else {}


def profile_name(value):
    if value not in ("research", "verification"):
        raise ResearchError("invalid_profile", "Profile must be research or verification")
    return value


def iso_date(value):
    try:
        parsed = date.fromisoformat(value)
        if parsed.isoformat() != value:
            raise ValueError()
        return parsed
    except (TypeError, ValueError) as error:
        raise ResearchError("invalid_input", "Expected an ISO calendar date") from error


def timestamp(value):
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        if parsed.utcoffset() is None:
            raise ValueError()
        return parsed
    except (TypeError, AttributeError, ValueError) as error:
        raise ResearchError("invalid_input", "Expected a timestamp with an explicit timezone") from error


def _read_preparation(store, snapshot=None):
    """Reuse only an internally owned read from this Store; authenticate all other inputs afresh."""
    if isinstance(snapshot, _PreparedSnapshot) and snapshot._store is store and snapshot.records is not None:
        return snapshot
    return store._read_preparation()


@_diagnose_explicit
def prepared_mutation(store, operation, payload, prepare, *, expected_revision, request_id, _snapshot=None,
                      validate_commit=None, _event_payload=None):
    """prepare(records, payload) returns ([(kind, key, value), ...], result).

    Optional validate_commit(transaction, result) checks admission in the same
    serialized write, before applying the prepared patch. It performs no external I/O.
    """
    text(request_id, "Request ID")
    if not isinstance(payload, dict):
        raise ResearchError("invalid_input", "A domain mutation requires a JSON object")
    payload = json.loads(_canonical(payload))
    snapshot = _read_preparation(store, _snapshot)
    context = _OPERATION_CONTEXT.get()
    context.snapshot(snapshot)
    event_payload = payload if _event_payload is None else _event_payload
    if snapshot.has_request(request_id):
        # The Store checks the original operation and payload before invoking a
        # callback, including when the caller supplies the historical revision.
        return store.mutate(operation, event_payload, lambda tx: None,
                            expected_revision=expected_revision, request_id=request_id,
                            _preparation=snapshot.release_proof())
    if type(expected_revision) is not int or expected_revision < 0:
        raise ResearchError("invalid_input", "Expected revision must be a nonnegative integer")
    if snapshot.revision != expected_revision:
        raise ResearchError("stale_revision", "Research state changed; read the current revision before a new mutation",
                            {"expected_revision": expected_revision, "revision": snapshot.revision})
    if context.value["mode"] != "current_state":
        context.preparing()
    changes, result = prepare(snapshot.records, payload)
    runtime = store.describe_runtime()

    def apply(transaction):
        if validate_commit is not None:
            validate_commit(transaction, result)
        for kind, key, value in changes:
            transaction.put(kind, key, value)
        transaction.put("literature_operation", request_id, {"operation": operation, "runtime": runtime})
        return result

    context.committing()
    return store.mutate(operation, event_payload, apply, expected_revision=expected_revision, request_id=request_id,
                        _preparation=snapshot.release_proof())


def find_record(records, kind, identifier):
    """The record of this kind and id, or None. A record key is a text, so an id of another JSON type names no record;
    a command can look up a payload member with it before the member's shape is checked."""
    return records.get(kind, {}).get(identifier) if isinstance(identifier, str) else None


def immutable_record(records, kind, key, value):
    text(key, "Record ID")
    existing = records.get(kind, {}).get(key)
    if existing is not None and existing != value:
        raise ResearchError("record_conflict", "An evidence record ID cannot replace historical content",
                            {"kind": kind, "id": key})
    return kind, key, value


@_diagnose_explicit
def prepared_task_mutation(store, operation, payload, prepare, *, request_id, expected_revision=None, finalize=None,
                           _snapshot=None, validate_commit=None, _event_payload=None):
    """Prepare a tracked task patch; finalize(changes, result, commit_revision) may stamp commit fields."""
    text(request_id, "Request ID")
    if not isinstance(payload, dict):
        raise ResearchError("invalid_input", "A domain mutation requires a JSON object")
    payload = json.loads(_canonical(payload))
    preview = bool(getattr(store, "_current_state_preview", False))
    snapshot_type = _PreparedSnapshot if preview else _ScopedPreparation
    snapshot = (_snapshot if isinstance(_snapshot, snapshot_type) and _snapshot._store is store
                and _snapshot.records is not None else store._read_scoped_preparation())
    context = _OPERATION_CONTEXT.get()
    context.snapshot(snapshot)
    event_payload = payload if _event_payload is None else _event_payload
    if snapshot.has_request(request_id):
        return store.mutate_scoped(operation, event_payload, lambda tx, revision: None,
                                   request_id=request_id, expected_revision=expected_revision,
                                   _preparation=snapshot.release_proof())
    if expected_revision is not None:
        if type(expected_revision) is not int or expected_revision < 0:
            raise ResearchError("invalid_input", "Expected revision must be a nonnegative integer")
        if expected_revision != snapshot.revision:
            raise ResearchError("stale_revision", "Prepare against the expected research revision",
                                {"expected_revision": expected_revision, "revision": snapshot.revision})
    if context.value["mode"] != "current_state":
        context.preparing()
    changes, result = prepare(snapshot.records, payload)
    # Own the prepared values and every write target, including blind writes.
    changes, result = json.loads(_canonical([changes, result]))
    if not preview:
        for kind, key, value in changes:
            snapshot.bind_record(kind, key)
        snapshot.bind_record("literature_operation", request_id)
    write_targets = tuple((kind, key) for kind, key, _ in changes)
    runtime = store.describe_runtime()

    def apply(transaction, revision):
        current_changes, current_result = changes, result
        if finalize is not None:
            current_changes, current_result = finalize(current_changes, current_result, revision)
            if tuple((kind, key) for kind, key, _ in current_changes) != write_targets:
                raise ResearchError("invalid_preparation", "Commit finalization cannot change prepared write targets")
        if validate_commit is not None:
            validate_commit(transaction, current_result, revision)
        for kind, key, value in current_changes:
            transaction.put(kind, key, value)
        transaction.put("literature_operation", request_id, {"operation": operation, "runtime": runtime})
        return current_result

    context.committing()
    if preview:
        revision = snapshot.revision
        return store.mutate(operation, event_payload, lambda tx: apply(tx, revision + 1), request_id=request_id,
                            expected_revision=revision, _preparation=snapshot.release_proof())
    return store.mutate_scoped(operation, event_payload, apply, request_id=request_id, expected_revision=expected_revision,
                               _preparation=snapshot.release_proof())
