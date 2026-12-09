"""Prospective source acquisition steps, without registering author decisions."""

from __future__ import annotations

import copy

from .evaluation import Evaluation
from .http import safe_url
from .identities import normalize_identifier
from .operations import fields
from .providers import Crossref, OpenAlex
from .reading import _registry_capture_without_abstract, registries_addressing
from .source_links import captured_source


ABSTRACT_MESSAGE = (
    'This request needs an abstract. Acquire the missing registry captures listed below. If a capture supplies '
    'the abstract, continue the review. Otherwise, record availability with the listed captures and the '
    'registry-absence policy. This records absence, not reading credit.')
FULLTEXT_MESSAGE = (
    'This request needs the full text of {version_id}. Run fulltext with the listed identifier and public URL, '
    'or use import-fulltext for a file you have saved. Then continue the review.')
NO_REGISTRY_MESSAGE = (
    'No registry-absence policy settles this abstract request for {version_id}. Import a captured page that '
    'contains the abstract with mappings that bind it to this work, or retain the source gap.')
AVAILABILITY_CHOICES = ('id', 'profile', 'reason', 'policy.id', 'policy.rationale', 'policy.minimum_attempts')


def _step(command, payload, *, chooses=(), prerequisites=(), **extra):
    return dict(command=command, payload=payload, chooses=list(chooses), prerequisites=list(prerequisites), **extra)


def _available_abstract(records, evaluation, work):
    for item in work.get('abstracts', []):
        if item.get('completeness') == 'complete':
            captured_source(records, evaluation, item['source_id'])
            evaluation.read(item['artifact'])
            return True
    return False


def _describe_abstract(records, evaluation, work, group):
    version = group['version_id']
    if _available_abstract(records, evaluation, work):
        group.update(status='available', message='The captured complete abstract answers this request. Continue the review.')
        return
    registries = registries_addressing(work)
    if version.startswith('arxiv:'):
        group['message'] = 'Acquire the exact arXiv metadata and its complete abstract, then continue the review.'
        group['steps'].append(_step('acquire', dict(identifier=version, provider='arxiv')))
        return
    if not registries:
        group['message'] = NO_REGISTRY_MESSAGE.format(version_id=version)
        group['steps'].append(_step('import-response', dict(provider='web'),
            chooses=('response_file', 'source_url', 'captured_at', 'media_type', 'mappings'),
            prerequisites=(dict(condition='Capture a page containing the abstract and map its exact work identity and abstract.'),)))
        return
    group['message'] = ABSTRACT_MESSAGE
    known = []
    for source in records.get('source', {}).values():
        if source.get('provider') in registries and _registry_capture_without_abstract(records, source, work):
            evaluation.read(source['response'])
            known.append(source)
    missing = sorted(registries - {s['provider'] for s in known})
    identifiers = [work['id'], *work.get('aliases', [])]
    for provider in missing:
        identifier = next(i for i in identifiers if i.startswith('doi:') or provider == 'openalex' and i.startswith('openalex:'))
        payload = dict(identifier=normalize_identifier(identifier), provider=provider)
        fields(payload, ('identifier',), ('provider', 'max_requests'))
        # Use the provider's actual accepted identifier grammar, without sending.
        (Crossref() if provider == 'crossref' else OpenAlex()).work_request(payload['identifier'])
        group['steps'].append(_step('acquire', payload))
    payload = dict(version_id=version, depth='abstract', policy=dict(allowed_statuses=[200]))
    if known:
        payload['source_ids'] = sorted(s['id'] for s in known)
    chooses = list(AVAILABILITY_CHOICES)
    prerequisites = [dict(condition='Use this step only if acquisition leaves no complete abstract; it records absence, not reading credit.')]
    if missing:
        chooses.append('source_ids')
        prerequisites.append(dict(condition='Acquire every missing registry capture first, then choose its actual source ID.',
                                  providers=missing))
    group['steps'].append(_step('availability', payload, chooses=chooses, prerequisites=prerequisites))


def _describe_fulltext(work, group):
    version = group['version_id']
    payload = dict(identifier=normalize_identifier(version))
    urls = work.get('fulltext_urls', [])
    if not urls and version.startswith('url:'):
        urls = [version[4:]]
    if urls:
        payload['url'] = safe_url(urls[0])
    fields(payload, ('identifier',), ('url',))
    group['message'] = FULLTEXT_MESSAGE.format(version_id=version)
    group['steps'].append(_step('fulltext', payload, chooses=() if urls else ('url',), alternatives=['import-fulltext']))


def describe_source_handoff(records, artifacts, requests):
    """Return ordered version/depth answer groups and command-ready known inputs.

    Requests stay intact. Author IDs, policies and reasons stay explicit choices.
    Empty legacy diagnostics return no groups, leaving the caller's stop class.
    The planner owner wires these groups before its generic handoff branch.
    """
    evaluation = Evaluation.of(records, artifacts)
    groups = {}
    for request in requests:
        if request.get('kind') != 'source':
            continue
        key = (request['version_id'], request['depth'])
        group = groups.setdefault(key, dict(version_id=key[0], depth=key[1], requests=[], steps=[], status='pending'))
        group['requests'].append(copy.deepcopy(request))
    for (version, depth), group in groups.items():
        work = records.get('work', {}).get(version)
        if work is None:
            group['message'] = 'Acquire metadata for the exact requested work, then continue the review.'
            group['steps'].append(_step('acquire', dict(identifier=normalize_identifier(version))))
        elif depth == 'abstract':
            _describe_abstract(records, evaluation, work, group)
        else:
            _describe_fulltext(work, group)
    return list(groups.values())
