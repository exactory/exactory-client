"""Diagnostic mutation preparation over one authenticated, non-writing view."""

from __future__ import annotations

import copy

from .artifacts import _CheckEffectRequired, _StagedArtifacts
from .errors import ResearchError
from .storage import (Transaction, _canonical, _check_stored_bounds, _digest, _encode_mutation_input,
                      _encode_record_change, _load, _read_original_response, _text, check_command_bounds)


class _CheckComplete(BaseException):
    def __init__(self, response):
        self.response = response


class _CheckTransaction(Transaction):
    def __init__(self, records, revision):
        super().__init__(None, revision=revision)
        self._owned_records = records
        self._overlay = {}

    def get(self, kind, key):
        self._check(kind)
        _text(key, "Record key")
        return copy.deepcopy(self._overlay.get(kind, {}).get(key, self._owned_records.get(kind, {}).get(key)))

    def records(self, kind):
        self._check(kind)
        return copy.deepcopy(dict(self._owned_records.get(kind, {}), **self._overlay.get(kind, {})))

    def read_creation_revision(self, kind, key):
        self._check(kind)
        _text(key, "Record key")
        read = getattr(self._owned_records, "read_creation_revision", None)
        created = read(kind, key) if read is not None else None
        if created is None and key in self._overlay.get(kind, {}):
            return self._revision + 1
        return created

    def put(self, kind, key, value):
        self._check(kind)
        encoded = _encode_record_change(key, value)
        self._overlay.setdefault(kind, {})[key] = _load(encoded, dict)


class _CheckingStore:
    """Supply the same preparation interface with no persistent effect methods."""

    def __init__(self, store, request_id):
        self.root = store.root
        self._store = store
        self._snapshot = None
        self._request_id = request_id
        self._diagnostic_check = True
        self._artifacts = _StagedArtifacts(self.root)

    def read_revision(self):
        return self._read_preparation().revision

    revision = property(read_revision)

    def read_snapshot(self):
        self._read_preparation()
        return {"revision": self.revision, "records": self._records}

    snapshot = read_snapshot

    def _read_preparation(self):
        if self._snapshot is None:
            self._snapshot = self._store._read_preparation(self._request_id)
            self._snapshot._store = self
            self._records = self._snapshot.records
        return self._snapshot

    def build_artifact_store(self):
        return self._artifacts

    def describe_runtime(self):
        return self._store.describe_runtime()

    def read_committed_request(self, request_id):
        _text(request_id, "Request ID")
        if request_id != self._request_id:
            raise ResearchError("check_unsupported", "Check mode cannot prepare an operation requiring staged commits")
        original = self._read_preparation()._original_request
        if original is None:
            return None
        return {"operation": original["operation"], "payload": _load(original["payload"], dict),
                "response": _load(original["response"], dict)}

    committed_request = read_committed_request

    def mutate_serialized(self, operation, payload, apply, *, request_id):
        """A check answers the committed request of a write at the revision of the write lock, such as the admission
        of an acquisition. A new one belongs to a command with external effects, which a check does not prepare."""
        if request_id != self._request_id:
            raise ResearchError("check_unsupported", "Check mode cannot prepare an operation requiring staged commits")
        encoded_payload = _encode_mutation_input(operation, payload, apply, 0, request_id)
        self._read_preparation()
        original = _read_original_response(self._snapshot._original_request, operation, encoded_payload, request_id)
        if original is None:
            raise ResearchError("check_unsupported", "Check mode cannot run commands with external or recovery effects")
        raise _CheckComplete(original)

    def mutate(self, operation, payload, apply, *, expected_revision, request_id, _preparation=None):
        if request_id != self._request_id or operation == "workspace.probe_artifact_intent":
            raise ResearchError("check_unsupported", "Check mode cannot prepare an operation requiring staged commits")
        encoded_payload = _encode_mutation_input(operation, payload, apply, expected_revision, request_id)
        self._read_preparation()
        original = _read_original_response(self._snapshot._original_request, operation, encoded_payload, request_id)
        if original is not None:
            if operation == 'fulltext.import':
                from .acquisition import _read_recorded_result
                original = _read_recorded_result(self, original, request_id)
            raise _CheckComplete(original)
        _check_stored_bounds(payload)
        transaction = _CheckTransaction(self._records, self.revision)
        try:
            result = apply(transaction)
            _check_stored_bounds(result)
            _canonical(result)
        finally:
            transaction._active = False
        snapshot_digest = _digest(_canonical({"database": self._snapshot._identity, "revision": self.revision,
                                              "history": self._snapshot._fingerprint.hex()}))
        response = {"check": "accepted", "revision": self.revision, "recorded": False,
                              "operation": operation, "payload_digest": _digest(encoded_payload),
                              "snapshot_digest": snapshot_digest, "artifact_digests": self._artifacts.read_digests()}
        if operation == 'review.assignment' and 'capacity_plan' in result and result.get('reading_chain'):
            # A turn of a reading chain states the forecast over the inputs that remain, from its result below, or
            # here for a replacement turn, whose result holds none.
            from .openness_reading_v7 import describe_turn_forecast
            from .review_route_capacity import read_chain_capacity_plan
            response['capacity_plan'] = read_chain_capacity_plan(self._artifacts, result)
            if 'capacity_forecast' not in result:
                response['capacity_forecast'] = describe_turn_forecast(self._records, self._artifacts, result)
        elif operation == 'review.assignment' and 'capacity_plan' in result:
            from .review_route_capacity import describe_assignment_capacity
            response.update(describe_assignment_capacity(self._records, self._artifacts, result))
        if operation == 'review.assignment' and 'session_admission' in result:
            response['session_admission'] = result['session_admission']
        if operation == 'review.assignment' and 'protocol_selection' in result:
            response['protocol_selection'] = result['protocol_selection']
        if operation == 'review.assignment':
            response.update({key: result[key] for key in ('carried_selection', 'carried_readings') if key in result})
        if operation == "literature.search":
            response.update(result)
        if operation == 'literature.bundle' and 'warnings' in result:
            response['warnings'] = result['warnings']
        if operation == 'fulltext.import':
            response.update({key: result[key] for key in ('availability', 'extraction_status', 'extraction',
                                                          'visual_inspection_required', 'pending')})
        if operation == "research.gate_override" and not getattr(self, "_current_state_preview", False):
            from .overrides import describe_override_write_authorities, read_unrecorded_overrides
            authorities = describe_override_write_authorities(self._records,
                read_unrecorded_overrides(self.root) or [], result, self._artifacts)
            if authorities:
                response["write_authorities"] = authorities
        if operation == 'review.assignment' and 'reading_chain_admission' in result:
            response.update({key: result[key] for key in
                ('reading_chain_admission', 'capacity_forecast', 'capacity_warning', 'diagnostics')})
        if operation == 'review.assignment' and result.get('packet') is not None:
            from .review_single_request import describe_assignment_delivery
            response['review_delivery'] = describe_assignment_delivery(self._records, self._artifacts, result)
        if operation == 'problem.forming_import':
            from .problem_forming_import import describe_import_size
            response['size_report'] = describe_import_size(self._records, self._artifacts, result)
        if getattr(self, "_current_state_preview", False):
            return response
        raise _CheckComplete(response)


