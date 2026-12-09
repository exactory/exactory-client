"""Issued export bytes remain addressable until their exact durable post commits."""

import json
from pathlib import Path
from unittest.mock import patch

from research_harness import problem_claims, problem_delivery, problem_export_history
from research_harness.errors import ResearchError
from research_harness.output_views import render_all
import test_gate_override as override_fixtures
import test_problem_export_history as history_fixtures
from test_research_check_mode import CheckCommandMixin
from test_research_problem_claims import ProblemCase


class OverrideRetentionTests(override_fixtures.OverrideCommandMixin, ProblemCase):
    prepare_problem = history_fixtures.OverrideExportHistoryTests.prepare_problem
    export = history_fixtures.OverrideExportHistoryTests.export
    change_value = history_fixtures.OverrideExportHistoryTests.change_value

    def setUp(self):
        super().setUp()
        self.initialize_problem()
        self.write_instruction()
        self.statement = self.prepare_problem()
        self.record_override(self.build_override(gate='post'))

    def read_bundle(self, directory):
        return {path.name: path.read_bytes() for path in directory.iterdir()}

    def receipt(self, directory):
        relative = directory.resolve().relative_to(self.root.resolve()).as_posix()
        return self.root / problem_export_history.find_export_source_path(relative)

    def payload(self, files, evidence='The simulated service accepted this exact statement.'):
        manifest = json.loads(files['problem-export.json'])
        return dict(id='external-post', problem_id='656c336e-e892-4c47-80d2-a71d022f4116',
                    statement_digest=manifest['statement_digest'],
                    export_digest=problem_delivery.compute_export_digest(files),
                    reason='The owner requested this public post.', evidence=evidence)

    def register_readback(self):
        response = dict(id='656c336e-e892-4c47-80d2-a71d022f4116',
                        statement=self.statement['statement'], status='open')
        (self.root / 'public-readback.json').write_text(json.dumps(response))
        result = self.invoke_command('artifact', dict(id='public-readback', path='public-readback.json',
            media_type='application/json'), check=False, request='readback')
        self.assertEqual(result[0], 0, result[2])
        return json.loads(result[1])['result']['artifact']

    def test_override_readback_retains_all_eight_payloads_until_matching_external_commit(self):
        directory = self.export()
        original = self.read_bundle(directory)
        self.assertEqual(set(original), {'title.txt', 'statement.md', 'criteria.md', 'motivation.md',
            'state.md', 'citations.json', 'citation-refs.json', 'changes-if-resolved.md', 'problem-export.json'})
        receipt = self.receipt(directory).read_bytes()
        evidence = self.register_readback()
        render_all(self.store)
        self.assertTrue(directory.is_dir(), 'Readback registration moved an unposted issued export')
        self.assertEqual(self.read_bundle(directory), original)
        self.assertEqual(self.receipt(directory).read_bytes(), receipt)
        self.assertFalse(self.store.snapshot()['records'].get('problem_post'))
        payload = self.payload(original, evidence)
        posted = self.mutate(problem_claims.record_post_external, payload)['result']
        self.assertEqual(posted['export_digest'], payload['export_digest'])
        self.assertEqual(posted['evidence'], evidence)
        render_all(self.store)
        self.assertFalse(directory.exists())
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertEqual(self.read_bundle(historical), original)
        self.assertEqual(self.receipt(directory).read_bytes(), receipt)

    def test_checks_refusal_interruption_retry_replay_and_conflicting_request(self):
        directory = self.export()
        original = self.read_bundle(directory)
        receipt = self.receipt(directory).read_bytes()
        evidence = self.register_readback()
        payload = self.payload(original, evidence)
        revision = self.store.revision
        checked = self.invoke_command('problem-post-external', payload, revision=revision, request='post-retry')
        self.assert_accepted_check(checked, revision)
        self.assertFalse(self.store.snapshot()['records'].get('problem_post'))
        refused = self.invoke_command('problem-post-external', dict(payload, statement_digest='0' * 64),
                                      check=False, request='refused')
        self.assertEqual(refused[0], 1, refused)
        self.assertEqual(json.loads(refused[2])['error']['code'], 'problem_statement_mismatch')
        before = self.store.snapshot()
        with patch.object(self.store, 'mutate', side_effect=ResearchError('storage_io', 'Interrupted commit')):
            self.assert_error('storage_io', lambda: problem_claims.record_post_external(self.store, payload,
                expected_revision=revision, request_id='post-retry'))
        self.assertEqual(self.store.snapshot(), before)
        self.assertIsNone(self.store.committed_request('post-retry'))
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)
        self.assertEqual(self.receipt(directory).read_bytes(), receipt)
        result = problem_claims.record_post_external(self.store, payload,
            expected_revision=revision, request_id='post-retry')
        render_all(self.store)
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertFalse(directory.exists())
        self.assertEqual(self.read_bundle(historical), original)
        records = self.store.snapshot()['records']
        self.assertEqual(problem_export_history.find_export_authority(self.store.root, records,
            payload['export_digest'], payload['statement_digest'])['source'], 'export')
        self.assertEqual(problem_claims.record_post_external(self.store, payload,
            expected_revision=revision, request_id='post-retry'), result)
        with self.assertRaises(ResearchError) as conflict:
            problem_claims.record_post_external(self.store, dict(payload, reason='Changed recording reason.'),
                expected_revision=revision, request_id='post-retry')
        self.assertEqual(conflict.exception.code, 'request_id_conflict')
        self.assertEqual(self.read_bundle(historical), original)

    def test_mismatched_or_missing_post_identity_never_releases_an_export(self):
        directory = self.export(self.root / 'final/problem/exports/custom/readback')
        original = self.read_bundle(directory)
        original_receipt = self.receipt(directory).read_bytes()
        self.register_readback()
        manifest = json.loads(original['problem-export.json'])
        matching = dict(statement_id=manifest['statement_id'], statement_digest=manifest['statement_digest'],
                        export_digest=problem_delivery.compute_export_digest(original))
        cases = [dict(matching, export_digest='0' * 64), dict(matching, statement_digest='0' * 64),
                 dict(matching, statement_id='other-statement')]
        for key in matching:
            missing = dict(matching)
            del missing[key]
            cases.append(missing)
        for index, post in enumerate(cases):
            with self.subTest(identity=post):
                self.put('problem_post', 'unmatched-' + str(index), post)
                errors = problem_export_history.archive_problem_exports(self.store.root, self.root,
                    self.store.snapshot()['records'], self.artifacts)
                self.assertEqual(errors, {})
                self.assertEqual(self.read_bundle(directory), original)
                self.assertEqual(self.receipt(directory).read_bytes(), original_receipt)
        self.put('problem_post', 'matching-post', dict(matching, id='matching-post'))
        errors = problem_export_history.archive_problem_exports(self.store.root, self.root,
            self.store.snapshot()['records'], self.artifacts)
        self.assertEqual(errors, {})
        historical = self.root / 'final/history/problem/exports/custom/readback'
        self.assertFalse(directory.exists())
        self.assertEqual(self.read_bundle(historical), original)

    def test_matching_post_for_an_older_statement_allows_its_export_to_archive(self):
        directory = self.export()
        original = self.read_bundle(directory)
        self.mutate(problem_claims.record_post_external, self.payload(original))
        self.select_statement(identifier='later-statement', statement='A different statement about every finite construction.')
        render_all(self.store)
        self.assertFalse(directory.exists())
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertEqual(self.read_bundle(historical), original)

    def assert_retained_after(self, change):
        directory = self.export()
        original = self.read_bundle(directory)
        receipt = self.receipt(directory).read_bytes()
        change()
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)
        self.assertEqual(self.receipt(directory).read_bytes(), receipt)
        self.assertFalse(self.store.snapshot()['records'].get('problem_post'))

    def test_changed_statement_retains_the_issued_export(self):
        self.assert_retained_after(lambda: self.select_statement(identifier='changed-statement',
            statement='A different statement about every finite construction.'))

    def test_changed_value_retains_the_issued_export(self):
        self.assert_retained_after(lambda: self.change_value('The scientific evidence has changed.'))

    def test_dropped_authority_retains_bytes_without_granting_export_authority(self):
        def drop_authority():
            override = self.store.snapshot()['records']['gate_override']['override-1']
            self.put('gate_override', 'override-1', dict(override, statement_digest='0' * 64))
        self.assert_retained_after(drop_authority)
        self.assert_error('gate_override_required', self.export)

    def test_unavailable_source_retains_the_issued_export(self):
        def remove_source():
            paths = list((self.root / 'research/sources/objects').rglob('*'))
            self.assertTrue(any(path.is_file() for path in paths))
            for path in paths:
                if path.is_file():
                    path.unlink()
        self.assert_retained_after(remove_source)
        with self.assertRaises(ResearchError):
            self.export()

    def test_nonbinding_change_keeps_original_bytes_and_source_receipt(self):
        self.assert_retained_after(lambda: self.put('unrelated', 'note', {'text': 'An unrelated note.'}))

    def test_custom_destination_outside_managed_tree_remains_addressable_after_post(self):
        directory = self.export(self.root / 'custom-delivery')
        original = self.read_bundle(directory)
        self.register_readback()
        self.mutate(problem_claims.record_post_external, self.payload(original))
        self.change_value('A changed value after posting.')
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)

    def test_matching_post_does_not_move_damaged_foreign_or_symlinked_exports(self):
        import shutil
        directory = self.export()
        original = self.read_bundle(directory)
        copies = {}
        for kind in ('tampered', 'missing', 'extra', 'manifest', 'payload-symlink', 'directory-symlink'):
            target = directory.parent / kind
            if kind == 'directory-symlink':
                target.symlink_to(directory, target_is_directory=True)
            else:
                shutil.copytree(directory, target, copy_function=shutil.copyfile)
                if kind == 'tampered':
                    (target / 'state.md').write_bytes(b'Changed bytes\n')
                elif kind == 'missing':
                    (target / 'state.md').unlink()
                elif kind == 'extra':
                    (target / 'notes.txt').write_bytes(b'Author-owned notes\n')
                elif kind == 'manifest':
                    (target / 'problem-export.json').write_bytes(b'{broken json')
                else:
                    (target / 'state.md').unlink()
                    (target / 'state.md').symlink_to(directory / 'state.md')
                copies[kind] = self.read_bundle(target)
        self.mutate(problem_claims.record_post_external, self.payload(original))
        self.change_value('The complete matching export can now archive.')
        self.assertFalse(directory.exists())
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertEqual(self.read_bundle(historical), original)
        from research_harness import problem_export_history as export_history
        records = self.store.snapshot()['records']
        for kind, files in copies.items():
            target = directory.parent / kind
            with self.subTest(kind=kind):
                self.assertIsNone(export_history.read_problem_export(target, records))
                self.assertTrue(target.is_dir())
                # A dangling symlink must remain a symlink after the real source moves.
                if kind == 'payload-symlink':
                    self.assertTrue((target / 'state.md').is_symlink())
                    files = {name: data for name, data in files.items() if name != 'state.md'}
                    self.assertEqual({name: (target / name).read_bytes() for name in files}, files)
                else:
                    self.assertEqual(self.read_bundle(target), files)
                self.assertFalse((historical.parent / kind).exists())
        self.assertTrue((directory.parent / 'directory-symlink').is_symlink())


    def test_matching_post_preserves_conflict_then_uses_suffix_for_equal_history(self):
        import shutil
        directory = self.export()
        original = self.read_bundle(directory)
        historical = self.root / 'final/history/problem/exports' / directory.name
        historical.mkdir(parents=True)
        (historical / 'notes.txt').write_bytes(b'Author-owned history destination.\n')
        self.mutate(problem_claims.record_post_external, self.payload(original))
        self.register_readback()
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)
        self.assertEqual((historical / 'notes.txt').read_bytes(), b'Author-owned history destination.\n')
        marker = json.loads((self.root / '.exactory/output-views.json').read_bytes())
        self.assertEqual(marker['errors']['final/problem/exports/' + directory.name], 'output_view_conflict')
        # Replace the test-owned conflict with an equal historical bundle.
        (historical / 'notes.txt').unlink()
        historical.rmdir()
        shutil.copytree(directory, historical)
        render_all(self.store)
        self.assertFalse(directory.exists())
        self.assertEqual(self.read_bundle(historical), original)
        self.assertEqual(self.read_bundle(historical.with_name(historical.name + '-2')), original)


