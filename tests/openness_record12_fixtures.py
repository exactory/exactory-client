"""One command-built record-12 cut per process, with isolated writable consumers."""
from __future__ import annotations

from test_openness_carried_integration import (
    CarriedIntegrationSupport,
    OpennessReadingCase,
    Path,
    ResearchError,
    StoredSelectionIntegrationTests,
    capacity,
    check_mutation,
    copy,
    digest,
    functools,
    hashlib,
    json,
    patch,
    protocol,
    reading,
    serialize_record,
    shutil,
    tempfile,
    v7,
)


class Record12ShapeCase(OpennessReadingCase):
    """The two earlier chains retain the cut's turns, units and output counts.

    Only synthetic material is used. Content and legacy delivery widths are
    scaled by one quarter; JSON envelopes retain their released representation.
    The partition helper fixes the fixture's paragraph boundaries and turn
    groups. The released continuity verifier still checks every delivery,
    request, response, excerpt, passage and original-search reconstruction.
    """
    reading_protocol = None
    historical_v5 = True
    route_model = 'gpt-6-astra'
    route_output_tokens = 128000
    shape_scale = 0.25
    # The members of a built cut that its users read; a copy of the store holds the rest.
    CUT_STATE = ('shape', 'text_sizes', 'versions', 'texts', 'selected', 'searches', 'search', 'shape_search_ids',
                 'shape_reading_names', 'shape_spans', 'shape_packets', 'shape_observations', 'old_records',
                 'older_native', 'stopped_native', 'native', 'sequence', 'shape_input_limit')
    answer_v7 = CarriedIntegrationSupport.answer_v7
    finish_chain = CarriedIntegrationSupport.finish_chain
    read_selection_context = StoredSelectionIntegrationTests.read_selection_context
    verify_stored = StoredSelectionIntegrationTests.verify_stored

    @staticmethod
    def read_shape():
        return json.loads((Path(__file__).parent / 'fixtures/record12_cut_shape.json').read_text())

    @classmethod
    def scale_size(cls, value):
        return max(1, round(value * cls.shape_scale))

    @staticmethod
    def build_filler(length):
        phrase = 'Synthetic material %06d. '
        return ''.join(phrase % number for number in range(length // len(phrase % 0) + 1))[:length]

    def build_text(self, number):
        from openness_reading_fixtures import build_theorem
        deliveries = self.read_shape()['chains'][0]['turns']
        length = sum(self.scale_size(row[3]) for turn in deliveries for row in turn['d']
                     if row[0] == 'T' and row[4] == 'text-%02d' % number)
        head = 'Paper %d opening line.\n' % number + build_theorem(number) + '\n\n'
        tail = 'References: none.'
        return head + self.build_filler(length - len(head) - len(tail)) + tail

    def record_searches(self):
        # The old chain knows the final ten searches and only the first 28
        # decisive works. The stopped chain later binds all twenty searches.
        self.selected = self.select_statement(identifier='shape-statement', candidate_id='candidate-1',
            neighbours=['Neighbouring bounded statement %d.' % number for number in range(1, 10)])
        self.shape_search_ids = {}
        return self.record_search_group(11)

    def pad_json_string(self, value, container, key, target):
        difference = target - len(serialize_record(value))
        self.assertGreaterEqual(difference, 0, 'shape: scaled record must hold its JSON envelope')
        container[key] += self.build_filler(difference)
        self.assertEqual(len(serialize_record(value)), target)

    def record_search_group(self, first):
        from research_harness.acquisition import import_response
        from research_harness.literature import record_search
        shape = self.read_shape()
        shared_turn = shape['chains'][0]['turns'][27 if first == 1 else 28]
        sizes = [self.scale_size(row[3]) for row in shared_turn['d']]
        query = ('Synthetic group %d query. ' % first).ljust(sizes[1] - 4, 'q')
        found = self.versions if first == 1 else self.versions[:28]
        data = dict(query=query, results=[dict(id=work, title='Synthetic mathematical source') for work in found])
        self.sequence += 1
        captured = import_response(self.store, 'mcp', json.dumps(data).encode(),
            source_url='https://example.org/shape-search', captured_at='2026-10-15T12:00:00Z',
            media_type='application/json', mappings=[dict(id='/results/%d/id' % index,
                title='/results/%d/title' % index) for index in range(len(found))],
            expected_revision=self.store.revision, request_id='shape-capture-%d' % self.sequence)
        identifier = 'shape-search-%02d' % first
        self.mutate(record_search, dict(id=identifier, profile='research', purpose='direct',
            question=self.selected['statement'], scope=self.selected['statement'], queries=[query],
            responses=[dict(source_id=captured['source_ids'][0], query=query,
                query_locator=dict(kind='json', pointer='/query', value=query), results_pointer='/results')],
            captured_at='2026-10-15T12:00:00Z', found_work_ids=list(found), verdict='nothing-new',
            cited_work_ids=[], dispositions=[dict(work_id=work, disposition='relevant',
                reason='The exact finite example is relevant.') for work in found], resolved=[],
            impact='Evidence for the declared bounded formulation.', gaps=[], hits_per_query=40))
        base = self.store.snapshot()['records']['literature_search'][identifier]
        self.pad_json_string(base['dispositions'], base['dispositions'][0], 'reason', sizes[0])
        self.pad_json_string(base['queries'], base['queries'], 0, sizes[1])
        base['responses'][0]['shape_padding'] = ''
        self.pad_json_string(base['responses'], base['responses'][0], 'shape_padding', sizes[2])
        scope = 'Synthetic search scope. '
        base['scope'] = scope + 's' * (sizes[3] - len(serialize_record(scope)))
        result = []
        formulations = [self.selected['statement']] + self.selected['neighbours']
        for offset, formulation in enumerate(formulations):
            ordinal = first + offset
            row = copy.deepcopy(base)
            row['id'] = base['id'] if offset == 0 else 'shape-search-%02d' % ordinal
            row['question'] = formulation
            row['impact'] = ('The finite examples do not settle this formulation. '
                'Supporting readings shape-support-1 and shape-support-2.' if first == 1 else
                'The first 28 finite examples do not settle this formulation.')
            # Both chains quote the same final ten residuals; count a part once.
            lengths = {}
            for chain in shape['chains']:
                for turn in chain['turns']:
                    for delivery in turn['d']:
                        if delivery[0] == 'R' and delivery[4] == 'search-%02d' % ordinal:
                            lengths[delivery[1]] = self.scale_size(delivery[3])
            target = sum(lengths.values())
            envelope = dict(record_id=row['id'], search_digest='0' * 64,
                fields={key: value for key, value in row.items()
                        if key not in ('dispositions', 'queries', 'responses', 'scope')},
                shared_fields={key: '0' * 64 for key in ('dispositions', 'queries', 'responses', 'scope')})
            difference = target - len(serialize_record(envelope))
            self.assertGreaterEqual(difference, 0, 'shape: residual envelope fits its scaled material')
            row['impact'] += self.build_filler(difference)
            self.put('literature_search', row['id'], row)
            self.shape_search_ids[row['id']] = ordinal
            result.append(row)
        return result

    @classmethod
    def build_fixture(cls):
        """Build a reusable authenticated cut; the caller releases doCleanups."""
        import os
        directory = os.environ.get('EXACTORY_RECORD12_SAVED_DIRECTORY')
        if directory:
            return cls.read_fixture_report(directory)
        fixture = cls()
        fixture._building_shape = True
        try:
            fixture.setUp()
        except BaseException:
            fixture.doCleanups()
            raise
        return fixture

    @classmethod
    def read_fixture_report(cls, directory):
        """Reauthenticate a saved synthetic cut for another interpreter's checks."""
        fixture = cls()
        try:
            state = json.loads((Path(directory) / 'state.json').read_text())
            fixture.assertEqual(state['shape'], cls.read_shape(), 'shape: saved cut uses Appendix A')
            fixture.install_cut(Path(directory) / 'store', state)
            fixture.shape_packets = {}
            for chain, count in (('older-1', 44), ('stopped', 57)):
                for number in range(1, count + 1):
                    identifier = chain if number == 1 else '%s-%d' % (chain, number)
                    fixture.shape_packets[chain, number] = fixture.read_packet(identifier)
            fixture.assert_cut_shape()
            return fixture
        except BaseException:
            fixture.doCleanups()
            raise

    @classmethod
    def load_cut(cls):
        """A case that holds a writable copy of the one build of this process (build_record12_cut), with the
        runtime and the context of the shape installed as the build left them. The caller releases doCleanups."""
        built = build_record12_cut()
        fixture = cls()
        try:
            fixture.install_cut(built['store'], built['state'])
            return fixture
        except BaseException:
            fixture.doCleanups()
            raise

    def install_cut(self, store, state):
        """Copy a built store into this case's own root, take a copy of the built state, and install the runtime and
        the context of the shape."""
        from codex_route_fixtures import install_codex_runtime
        from literature_fixtures import LiteratureCase
        from research_harness.storage import Store
        LiteratureCase.setUp(self)
        shutil.rmtree(self.root)
        shutil.copytree(store, self.root)
        self.store = Store(self.root)
        self.artifacts = self.store.build_artifact_store()
        for name, value in state.items():
            setattr(self, name, copy.deepcopy(value))
        self.historical_v5 = False
        self.shape_quotes = {}
        install_codex_runtime(self)
        self.install_shape_runtime()
        self.install_shape_context()

    @classmethod
    def setUpClass(cls):
        # Each test mutates its own complete filesystem clone, including the store's event history, of a copy of the
        # one build of this process. The last cleanup checks that the build kept its bytes.
        import os
        import time
        started = time.monotonic()
        cls.shape_template = cls.load_cut()
        cls.addClassCleanup(check_record12_cut_unchanged)
        cls.addClassCleanup(cls.shape_template.doCleanups)
        directory = os.environ.get('EXACTORY_RECORD12_REPORT_DIRECTORY')
        if directory:
            cls.shape_template.write_fixture_report(directory)
            print('SHAPE_BUILD_SECONDS %.3f' % (time.monotonic() - started), flush=True)
            print('SHAPE_SCALE %s INPUT_LIMIT %s' % (cls.shape_template.shape_scale,
                cls.shape_template.shape_input_limit), flush=True)
            cls.addClassCleanup(lambda: print('SHAPE_CLASS_SECONDS %.3f' % (time.monotonic() - started), flush=True))

    def write_fixture_report(self, directory):
        """Preserve the synthetic cut only for an explicitly requested measurement."""
        destination = Path(directory).resolve()
        if getattr(self, '_fixture_report_directory', None) != str(destination):
            destination.mkdir(parents=True)
            shutil.copytree(self.root, destination / 'store')
            self._fixture_report_directory = str(destination)
        names = ('shape', 'text_sizes', 'versions', 'texts', 'selected', 'searches', 'search',
            'shape_search_ids', 'shape_reading_names', 'shape_spans', 'shape_observations',
            'old_records', 'older_native', 'stopped_native', 'native', 'sequence', 'shape_input_limit')
        (destination / 'state.json').write_text(json.dumps({name: getattr(self, name) for name in names if hasattr(self, name)}))

    def clone_shape_fixture(self):
        from literature_fixtures import LiteratureCase
        from research_harness.storage import Store
        LiteratureCase.setUp(self)
        shutil.rmtree(self.root)
        template = self.shape_template
        shutil.copytree(template.root, self.root)
        self.store = Store(self.root)
        self.artifacts = self.store.build_artifact_store()
        for name in self.CUT_STATE:
            setattr(self, name, copy.deepcopy(getattr(template, name)))
        self.historical_v5 = False

    def setUp(self):
        if not getattr(self, '_building_shape', False):
            self.clone_shape_fixture()
            return
        self.shape = self.read_shape()
        self.text_sizes = tuple(self.scale_size(row[2]) for row in self.shape['inventory'] if row[1] == 'fulltext')
        super().setUp()
        self.limit_input(1300000)
        self.shape_spans = {}
        self.shape_packets = {}
        self.shape_quotes = {}
        self.install_shape_runtime()
        self.pad_shape_records()
        self.older_native = self.export(name='shape-older-export', assignment_id='older-1')
        self.install_shape_spans(self.older_native)
        self.run_shape_chain('older-1', self.older_native, self.shape['chains'][1])
        new_searches = self.record_search_group(1)
        self.searches = new_searches + self.searches
        self.search = self.searches[0]
        self.stopped_native = self.export(name='shape-stopped-export', assignment_id='stopped')
        self.install_shape_spans(self.stopped_native)
        self.run_shape_chain('stopped', self.stopped_native, self.shape['chains'][0])
        self.old_records = copy.deepcopy(self.store.snapshot()['records'])
        self.calibrate_shape_capacity()
        self.historical_v5 = False
        self.install_shape_context()
        self.native = self.export(name='shape-new-export', assignment_id='new')
        # Preserve the authenticated cut before diagnostic assertions, so a
        # measurement run can inspect a refusal without rerunning101commands.
        import os
        directory = os.environ.get('EXACTORY_RECORD12_REPORT_DIRECTORY')
        if directory:
            self.write_fixture_report(directory)
        self.assert_cut_shape()

    def install_shape_context(self):
        """Restore the same route limit, measured profile and v7 activation."""
        from test_review_output_profile import build_row
        priors = [build_row(level=None, thinking=1000, count=8),
                  build_row(kind='final', level=None, thinking=1000, count=8)]
        for patcher in (patch.object(protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', self.shape_input_limit),
                        patch.object(capacity, 'read_profile_priors', return_value=priors),
                        patch.object(reading, 'NEW_PROBLEM_CHAIN_PROTOCOLS', (v7.PROTOCOL, reading.PROTOCOL_V6))):
            patcher.start()
            self.addCleanup(patcher.stop)

    def calibrate_shape_capacity(self):
        """Set the current route one character below its actual mandatory final floor."""
        reports = []
        original = reading.preflight_final_input

        def capture_preflight(*args, **kwargs):
            result = original(*args, **kwargs)
            reports.append(result)
            return result

        payload = dict(id='stopped-58', route_id='route', dossier_id=None, role='native_math',
            reviewer_id='openness-reviewer', author_id='problem-author',
            context=dict(native_packet=self.stopped_native, prior_assignment_id='stopped-57'))
        with patch.object(protocol.transport, 'CODEX_INPUT_LIMIT_CHARS', 1300000), patch.object(
                reading, 'preflight_final_input', new=capture_preflight):
            check_mutation(self.store, protocol.record_assignment, payload, expected_revision=self.store.revision,
                request_id='shape-capacity-calibration', bounded_payload=payload)
        self.shape_input_limit = reports[-1]['input_characters'] - 1

    def install_shape_runtime(self):
        from functools import lru_cache
        from research_harness import review_excerpts
        normalize = lru_cache(maxsize=512)(review_excerpts.normalize_with_offsets)
        from research_harness import review_request_evaluation, review_request_fit
        measure_string = lru_cache(maxsize=8192)(review_request_fit._measure_string)
        original_request = review_request_evaluation.request_for_order
        requests = {}
        def build_request(evaluation, route, prompt, packet, history, order, *, policy=None):
            # Memoize a pure computation across these many command evaluations.
            # The full actual inputs, their object order and the route limit
            # are the key. Authentication and artifact reads are never cached.
            key = hashlib.sha256(json.dumps([route, prompt, packet, list(history), list(order), policy,
                protocol.transport.local_input_limit(route)], ensure_ascii=False, separators=(',', ':')).encode()).digest()
            if key not in requests:
                value = original_request(evaluation, route, prompt, packet, history, order, policy=policy)
                requests[key] = json.dumps(value, ensure_ascii=False, separators=(',', ':'))
            return json.loads(requests[key])
        self.original_build_turn = reading._build_reading_turn
        original_spans = review_excerpts.compute_part_spans
        def compute_spans(content, segment_size=None):
            return self.shape_spans.get(hashlib.sha256(content.encode()).hexdigest(),
                original_spans(content, segment_size))
        for patcher in (patch.object(review_request_evaluation, 'request_for_order', new=build_request),
                        patch.object(review_request_fit, '_measure_string', new=measure_string),
                        patch.object(review_excerpts, 'normalize_with_offsets', new=normalize),
                        patch.object(review_excerpts, 'TURN_FULLTEXT_CHARACTERS', self.scale_size(120000)),
                        patch.object(review_excerpts, 'compute_part_spans', new=compute_spans),
                        patch.object(reading, '_build_reading_turn', new=self.build_shape_turn)):
            patcher.start()
            self.addCleanup(patcher.stop)

    def export(self, priority=(), name='openness-packet', assignment_id='turn-1'):
        from research_harness.problem_openness import export_openness
        if self.historical_v5:
            from openness_legacy_fixtures import export_as_0_85_3
            export_openness = export_as_0_85_3
        minimum = dict(searches=[dict(formulation=search['question'], search_id=search['id'])
            for search in self.searches], settling_work_id=None, duplicate_resolutions=[])
        if priority:
            minimum['text_priority'] = list(priority)
        return export_openness(self.store, dict(assignment_id=assignment_id,
            reviewer_id='openness-reviewer', minimum=minimum), self.root / name)['native_packet']

    def pad_shape_records(self):
        # Two nondecisive complete readings occur only as citations of searches.
        for number in (1, 2):
            self.record_full_reading(note_id='shape-support-%d' % number, number=100 + number)
        records = self.store.snapshot()['records']
        older_ids = sorted(row['id'] for row in records['reading'].values()
                           if row['id'].startswith('read-') and row['version_id'] != self.versions[28])
        older_slots = [row[4] for turn in self.shape['chains'][1]['turns'] for row in turn['d'] if row[0] == 'G']
        self.shape_reading_names = dict(zip(older_ids, older_slots))
        spare = [row[0] for row in self.shape['inventory'] if row[1] == 'reading' and row[0] not in older_slots]
        self.shape_reading_names.update(zip(['read-29', 'shape-support-1', 'shape-support-2'], spare))
        inventory_sizes = {row[0]: self.scale_size(row[2]) for row in self.shape['inventory']}
        for identifier, name in self.shape_reading_names.items():
            row = copy.deepcopy(records['reading'][identifier])
            self.pad_json_string(row, row['notes']['relevance'], 'text', inventory_sizes[name])
            self.put('reading', identifier, row)
        statement = copy.deepcopy(self.selected)
        self.pad_json_string(statement, statement, 'resolution_criteria', inventory_sizes['statement-01'])
        self.put('problem_statement', statement['id'], statement)
        self.selected = statement

    def assign_historical_head(self, identifier, native_packet):
        historical = protocol.openness_reading
        with patch.object(historical, '_build_reading_turn', new=self.build_shape_turn):
            return super().assign_historical_head(identifier, native_packet)

    def find_shape_name(self, row):
        if row['kind'] == 'fulltext':
            return 'T', 'text-%02d' % (self.versions.index(row['version_id']) + 1)
        kind = row['record_kind']
        if kind == 'search_shared_field':
            first = min(self.shape_search_ids[owner['record_id']] for owner in row['owners'])
            return 'F', ('search-01..10' if first == 1 else 'search-11..20')
        if kind in ('search_residual', 'literature_search'):
            return 'R', 'search-%02d' % self.shape_search_ids[row['record_id']]
        if kind == 'reading':
            return 'G', self.shape_reading_names[row['record_id']]
        return 'S', 'statement-01'

    def install_shape_spans(self, native):
        binding = json.loads(self.artifacts.read(native))
        rows = reading.list_reading_rows(self.store.snapshot()['records'], self.artifacts, binding)
        plan = reading._plan_search_delivery(self.artifacts, binding)
        for content in plan['bodies'].values():
            self.artifacts.put(content, 'application/json')
        for row in reading.list_delivery_rows(rows, plan['manifest']):
            code, name = self.find_shape_name(row)
            content = self.artifacts.read(row['artifact']).decode()
            if code == 'F':
                lengths = [len(content)]
            else:
                parts = {}
                for chain in self.shape['chains']:
                    for turn in chain['turns']:
                        for delivery in turn['d']:
                            if (delivery[0], delivery[4]) == (code, name):
                                parts[delivery[1]] = self.scale_size(delivery[3])
                lengths = [parts[key] for key in sorted(parts)] if parts else [len(content)]
            self.assertEqual(sum(lengths), len(content), 'shape: scaled sizes of ' + name)
            start, spans = 0, []
            for length in lengths:
                spans.append((start, start + length))
                start += length
            self.shape_spans[row['artifact']['sha256']] = spans

    def build_shape_turn(self, artifacts, route, packet, record, delivered, candidates, turn):
        # Shape rows describe groups, while normal continuity still requires
        # exactly the next prefix of the physical plan and the scaled width.
        shape_chain = self.shape['chains'][0 if len(packet['native']['scientific_context'][
            'openness_minimum']['reading_digests']) == 29 else 1]
        if turn > len(shape_chain['turns']):
            return self.original_build_turn(artifacts, route, packet, record, delivered, candidates, turn)
        count = len(shape_chain['turns'][turn - 1]['d'])
        value = reading._assemble_reading_turn(artifacts, packet, record, delivered,
            candidates[:count], candidates[count:], turn)
        prompt = protocol.canonical_prompt('native_math', reading_stage='reading', reading_protocol=record['protocol'])['text']
        return reading._fit_turn(route, prompt, value)[0]

    def build_shape_answer(self, packet, shape_turn):
        response = self.build_reading_response(packet, excerpts=[])
        chain = 'older' if self.active_shape_native == self.older_native else 'stopped'
        response['notes'] = ('Synthetic notes of turn %d. ' % shape_turn['n']).ljust(
            self.scale_size(shape_turn['notes']), 'n')
        records = self.store.snapshot()['records']
        binding = json.loads(self.artifacts.read(self.active_shape_native))
        rows = reading.list_reading_rows(records, self.artifacts, binding)
        sources = {}
        for row in rows:
            kind = 'text' if row['kind'] == 'fulltext' else {'literature_search': 'search',
                'reading': 'reading', 'problem_statement': 'statement'}[row['record_kind']]
            sources.setdefault(kind, row)
        for kind, count in shape_turn['x'].items():
            row = sources[kind]
            identity = ({'version_id': row['version_id']} if row['kind'] == 'fulltext' else
                        {key: row[key] for key in ('record_kind', 'record_id')})
            content = self.artifacts.read(row['artifact']).decode()
            key = (self.active_shape_native['sha256'], row['artifact']['sha256'])
            cursor, seen = self.shape_quotes.setdefault(key, (0, set()))
            from research_harness import review_excerpts
            for index in range(count):
                while cursor + self.scale_size(170) <= len(content):
                    quote = content[cursor:cursor + self.scale_size(170)]
                    cursor += 1
                    normalized = review_excerpts.normalize_with_offsets(quote)[0]
                    if normalized not in seen:
                        seen.add(normalized)
                        break
                else:
                    self.fail('shape: the synthetic source needs distinct retained quote spans')
                response['excerpts'].append(dict(identity, text=quote,
                    purpose=('%s turn %02d %s excerpt %02d.' % (chain, shape_turn['n'], kind, index)).ljust(40, 'p')))
            self.shape_quotes[key] = cursor, seen
        for kind, count in shape_turn['p'].items():
            row = sources[kind]
            identity = ({'version_id': row['version_id']} if row['kind'] == 'fulltext' else
                        {key: row[key] for key in ('record_kind', 'record_id')})
            anchor_start = 0 if chain == 'older' else 100
            anchor = self.artifacts.read(row['artifact']).decode()[anchor_start:anchor_start + 20]
            response['passage_requests'].extend(dict(identity, id='passage-%d-%d' % (shape_turn['n'], index),
                anchor=anchor, characters=20 + 5 * shape_turn['n'] + index) for index in range(count))
        return response

    def run_shape_chain(self, chain, native, shape_chain):
        self.active_shape_native = native
        prior = None
        for shape_turn in shape_chain['turns']:
            identifier = chain if prior is None else '%s-%d' % (chain, shape_turn['n'])
            self.assign(identifier, native, prior=prior)
            packet = self.read_packet(identifier)
            expected = sorted((row[0], row[1], row[2], self.scale_size(row[3]), row[4]) for row in shape_turn['d'])
            delivered = packet['reading_turn']['reading_plan']['delivered_now']
            actual = sorted((self.find_shape_name(row)[0], row['part'], row['parts'], row['characters'],
                             self.find_shape_name(row)[1]) for row in delivered)
            self.assertEqual(actual, expected, 'shape: deliveries of %s turn %d' % (chain, shape_turn['n']))
            self.invoke(identifier, self.build_shape_answer(packet, shape_turn))
            self.shape_packets[chain, shape_turn['n']] = packet
            prior = identifier
        return prior

    def assert_cut_shape(self):
        records = self.store.snapshot()['records']
        self.shape_observations = {}
        for chain, expected in (('older-1', 44), ('stopped', 57)):
            first = records['review_assignment'][chain]
            last = records['review_assignment'][chain + '-%d' % expected]
            observed = v7.observe_carried_chain(records, self.artifacts, last)
            self.assertEqual(len(observed), expected, 'shape: ready reading prefix of ' + chain)
            self.assertTrue(all(row['turn']['kind'] == 'reading' for row in observed), 'shape: no final')
            self.shape_observations[chain] = observed
            shape_chain = self.shape['chains'][0 if chain == 'stopped' else 1]
            for shape_turn, actual in zip(shape_chain['turns'], observed):
                packet = self.shape_packets[chain, shape_turn['n']]
                deliveries = packet['reading_turn']['reading_plan']['delivered_now']
                expected_delivery = sorted((row[0], row[1], row[2], self.scale_size(row[3]), row[4])
                                           for row in shape_turn['d'])
                actual_delivery = sorted((self.find_shape_name(row)[0], row['part'], row['parts'], row['characters'],
                    self.find_shape_name(row)[1]) for row in deliveries)
                self.assertEqual(actual_delivery, expected_delivery, 'shape: reauthenticated physical deliveries')
                for member, status, counts in (('excerpts', 'verified', 'x'), ('passages', 'delivered', 'p')):
                    sources = {}
                    for entry in actual[member]:
                        if entry['status'] != status:
                            continue
                        kind = ('text' if entry['identity']['kind'] == 'fulltext' else
                            {'literature_search': 'search', 'reading': 'reading',
                             'problem_statement': 'statement'}[entry['identity']['record_kind']])
                        sources[kind] = sources.get(kind, 0) + 1
                    self.assertEqual(sources, shape_turn[counts],
                        'shape: %s output counts in %s turn %d' % (member, chain, shape_turn['n']))
        stopped = self.shape_observations['stopped']
        next_payload = dict(id='stopped-58', route_id='route', dossier_id=None, role='native_math',
            reviewer_id='openness-reviewer', author_id='problem-author',
            context=dict(native_packet=self.stopped_native, prior_assignment_id='stopped-57'))
        with self.assertRaises(ResearchError, msg='shape: the stopped chain cannot fit its next request') as caught:
            check_mutation(self.store, protocol.record_assignment, next_payload, expected_revision=self.store.revision,
                request_id='shape-next-request', bounded_payload=next_payload)
        self.assertIn(caught.exception.code, ('review_input_too_large', reading.PROJECTION_STOP),
                      'shape: capacity ends the stopped prefix')
        no_credit = [28, 29] + list(range(30, 49, 2))
        for number in no_credit:
            packet = self.shape_packets['stopped', number]
            deliveries = packet['reading_turn']['reading_plan']['delivered_now']
            self.assertTrue(all(row['record_kind'] == ('search_shared_field' if number < 30 else 'search_residual')
                for row in deliveries), 'shape: shared fields or residual first parts')
            if number >= 30:
                self.assertEqual([(row['part'], row['parts']) for row in deliveries], [(1, 2)])
            self.assertTrue(any(row['status'] == 'verified' and row['identity'].get('record_kind') == 'literature_search'
                                for row in stopped[number - 1]['excerpts']), 'shape: excerpt of an original search')
        self.assertGreaterEqual(sum(any(row['identity']['kind'] == 'fulltext' for row in
            stopped[number - 1]['excerpts'] + stopped[number - 1]['passages']) for number in no_credit), 3,
            'shape: earlier search parts retain full-text outputs')
        stopped_searches = {sha for row in stopped for sha in row['searches']}
        self.assertEqual(len(stopped_searches), 19, 'shape: stopped chain completed 19 searches')
        self.assertFalse(any(row['identity'].get('record_kind') in ('reading', 'problem_statement')
                             for observed in stopped for row in observed['deliveries']),
                         'shape: stopped chain reached neither reading records nor statement')
        older = self.shape_observations['older-1']
        delivered = [row for observed in older for row in observed['deliveries']]
        self.assertEqual(len({row['identity']['version_id'] for row in delivered
                              if row['identity']['kind'] == 'fulltext'}), 28, 'shape: older full texts')
        self.assertEqual(len({sha for observed in older for sha in observed['searches']}), 10, 'shape: older searches')
        self.assertEqual(len({row['identity']['record_id'] for row in delivered
                              if row['identity'].get('record_kind') == 'reading'}), 28, 'shape: older reading records')
        self.assertTrue(any(row['identity'].get('record_kind') == 'problem_statement' for row in delivered),
                        'shape: older statement record')
        minimum = json.loads(self.artifacts.read(self.native))['scientific_context']['openness_minimum']
        self.assertEqual((minimum['schema_version'], len(minimum['searches']), len(minimum['reading_digests']),
                          len(minimum['supporting_reading_digests']), len(minimum['neighbours'])),
                         (2, 20, 29, 2, 9), 'shape: new minimum and cited supporting readings')

    def start_shape_successor(self):
        receipt = self.assign('new', self.native)
        return receipt, json.loads(self.artifacts.read(receipt['carried_selection']['artifact']))





def digest_directory(path):
    """The digest of the relative path and the SHA-256 of the bytes of each file under a directory."""
    return digest([[item.relative_to(path).as_posix(), hashlib.sha256(item.read_bytes()).hexdigest()]
                   for item in sorted(path.rglob('*')) if item.is_file()])


@functools.lru_cache(maxsize=None)
def build_record12_cut():
    """Build the record-12 cut once in this process (principle 3) and keep it until the process ends: the built
    store in a directory of its own, the built state, and the digest of the store's bytes. Each user loads a writable
    copy (Record12ShapeCase.load_cut), so no user writes to this build; ci/unittest_shards.py keeps the modules of
    its users in one shard."""
    directory = tempfile.TemporaryDirectory(prefix='record12-cut-')
    template = Record12ShapeCase.build_fixture()
    try:
        store = Path(shutil.copytree(template.root, Path(directory.name) / 'store'))
        state = {name: copy.deepcopy(getattr(template, name)) for name in Record12ShapeCase.CUT_STATE}
    finally:
        template.doCleanups()
    return dict(directory=directory, store=store, state=state, sha256=digest_directory(store))


def check_record12_cut_unchanged():
    """Fail when the one build of this process no longer has the bytes that it had when it was built."""
    built = build_record12_cut()
    if digest_directory(built['store']) != built['sha256']:
        raise AssertionError('The one build of the record-12 cut changed while its users ran.')