def check_fulltext_import(store, payload, *, expected_revision, request_id):
    """Run local supplied-file preparation using only the checking store's staged artifacts."""
    from .acquisition import read_fulltext_import, prepare_fulltext_import, _refuse_revision_ahead
    from .operations import fields
    fields(payload, ('identifier', 'file', 'origin'), ('extraction_options',))
    value, data, media_type = read_fulltext_import(store.root, **payload)
    result = {}
    if store.committed_request(request_id) is None:
        snapshot = store.snapshot()
        if type(expected_revision) is not int or expected_revision < 0:
            raise ResearchError('invalid_input', 'Expected revision must be a nonnegative integer')
        _refuse_revision_ahead(expected_revision, snapshot['revision'] + 1)
        _, capture, pending = prepare_fulltext_import(snapshot, store.build_artifact_store(), value, data,
                                                      media_type, request_id=request_id)
        result = {key: capture[key] for key in ('availability', 'extraction_status', 'extraction',
                                               'visual_inspection_required')}
        result['pending'] = pending
    return store.mutate('fulltext.import', value, lambda transaction: result,
                        expected_revision=expected_revision, request_id=request_id)


def check_current_state_mutation(store, operation, payload, *, request_id, instruction_version=None):
    """One authenticated ordinary view and staged artifacts, without a scoped write proof."""
    checking = _CheckingStore(store, request_id)
    checking._current_state_preview = True
    from .overrides import record_override_current_state
    kwargs = dict(request_id=request_id)
    if instruction_version is not None or operation is record_override_current_state:
        kwargs["instruction_version"] = instruction_version
    try:
        return operation(checking, payload, **kwargs)
    except _CheckEffectRequired as error:
        raise ResearchError("check_unsupported", "Check mode cannot prepare external tool effects") from error


def check_mutation(store, operation, payload, *, expected_revision, request_id, bounded_payload, replay=None,
                   prepare_payload=None):
    checking_store = _CheckingStore(store, request_id)
    within_bounds = True
    try:
        check_command_bounds(bounded_payload)
    except ResearchError:
        if checking_store.committed_request(request_id) is None:
            raise
        within_bounds = False
    if prepare_payload is not None and within_bounds:
        payload = prepare_payload(checking_store, payload)
    if replay is not None:
        if checking_store._read_preparation()._original_request is None:
            raise ResearchError("check_unsupported", "Check mode cannot run commands with external or recovery effects")
        operation = replay
    try:
        operation(checking_store, payload, expected_revision=expected_revision, request_id=request_id)
    except _CheckComplete as completion:
        from .overrides import describe_override_write_authorities, read_unrecorded_overrides, record_override
        if operation is record_override and "result" in completion.response:
            authorities = describe_override_write_authorities(checking_store._records,
                read_unrecorded_overrides(checking_store.root) or [], completion.response["result"],
                checking_store._artifacts)
            if authorities:
                return dict(completion.response, write_authorities=authorities)
        return completion.response
    except _CheckEffectRequired as error:
        raise ResearchError("check_unsupported", "Check mode cannot prepare external tool effects") from error
    raise ResearchError("check_unsupported", "Check mode requires one prepared mutation")