class ReviewedRetentionTests(CheckCommandMixin, history_fixtures.ProblemDeliveryCase):
    def setUp(self):
        from research_harness import bar_sources, review_protocol
        released = patch.object(review_protocol, 'NEW_SESSION_RULES', (bar_sources.PROTOCOL_V3,))
        released.start()
        self.addCleanup(released.stop)
        previous_problem = patch.object(review_protocol, 'NEW_PROBLEM_CONTRACTS', ())
        previous_problem.start()
        self.addCleanup(previous_problem.stop)
        super().setUp()
        self.prepare_ready()
        self.record_post_decision()
        self.statement = self.selected

    read_bundle = OverrideRetentionTests.read_bundle
    receipt = OverrideRetentionTests.receipt
    register_readback = OverrideRetentionTests.register_readback
    payload = OverrideRetentionTests.payload

    def export_format(self, format_name):
        records = self.store.snapshot()['records']
        files, manifest = problem_delivery.build_projection(records, self.artifacts,
            include_references=format_name != 'legacy', use_registry=format_name == 'v4')
        return Path(problem_delivery.write_problem_export(self.store, records, files, manifest, None)['destination'])

    def posted_lifecycle(self, format_name):
        directory = self.export_format(format_name)
        original = self.read_bundle(directory)
        receipt = self.receipt(directory).read_bytes()
        evidence_digest = problem_claims.compute_problem_evidence_digest(self.store.snapshot()['records'], self.artifacts)
        self.register_readback()
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)
        self.assertEqual(self.receipt(directory).read_bytes(), receipt)
        self.assertEqual(problem_claims.compute_problem_evidence_digest(self.store.snapshot()['records'], self.artifacts),
                         evidence_digest)
        payload = dict(problem_id='656c336e-e892-4c47-80d2-a71d022f4116', export_directory=str(directory))
        revision = self.store.revision
        checked = self.invoke_command('problem-posted', payload, revision=revision, request='reviewed-post')
        self.assert_accepted_check(checked, revision)
        self.assertEqual(self.read_bundle(directory), original)
        written = self.invoke_command('problem-posted', payload, check=False, revision=revision, request='reviewed-post')
        self.assertEqual(written[0], 0, written[2])
        self.assertEqual(json.loads(written[1])['result']['export_digest'], problem_delivery.compute_export_digest(original))
        self.assertEqual(self.read_bundle(directory), original)
        value = dict(problem_claims.find_value(self.store.snapshot()['records']))
        value.pop('recorded_revision')
        value.pop('accounts_version')
        value.pop('account_delivery_version')
        value['id'] = 'after-reviewed-post'
        self.mutate(problem_claims.record_value, value)
        render_all(self.store)
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertFalse(directory.exists())
        self.assertEqual(self.read_bundle(historical), original)
        replay = self.invoke_command('problem-posted', payload, check=False, revision=revision, request='reviewed-post')
        self.assertEqual(json.loads(replay[1]), json.loads(written[1]))

    def test_ordinary_legacy_export_with_artifact_and_matching_posted_commit(self):
        self.posted_lifecycle('legacy')

    def test_ordinary_v2_export_with_artifact_and_matching_posted_commit(self):
        self.posted_lifecycle('v2')

    def test_ordinary_v4_export_with_artifact_and_matching_posted_commit(self):
        self.posted_lifecycle('v4')

    def test_ordinary_export_supports_matching_external_post(self):
        directory = self.export_format('v4')
        original = self.read_bundle(directory)
        evidence = self.register_readback()
        self.mutate(problem_claims.record_post_external, self.payload(original, evidence))
        # External recording itself does not make an ordinary export stale.
        render_all(self.store)
        self.assertEqual(self.read_bundle(directory), original)
        value = dict(problem_claims.find_value(self.store.snapshot()['records']))
        value.pop('recorded_revision')
        value.pop('accounts_version')
        value.pop('account_delivery_version')
        value['id'] = 'after-external-post'
        self.mutate(problem_claims.record_value, value)
        render_all(self.store)
        self.assertFalse(directory.exists())
        historical = self.root / 'final/history/problem/exports' / directory.name
        self.assertEqual(self.read_bundle(historical), original)
