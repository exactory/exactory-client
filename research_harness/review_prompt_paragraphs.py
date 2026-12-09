"""Ordered, versioned additions to problem reviewer prompts.

Append a new version beside the earlier bytes in a paragraph's versions tuple.
Only new assignments select the last version; recognition replays the recorded id.
The carry keeps its original envelope parameter and suffix for 0.82.0 replay.
"""
from __future__ import annotations

from dataclasses import dataclass
from types import MappingProxyType
from typing import Callable, Tuple

from .errors import ResearchError
from .evidence import digest
from .operations import fields
from .review_text_matching import NORMALIZED_QUOTES_CONTRACT, NORMALIZED_QUOTES_PARAGRAPH
from .problem_objection_carry import (PROMPT as CARRY_PROMPT, PROTOCOL as CARRY_PROTOCOL,
                                     PROMPT_PARAMETER as CARRY_PARAMETER)


PARAMETER = 'problem_paragraphs'
CONDITIONS = 'problem_prompt_conditions'
FORMING_RECORD_KINDS = ('forming_call', 'form_outcome')
INVALID_CONTEXT = 'Use admitted problem prompt paragraph versions once, in their registered order and roles'
DELIVERY_NOTICE_KEY = 'delivery_notice'
DELIVERY_NOTICE_PROTOCOL = 'exactory-review-delivery-notice-v1'
PLACE_REVIEW_KEY = 'place_review'
SLATE_PLACES_PROTOCOL = 'exactory-problem-slate-places-v1'
SLATE_DELIVERY_KEY = 'slate_delivery'
SLATE_DELIVERY_PROTOCOL = 'exactory-problem-slate-delivery-v1'
CAPACITY_NOTICE_KEY = 'route_capacity'
CAPACITY_NOTICE_PROTOCOL = 'exactory-route-capacity-notice-v1'
CAPACITY_PARAMETER = 'capacity'
INVALID_CAPACITY_NOTICE = ('The capacity parameter does not match the capacity notice of this prompt. Where the prompt '
                           'holds the notice, give {protocol, kind, output_tokens, answer_bound} with the registered '
                           'protocol, a turn kind and two positive integers. Where it does not, give no capacity.')
# Written in the writer's pass of 0.90.0. A later text change requires a new registered version.
CAPACITY_NOTICE_PROMPT = (
    '\n\nRoute capacity (exactory-route-capacity-notice-v1). '
    'The output allowance of this route is {output_tokens} tokens, and reasoning and answer share this limit. '
    'An answer cut at the limit is lost: the harness can use no part of it. '
    'Keep the whole answer of this turn within {answer_bound} characters.')
# Placeholder for the writer's pass. A text change requires a new registered version.
DELIVERY_NOTICE_PROMPT = (
    '\n\nDelivery notice (exactory-review-delivery-notice-v1). '
    'delivery_notice.sources lists source bodies delivered in earlier authenticated turns of this session '
    'that this request no longer holds. Each row names the version, depth, text digest, delivering turns '
    'with their missing-character counts, '
    'missing characters and number of verified excerpts retained for that text. '
    'Those bodies were delivered for reading in the named turns. Cite them through the verified excerpts '
    'in reviewer_excerpts; request a passage if the retained excerpts do not contain what you need.')


# Each form has one recorded paragraph version. A text change requires a new registered version.
_REFUSAL_COMMON_PROMPT = (
    '\n\nOutput refusal (exactory-review-output-refusal-notice-v1). '
    'A mechanical check of the harness refused your earlier answer of this turn. '
    'The check says nothing about your scientific judgment. '
    'output_refusal.refused lists the refused answers of this turn in the order of their recording, and its last '
    'entry is the refusal to correct. '
    'In an entry, check names the check, path is a JSON Pointer to the refused field or item of that answer when '
    'it is not empty, message states the rule that failed, and details gives the values of the check, for example '
    'the value that it expected. '
    'In details, an object that holds only sha256 stands for a value that this notice does not show, and an object '
    'with head and complete false holds the start of a longer value. '
    'An entry with status not_refused is an earlier answer of this turn that the installed checks no longer '
    'refuse; it is listed for the record and has nothing to correct. '
    'Return the complete answer of this turn again, with the defect of the last entry corrected and without the '
    'defects of the other refused entries.')
REFUSAL_WHOLE_PROMPT = (_REFUSAL_COMMON_PROMPT +
    ' output_refusal.output is the refused answer of the last entry in full.')
REFUSAL_BOUNDED_PROMPT = (_REFUSAL_COMMON_PROMPT +
    ' output_refusal.output_ref names the refused answer of the last entry by its artifact and gives its length '
    'in characters. '
    'output_refusal.refused_part holds the part of that answer at the path of the last entry; an empty path '
    'selects the whole answer. Its value is that part, and complete false means that value holds only the start '
    'of the part or that the path names nothing in the answer.')
REFUSAL_PARAGRAPH_VERSIONS = MappingProxyType({
    'whole': 'exactory-review-output-refusal-whole-v1',
    'bounded': 'exactory-review-output-refusal-bounded-v1',
})


REFUSAL_PARAGRAPH_VERSIONS_V2 = MappingProxyType({
    'whole': 'exactory-review-output-refusal-whole-v2',
    'bounded': 'exactory-review-output-refusal-bounded-v2',
})
REFUSAL_PARAGRAPH_VERSIONS_BY_NOTICE = MappingProxyType({
    'exactory-review-output-refusal-notice-v1': REFUSAL_PARAGRAPH_VERSIONS,
    'exactory-review-output-refusal-notice-v2': REFUSAL_PARAGRAPH_VERSIONS_V2,
})
_REFUSAL_COMMON_PROMPT_V2 = (
    '\n\nOutput refusal (exactory-review-output-refusal-notice-v2). '
    'A harness check refused an earlier answer of this turn; this is not a scientific judgment. '
    'output_refusal.refused lists earlier answers in recording order. Correct the last entry and avoid the '
    'defects of the other refused entries. '
    'check names the check, path is a JSON Pointer (empty means the whole answer), message states the failed '
    'rule, and details gives its values. '
    'A details value containing only sha256 is omitted; head with complete false is a prefix. '
    'An entry with status not_refused has nothing to correct. '
    'When details.measurement is route-framed-serialized-characters-v1, whole_answer_characters and '
    'cards_characters are route-framed JSON character counts. They must not exceed whole_answer_allowance '
    'and cards_allowance respectively. These are not token counts or artifact byte lengths. '
    'cap_diagnostics_source is refusal_certificate for recorded measurements or authenticated_output for '
    'newly derived measurements. '
    'Return the complete corrected answer of this turn.'
)
REFUSAL_WHOLE_PROMPT_V2 = (
    _REFUSAL_COMMON_PROMPT_V2
    + ' output_refusal.output contains the last refused answer in full.'
)
REFUSAL_BOUNDED_PROMPT_V2 = (
    _REFUSAL_COMMON_PROMPT_V2
    + ' output_refusal.output_ref identifies the last refused answer; its characters member counts the '
      'stored text. output_refusal.refused_part gives the value at the last entry path. An empty path '
      'selects the whole answer. complete false means the value is shortened or the path was absent.'
)


def refusal_paragraph_version(notice):
    """Select the exact paragraph belonging to a stored notice version and form."""
    try:
        return REFUSAL_PARAGRAPH_VERSIONS_BY_NOTICE[notice['protocol']][notice['form']]
    except (KeyError, TypeError):
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)

GAP_BASIS_VERSION = 'exactory-openness-gap-basis-v1'
GAP_NOTICE_VERSION = 'exactory-openness-gap-basis-notice-v1'
REFUSED_GROUNDS_VERSION = 'exactory-openness-refused-grounds-v1'
PROMPT_CONTRACTS_PROTOCOL = 'exactory-review-prompt-contracts-v1'

NORMALIZED_QUOTES_PROMPT = '\n\n' + NORMALIZED_QUOTES_PARAGRAPH
NEW_PROMPT_CONTRACTS = (GAP_BASIS_VERSION, NORMALIZED_QUOTES_CONTRACT)
GAP_BASIS_PROMPT = (
    '\n\nA basis quotation cites a retained entry; it is not a copy of the entry. '
    'Use {"unit": "{entry_unit}", "text": "{supporting_passage}"}. '
    'You may also include handle, start, end, sha256 or kind, but each supplied value must equal the value '
    'in the same entry. Include no other keys. The normalized passage must contain at least 20 characters '
    "and occur in that entry's text. A catalogue entry can identify a work. It does not establish that the "
    'full work was delivered or read. State the need, interpretation and outcome yourself.')
GAP_NOTICE_PROMPT = (
    '\n\nThe named-gap basis was refused at the path shown in this notice. The example, when present, '
    'demonstrates quotation syntax using retained evidence from this assignment. It supplies no scientific '
    "judgment. Return the complete answer under this assignment's saved rules. Preserve the evidence role of each source.")
REFUSED_GROUNDS_PROMPT = (
    '\n\nopenness.refused_answers lists grounds from earlier answers at the same openness-review position that '
    'the harness refused for their form. These are retained statements by the reviewer, not accepted findings. '
    'Judge whether each ground still holds against the delivered evidence. The accepted openness finding '
    'remains the finding recorded in openness.')
ALL_REFUSAL_PARAGRAPH_VERSIONS = (
    tuple(REFUSAL_PARAGRAPH_VERSIONS.values()) + tuple(REFUSAL_PARAGRAPH_VERSIONS_V2.values())
    + (GAP_NOTICE_VERSION,)
)

class _ContractPacket(dict):
    """Carry admission-only prompt selection without adding delivered packet members."""

    def __init__(self, packet, versions):
        super().__init__(packet)
        self.prompt_contract_versions = tuple(versions)


def _has_gap_basis(role, packet):
    if ('finding_index' in packet and (
            GAP_BASIS_VERSION in getattr(packet, 'prompt_contract_versions', ())
            or GAP_BASIS_VERSION in packet.get('_prompt_contract_versions', ()))):
        return True
    return (not any(key in packet for key in ('reading_turn', 'reading_final', 'reading_record'))
            and packet.get('native', {}).get('scientific_context', {}).get('openness_minimum', {}).get('schema_version') == 2)


def _has_normalized_quotes(role, packet):
    return NORMALIZED_QUOTES_CONTRACT in getattr(packet, 'prompt_contract_versions', ())


def uses_normalized_quotes(assignment):
    """Select matching only from an exact registered addition in the saved prompt."""
    prompt = (assignment or {}).get('prompt', {})
    if NORMALIZED_QUOTES_CONTRACT not in prompt.get('parameters', {}).get(PARAMETER, []):
        return False
    from . import review_session_v4 as session
    if prompt.get('parameters', {}).get('source_rules') == session.PROTOCOL:
        return session.matches_turn_prompt(assignment)
    if prompt.get('parameters', {}).get('reading_stage') is not None:
        from .openness_reading_v7 import matches_turn_prompt
        return matches_turn_prompt(assignment)
    return strip_prompt_paragraphs(prompt, assignment['role']) is not None


def _has_gap_notice(role, packet):
    return 'quotation_path' in packet.get('output_refusal', {}).get('guidance', {})


def _has_refused_grounds(role, packet):
    return 'refused_answers' in (packet.get('problem_evidence', {}).get('openness') or {})


def select_chain_prompt_contracts():
    """Freeze prospective additions once, at admission, rather than at replay."""
    return dict(protocol=PROMPT_CONTRACTS_PROTOCOL, paragraph_versions=sorted(set(NEW_PROMPT_CONTRACTS)))


def apply_chain_prompt_contracts(packet, plan):
    """Use the saved plan to select additions without upgrading a historical chain."""
    contracts = plan.get('prompt_contracts')
    if contracts is None:
        return packet
    versions = contracts.get('paragraph_versions')
    if (contracts.get('protocol') != PROMPT_CONTRACTS_PROTOCOL or not isinstance(versions, list)
            or not all(isinstance(version, str) for version in versions)
            or versions != sorted(set(versions))
            or not set(versions) <= {version for paragraph in list_prompt_paragraphs() for version, _ in paragraph.versions}):
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)
    applicable = tuple(version for version in versions if version != GAP_BASIS_VERSION or 'finding_index' in packet)
    return _ContractPacket(packet, applicable)


def validate_chain_prompt_contracts(assignment, plan, packet):
    """Check the recorded selection against the immutable plan, including legacy absence."""
    if 'prompt' not in assignment:
        return
    planned = apply_chain_prompt_contracts(packet, plan)
    expected = set(getattr(planned, 'prompt_contract_versions', ())) & set(NEW_PROMPT_CONTRACTS)
    actual = set(assignment['prompt']['parameters'].get(PARAMETER, [])) & set(NEW_PROMPT_CONTRACTS)
    if actual != expected:
        raise ResearchError('invalid_review_context', 'The prompt additions differ from the saved chain contract.')


UNREAD_FINAL_PARAGRAPH_VERSION = 'exactory-openness-unread-final-v1'
# The frame of a v7 final holds 1,500 characters for this paragraph together with the member without its rows
# (UNREAD_CORE_CHARACTERS, ruling 39; the member measures up to 663), so the text stays under 800 characters. A later
# change of the text needs a new registered version.
UNREAD_FINAL_PROMPT = (
    '\n\nUnread ranges. The last permitted sequence of one reading turn ended with a refusal by the provider at the '
    'lowest reading level, so the chain ends with ranges that it had still to deliver. reading_final.unread '
    'describes the complete set of these ranges, whose handle is x1: count, the number of its rows; causes, with '
    'rows and characters for provider_refused (the ranges of the last refused request) and not_delivered (the other '
    'ranges); rows, the first rows; and omitted, the number of rows not shown. The list unread holds every row, and '
    'the list unread_attempts every attempt of that turn. The harness records no outcome other than unresolved. '
    'grounds must hold a reviewer_gap whose refs holds {ref:"x1"}. A ground about one unread unit can add '
    '{ref:<unit>}, with the unit of its row.')

UNREAD_CLOSING_PARAGRAPH_VERSION = 'exactory-openness-unread-closing-v1'
UNREAD_CLOSING_PROMPT = (
    '\n\nUnread ranges. The last permitted sequence of one reading turn ended with a refusal by the provider at the '
    'lowest reading level, so the chain ends with ranges that it had still to deliver. reading_final.unread '
    'describes the complete set of these ranges, whose handle is x1: count, the number of its rows; causes, with '
    'rows and characters for provider_refused (the ranges of the last refused request) and not_delivered (the other '
    'ranges); rows, the first rows; and omitted, the number of rows not shown. The list unread holds every row, and '
    'the list unread_attempts every attempt of that turn. The harness records no outcome other than unresolved. '
    'grounds holds a packet_defect whose refs holds {ref:"x1"}. A ground about one unread unit can add '
    '{ref:<unit>}, with the unit of its row.')

FINDING_UNITS_PARAGRAPH_VERSION = 'exactory-openness-finding-units-v1'
# Placeholder for the writer's pass. The reading frame of a v7 chain with a finding index holds 1,500 characters for
# this paragraph together with the member reading_turn.finding_units at its widest (FINDING_UNITS_CHARACTERS, G8.11),
# so the text stays under 1,450 characters. A later change of the text needs a new registered version.
FINDING_UNITS_PROMPT = (
    '\n\nValues that the final names. reading_turn.finding_units is the number of field values of bound searches '
    '(scope, dispositions, resolved or row_dispositions) that the final of this chain does not show; the final names '
    'the body that holds each of them. This chain delivers each of these values in a reading turn of its own, also '
    'when an earlier chain read the search. Such a delivery can be the part of a search record that holds the JSON '
    'text of one field. When you read one, keep as excerpts, with their targets, the judgment rows of the works that '
    'a text or your notes name and that no reading covers: a ground of the final for an unread work has to say why '
    'no recorded judgment of a bound search settles it. When a unit with the label Finding index arrives, the index '
    'itself is too long for the final; keep the bound queries of each target as well.')
# Version 2 serves a chain whose capacity plan holds the frame members of release 0.93.0, which give its reading
# packets reading_turn.notes_cost; every other chain keeps version 1 (decision 5 of the second writer pass).
FINDING_UNITS_PARAGRAPH_VERSION_V2 = 'exactory-openness-finding-units-v2'
FINDING_UNITS_PROMPT_V2 = (
    '\n\nValues that the final names. reading_turn.finding_units counts the ranges of text that the final of this '
    'chain names and does not show. Each range is one field value of a bound search (scope, dispositions, resolved '
    'or row_dispositions), which the final names by the body that holds it. When the finding index itself is too '
    'long for the final, the final names the unit with the label Finding index, whose body names every such value, '
    'and that body is one more range. This chain delivers each of these ranges itself, also when an earlier chain '
    'read the search. One turn can deliver several of them, and a long one arrives in parts. Such a delivery can '
    'be the part of a search record that holds the JSON text of one field. When you read one, keep as excerpts, '
    'with their targets, the judgment rows of the works that a text or your notes name and that no reading '
    'covers: a ground of the final for an unread work has to say why no recorded judgment of a bound search '
    'settles it. When the unit with the label Finding index arrives, keep the bound queries of each target as '
    'well.')
# Written in the writer's pass of 0.93.0. A later change of a text needs a new registered version.
NOTES_COST_PARAGRAPH_VERSION = 'exactory-openness-notes-cost-v1'
NOTES_COST_PROMPT = (
    '\n\nThe size of the notes (exactory-openness-notes-cost-v1). The notes of a stage="reading" answer stay within '
    'allowances.notes in two measures: their length, and the characters that they take in the request of the next '
    'turn. notes_cost, under reading_turn or reading_final, gives the second measure on this route: a double quote '
    'takes notes_cost.quote characters, a backslash notes_cost.backslash, and a line break, a tab or a carriage '
    'return notes_cost.line_break. Another control character takes several, and every other character takes one. '
    'notes_cost.used is what the notes that this turn shows take in this request. It is 0 where the turn shows no '
    'notes: in a closing turn, and in a page whose notes arrive in parts among entries. The harness refuses notes '
    'above the bound in either measure, so leave some room when you estimate the size of a long text.')
LIST_ROWS_PARAGRAPH_VERSION = 'exactory-openness-list-rows-v1'
LIST_ROWS_PROMPT = (
    '\n\nThe lists of this turn (exactory-openness-list-rows-v1). lists, under reading_turn or reading_final, names '
    'each of the lists allowances, affected_notes, unread and unread_attempts that holds rows and has pages left '
    'after the deliveries of this turn, as {list,rows,after}: rows counts the rows of the whole list, and after is '
    'the cursor of a request for its next page, null before its first page. A list of these four that it does not '
    'name has no row or has ended, and the harness refuses a request for it. Such a request stands in '
    'passage_requests of a stage="reading" answer, for example '
    '{"id":"page-1","kind":"list_page","list":"allowances","after":null} for the first page of allowances. The list '
    'of a block, where the instructions above offer one, is not in lists.')
# The paragraphs that a packet without a problem subject can select, such as a turn of a v7 reading chain.
SHARED_PARAGRAPH_NAMES = ('delivery-notice', 'output-refusal-whole', 'output-refusal-bounded', 'unread-final',
                          'finding-units', 'reading-notes-cost', 'reading-list-rows', 'openness-gap-basis',
                          'openness-gap-basis-notice', 'session-closing-notes', 'math-v2-handle-roles', 'normalized-quotes')

SESSION_CLOSING_NOTES_VERSION = 'exactory-session-closing-notes-v1'
SESSION_CLOSING_NOTES_PROMPT = (
    '\n\nIf you return a request answer in this closing turn, notes must be nonblank, but no later turn reads them. '
    'A short remark is enough.')
MATH_V2_HANDLE_ROLES_VERSION = 'exactory-math-v2-handle-roles-v1'
MATH_V2_HANDLE_ROLES_PROMPT = (
    '\n\nOne record may appear under two handles: a handle for the body delivered in a reading turn and a handle '
    'for its inventory unit. Each handle keeps its meaning throughout the chain. In a final, page or closing '
    'answer, use the inventory citation handle allowed by that turn\'s instructions. A delivery handle is not '
    'interchangeable with it.')


def _has_session_closing_notes(role, packet):
    return packet.get('_prompt_turn_kind') == 'closing' and SESSION_CLOSING_NOTES_VERSION in packet.get(
        '_prompt_contract_versions', ())


def _has_math_v2_handle_roles(role, packet):
    from .openness_reading import MATH_PROTOCOL_V2, find_protocol
    return (MATH_V2_HANDLE_ROLES_VERSION in packet.get('_prompt_contract_versions', ())
            and find_protocol(packet) == MATH_PROTOCOL_V2)


def _has_unread_final(role, packet):
    return 'unread' in packet.get('reading_final', {})


def _has_finding_units(role, packet):
    return 'finding_units' in packet.get('reading_turn', {})


def _has_notes_cost(role, packet):
    return 'notes_cost' in packet.get('reading_turn', packet.get('reading_final', {}))


def _has_list_rows(role, packet):
    return 'lists' in packet.get('reading_turn', packet.get('reading_final', {}))


def _has_whole_refusal(role, packet):
    return packet.get('output_refusal', {}).get('form') == 'whole'


def _has_bounded_refusal(role, packet):
    return packet.get('output_refusal', {}).get('form') == 'bounded'

# Placeholder for the writer's pass. Historical v1 remains registered below.
SLATE_FORMING_PROMPT = (
    '\n\nCandidates formed in the record (exactory-problem-slate-forming-v2). '
    'forming_records and problem_forming_imports carry the native and imported records on which the '
    'candidates rest, with their citation identities. Their artifact descriptors describe held bytes '
    'without delivering them. Request a needed text body with source_requests '
    '[{id,kind:"artifact",sha256}]. Delivery is bounded by the session turn budget and grants no reading '
    'credit. Judge the expected gain and its grounds, the independence of the facts gathered, the '
    'nearest alternatives, the strength that is used or supported, and the checks that would refute '
    'each candidate. State what remains unjudged in limitations; a record or a descriptor alone '
    'does not establish the claimed gain.')


# Written in the second writer pass of 0.93.0 (forms T17). A later edit of the text requires a new registered version.
SLATE_FORMING_PROMPT_V3 = (
    '\n\nCandidates formed in the record (exactory-problem-slate-forming-v3). '
    'A candidate whose source.kind is phenomenon, or whose source.evidence names a forming_call or a form_outcome '
    'record, is a statement that the record formed itself and did not find in a source. '
    'Its source.reference names the starting material, the move that produced the statement, the forms that it '
    'derives from and the outcome of each. '
    'Its observation states the gain that the record expects to establish and the work that would establish it. '
    'source.evidence names the forming records. '
    'forming_records and problem_forming_imports carry them, the records of this record and the imported ones, each '
    'with its citation identity. '
    'The session delivers each of these records, and each text artifact that a descriptor in them names, as a unit; '
    'the text below states how units arrive. '
    'A record or a descriptor alone does not establish the claimed gain. '
    'Say in limitations what remains unjudged. '
    'A gain is an established advantage of one statement over the list of what it gathers. '
    'No statement has a gain by its form: a conjunction of known statements, a strengthening or a generalization '
    'of one named statement, a variant in one parameter, and a statement about an object that is defined so that '
    'it unpacks into known statements each need the established gain, like any other statement. '
    'The number of statements that would follow from a candidate gives it no priority, and that a statement '
    'gathers others is no evidence for its answer. '
    'For each such candidate, answer these questions in value.reason and in your objections. '
    'Which form of gain does the candidate expect: a common structure, an explanatory relation between two bodies '
    'of facts, or another proved advantage? '
    'What would the statement gather, and do the gathered statements have separate grounds, which means that the '
    'works named state or study each for reasons of its own and present none as a case, a refinement or a '
    'consequence of another? '
    'For a common structure: would each gathered statement be derived from one and the same assertion of the '
    'candidate, by applying it to a family of its instances or through a proved translation? '
    'A candidate from which each gathered statement would follow through a clause of its own, however it is '
    'written, gathers a list. '
    'How would the statement stand to the conjunction of what it gathers: equivalent, stronger in a stated '
    'respect, or not known? '
    'Where it would be equivalent, or the relation is not known, what would the one statement add, and how would '
    'the record establish that? '
    'For an explanatory relation: on which cases are both bodies of facts known independently, and can the record '
    'show on them that the statement determines the facts of one from those of the other? '
    'For another advantage: what is it, and which proof would establish it? '
    'Does a nearer alternative, among the declared neighbours or known to you, already give what the candidate '
    'names: a weaker form, the same assertion with another constant or exponent, another assertion about the same '
    'objects, or an earlier statement? '
    'What it gives is credited to that alternative. '
    'Which part of the strength of the candidate (its range of instances, a constant, an exponent, its exactness) '
    'would be neither supported by evidence for its answer nor used by a consequence that is wanted on '
    'independent grounds? '
    'Are its objects the standard ones of an area, or does it rest on a new definition that only what it gathers '
    'motivates? '
    'Can the work that the observation names establish the expected relations and the gain, and which check or '
    'attack would refute the candidate first? '
    'The potential grades of such a candidate grade what the record would establish if the relations that it '
    'marks as expected are proved. '
    'Give level 1 where the expected gain rests on assertion, and say what evidence would raise it. '
    'Where a candidate gathers a list, where a nearer alternative already gives what it names, or where it rests '
    'on a numerical pattern, such as a bound or a constant fitted to computed values, say so as an objection that '
    'names the candidate in candidate_ids. '
    'The response shape of this turn is unchanged.')


# Written in the writer's pass of 0.91.2. A later text change requires a new registered version.
ACCOUNT_PROBES_PROMPT = (
    '\n\nThe probes that the accounts name (exactory-problem-account-probes-v1). '
    'A probe is a local computation that the record attempted without a frozen plan. '
    'account_records delivers the records of three groups of probes of this record. '
    'The first are the probes that an entry of the accounts cites. '
    'The second are the probes that a delivered forming call or form outcome names. '
    'The third are the probes that value.derived_accounts lists beside a test as earlier computations. '
    'One probe has up to two entries, with the same id. '
    'The entry with the record_kind probe_intent states the intended computation. '
    'It gives the question of the probe, and it names the interpreter, the program, the inputs and the time allowed. '
    'The entry with the record_kind probe states what was recorded about the execution. '
    'It gives the command, the exit status, the elapsed time, the output files with both output streams, and '
    'observation. '
    'The exit status is the exit code of the program, or timed_out, failed, output_bound or interrupted. '
    'With failed or interrupted, the entry does not show that the program ran. '
    'A launch can fail before the program starts, and a recovery records interrupted when it finds no complete '
    'evidence of the run. '
    'observation is text about the outcome that the author gave, or text of the launcher or of a recovery about how '
    'the run ended. '
    'The harness did not check it against the outputs. '
    'revision, in both records, is the revision of the store at which the record was written. '
    'program_run, where the records hold it, marks a run that the author declared under the id of a cycle that had '
    'no plan at that time. '
    'In the intent it names that cycle id, the path of the program and the outputs that the author declared as '
    'read. '
    'In the probe entry it gives the start time and the end time of the run, each null when it was not observed. '
    'It names each captured output file and both streams with a path and a digest. '
    'It also gives the outputs declared as read, and outputs_unread. '
    'It does not show that a plan later admitted the program. '
    'A probe without a recorded intent has the probe entry alone, and a probe record of the older form holds its '
    'question itself. '
    'The probe_intent entry names the program and each input by a descriptor. '
    'The probe entry names each output file and both streams by a descriptor. '
    'A descriptor gives a path, a digest, a size and a media type. '
    'An output that was stored unread has sealed_path in place of path. '
    'The records hold none of the bytes of these files. '
    'Whether a file can be requested follows from the source rules of this turn, which this paragraph does not '
    'change. '
    'An entry whose cite holds an origin is a record that this record imported from another problem record. '
    'It is a separate entry, also when a probe of this record has the same id. '
    'A probe has exploratory standing. '
    'The harness accepts it as evidence in a check that is not entered as a test, in a forming call and in a form '
    'outcome. '
    'It accepts no probe as evidence of a fact, a relation, a replacement or the gain. '
    'A probe enters no grade as support. '
    'Use these records to check what an entry, a forming call or an outcome says about a probe that it names. '
    'They show what was asked, what was recorded about the execution and its outcome, and when each record was '
    'written. '
    'Cite such a record by copying its cite object. '
    'The response shape of this turn is unchanged.')


# Written in the writer's pass of 0.91.6. A later edit of the text requires a new registered version.
CHANGES_IF_RESOLVED_PROMPT = (
    '\n\nThe places of the statement and what a resolution would change (exactory-problem-changes-if-resolved-v1). '
    'value.accounts.places holds the places of the statement in the work of its field. '
    'value.changes_if_resolved holds the paragraphs of the public section What a resolution would change, each '
    'with its delivered_evidence. '
    'A place is a work, or a group of works on one question, in which the statement arises. '
    'Its fact names the item that the works state, need or stop at. '
    'Its role says how the statement stands to that item. '
    'stated: a work states the statement, or an equivalent form, as open. '
    'needed: the statement is a hypothesis or a missing step of a work. '
    'decides: a work states an open item, and an answer decides it or settles an open part of it. '
    'stops: the argument of a work stops at a step that the statement is or supplies. '
    'continues: the statement continues results of the works, and no work read states it, needs it or stops at it. '
    'relation_ids names the relations that tie the statement to an item other than itself. '
    'The harness checked the form of the entries and that each place rests on a full reading, not that a passage '
    'shows what an entry says. '
    'Read grounds B1 and B2 with the places as follows. '
    'The rubric keeps its items, levels and thresholds. '
    'Where this paragraph is stricter than an anchor, the paragraph on the accounts or a bar, this paragraph '
    'governs. '
    'A place counts for a level when three things hold. '
    'The cited passage of a work read in full shows what the entry says. '
    'The item is open or missing in that work, and no work read settles it. '
    'The item is the statement, or a relation that is established for the present text ties the statement to it, '
    'so that a named answer decides the item, supplies the step or settles an open part of the item. '
    'A place with the role continues counts for no level. '
    'That the statement implies a result which the works already have counts for no level: the statement extends '
    'that result. '
    'A general question of a work counts for an instance that the record chose only when a work names that '
    'instance or its class, or an established relation shows that the instance decides an item that the works '
    'state. '
    'Level 2 on B1 needs a place that counts, in a line that is active now. '
    'Level 2 on B2 needs a place that counts, in any line, and the argued part: the section says what a resolution '
    'opens for the line, with premises that hold. '
    'An argued part raises no level without a place that counts. '
    'A consequence that no work read states, needs or stops at raises no level by itself. '
    'Level 3 needs level 2 and works that name the item as an obstacle or a need of their line: two or more works '
    'reach the step independently, a work says why its method does not pass it, or works name what they would do '
    'next once the item is settled. '
    'No level rests on the judgment that the statement is natural on its face: the evidence of that is a work that '
    'states it. '
    'The section holds three things. '
    'First, for each answer, what a resolution decides or supplies, and for which work. '
    'Second, what a resolution would supply at the step where the recorded arguments stop. '
    'Third, what a resolution would open: the next question or step of the line that becomes askable or reachable '
    'under each answer. '
    'Either a work names it and the sentence cites that place, or the record argues it and the sentence says so '
    'and names its premises. '
    'Where the record can name nothing for an answer, the section says so. '
    'Judge each sentence against the entries that its paragraph cites: it has their standing, established, '
    'expected or argued. '
    'For a sentence on what a resolution opens, ask whether it is mathematics and no forecast of what people will '
    'do, whether its premises are established, and whether the next question follows from them. '
    'The record can report where each recorded route stops, with its source and scope, and the account that a work '
    'gives of the reason. '
    'It states no difficulty, importance or duration of its own, no opinion of a community, and nothing that rests '
    'on the absence of attempts in print. '
    'The failure of its own attempt shows no place. '
    'value.motivation opens with the past line: the natural question, the results that lead to the step, in the '
    'order of their dates, each with its year and its work, and the step at which the statement arises. '
    'A cited entry carries each result. '
    'In value.rubric_evidence.B1, say which places count and why, and whether the past line is the one that the '
    'places name. '
    'In value.rubric_evidence.B2, say what a resolution decides, supplies and opens under each answer, and for '
    'which work. '
    'In value.rubric_evidence.calibration, judge the wording by the rules above. '
    'The assurance problem_value covers the section and fails when a sentence states what no cited entry carries, '
    'presents an expected relation as established, or presents a continuation as a need of the works. '
    'State as material objections in objections: a work known to you that states, needs or settles the statement '
    'or an item and that the places do not name, a place whose passage does not show its role, an item presented '
    'as open that a work read settles, a section that is silent on what an answer opens, and a past line that '
    'omits a result read which leads to the step. '
    'The response shape of this turn stays as it is: an intermediate, source-request or staged task response gives '
    'only the fields that its task owns. '
    'An adjudicator who receives this paragraph with a rubric definition applies it to the one item that it '
    'decides and keeps its own response shape.')


# Written in the writer's pass of 0.91.6. A later edit of the text requires a new registered version.
SLATE_PLACES_PROMPT = (
    '\n\nThe place of each candidate (exactory-problem-slate-places-v1). '
    'A problem has the value that its place in a line of work gives it. '
    'A place of a candidate is a work, or a group of works on one question, in which the candidate arises. '
    'The work states the candidate as open, needs it as a hypothesis or as a missing step, stops at it in an '
    'argument, or states an open item that an answer would decide. '
    'Results that the candidate only continues, as a next case, as an analogue in another setting or as a wider '
    'class, are a place too, and they show no need. '
    'For every candidate, whatever the kind of its source, say in value.reason which place its source.reference '
    'and its observation name, and what the work states, needs or stops at. '
    'A candidate that implies a result which the works already have extends that result, and that shows no need. '
    'A general question of a work shows no need for one instance of it that the record chose. '
    'Give level 1 on both grounds of significance to a candidate whose places show no need, and say which reading '
    'would raise the level. '
    'A work is read or it is not: only the relation that ties a candidate to an item of a work can still be '
    'expected at this stage. '
    'No grade rests on the judgment that a candidate is natural on its face. '
    'Where the places of a candidate show no need and the author grades it at level 2 or higher, say so as an '
    'objection that names the candidate in candidate_ids. '
    'The response shape of this turn stays as it is.')


# Written in the second writer pass of 0.93.0 (forms T17). A later edit of the text requires a new registered version.
SLATE_PLACES_PROMPT_V2 = (
    '\n\nThe place of each candidate (exactory-problem-slate-places-v2). '
    'A problem has the value that its place in a line of work gives it. '
    'A place of a candidate is a work, or a group of works on one question, in which the candidate arises. '
    'The work states the candidate as open, needs it as a hypothesis or as a missing step, stops at it in an '
    'argument, or states an open item that an answer would decide. '
    'Results that the candidate only continues, as a next case, as an analogue in another setting or as a wider '
    'class, are a place too, and they show no need. '
    'A candidate that implies a result which the works already have extends that result, and that shows no need. '
    'A general question of a work shows no need for one instance of it that the record chose. '
    'A work is read or it is not: only the relation that ties a candidate to an item of a work can still be '
    'expected at this stage. '
    'No grade rests on the judgment that a candidate is natural on its face. '
    'Give level 1 on both grounds of significance to a candidate whose places show no need. '
    'Beside the grades, this paragraph asks for three statements on every candidate, whatever the kind of its '
    'source. '
    'The first says which place its source.reference and its observation name, and what the work states, needs or '
    'stops at. '
    'The second, for a candidate at level 1, says which reading would raise the level. '
    'The third is an objection that names the candidate in candidate_ids, where its places show no need and the '
    'author grades it at level 2 or higher. '
    'A final in one answer gives the first two statements in value.reason and the third in objections. '
    'In a final in pages, the page that decides a candidate gives its grades in the fields of that target and '
    'puts the three statements, in short, into the sentence of that target. '
    'The closing turn writes value.reason and the objections from the sentences of the pages. '
    'The response shape of each turn stays as it is.')


# Written in the design of 0.93.0 (slate-reviews, section 7). A later edit of the text requires a new registered version.
SLATE_DELIVERY_PROMPT = (
    '\n\nWhat this packet delivers (exactory-problem-slate-delivery-v1). '
    'This slate review is a session of its own. '
    'No turn of your bar session is replayed, so a text that only that session delivered is not delivered content of '
    'this review. '
    'Your bar is in own_bars, and both bars of the record are in bars. '
    'slate_delivery.cited_works lists each work that a current candidate cites as evidence, through a reading of the '
    'record or through a source link. '
    'Each entry names the version of the work (version_id), the depth of its text (depth) and the candidates that '
    'cite it (candidate_ids). '
    'In the first turn of the review each entry also holds delivery, a source delivery in the form of the source '
    'rules, which the harness requested for you. '
    'When the status of a delivery is delivered, the text of the work is delivered with this review. '
    'Read these texts before you grade: the author rests the candidates on them, and you judge the place of a '
    "candidate from what a work states, needs or stops at, and not from the author's account of the work. "
    'Cite such a text in the form that these instructions give for a delivered source. '
    'When the status of a delivery is not delivered, the text did not reach you: name the work in limitations, and '
    'make no judgment that depends on its text. '
    'A later turn of this review lists the works without their deliveries, because their texts stay in the replayed '
    'first turn. '
    'Do not request a listed work again. '
    'A work of source_inventory that no candidate cites reaches you only when you request it under the source rules. '
    'Request it when a judgment needs it. '
    'When the packet holds problem_refresh, this review takes the place of your earlier slate review of this slot. '
    'That review is in historical_reviews, and problem_refresh names what changed since it. '
    'Give a finding in value.objection_findings on each objection that the earlier review states. '
    'The response shape of this turn stays as it is.')


# Written in the second writer pass of 0.93.0 (forms T17). A later edit of the text requires a new registered version.
AREAS_PROMPT_V2 = (
    '\n\nThe further areas of the record (exactory-problem-areas-v2). '
    'The statements of this record concern more than one area of mathematics. '
    'The area of the packet is the subject class of the record. '
    'It is the area of the post, and it was fixed when the record was opened. '
    'problem_areas lists each further area, with its subject class (area) and the reason for naming it. '
    'The reason is the description of the author. '
    'Read it to find the part of that area which the field question touches, and take it as no evidence of '
    'value. '
    'For a bar. '
    'State the standard of each area separately: once for the subject class of the record, and once for each '
    'further area. '
    'For each area, answer the six points of a bar (First to Sixth above) for that area alone: its active lines of '
    'work with the works that show the activity; its nearest known problems and conjectures, with what a '
    'resolution of each would give; what it counts as a substantial advance; the meaning that its specialists give '
    'to levels 2 and 3, on each ground of significance and for comparative priority; what makes a question '
    'uninteresting there; and its refuted conjectures, with the questions that each refutation opens. '
    'For a further area, the field is the part of its subject class that the field question of the packet and the '
    'reason of its entry point to. '
    'Write the standards one after another in value.reason, each under the name of its subject class, and begin '
    'with the subject class of the record. '
    'Rest each standard on delivered sources of its own area, and request the sources of an area that you need and '
    'do not have. '
    'Where the delivered sources do not let you state the standard of an area, name that area in limitations; its '
    'standard then stays unstated, and the standard of another area does not stand in for it. '
    'When the packet carries problem_refresh, later readers receive this bar in place of your earlier bar. '
    'Keep what the earlier bar states for the areas that it covers, add the standard of each area that it does not '
    'cover, and give every standard in full. '
    'For a result review. '
    'The bars of the packet state one standard for each area, and you apply each of them. '
    'Judge each relation, each earlier statement and each alternative by the standard of the area that it belongs '
    'to. '
    'The standard of that area says whether a consequence there is wanted, whether a statement there is an earlier '
    'statement of the same content, and whether an alternative there is the better question. '
    'Where the grade of an item rests on such a judgment, say in the text of that item under value.rubric_evidence '
    'which area the relation, the earlier statement or the alternative belongs to, and what the standard of that '
    'area shows. '
    'Give each grade of value.rubric by the standard of the subject class of the record, one grade for each item. '
    'The thresholds for posting read these grades. '
    'A consequence or a line of work in a further area enters them as far as it is established and the standard of '
    'its own area shows it to be wanted, and no further. '
    'A grade that the statement would have by the standard of a further area belongs to the evidence text of the '
    'item, and it is not the grade of the item. '
    'When the weight of the statement lies in a further area, say so in value.reason: such a statement belongs in '
    'a record of that subject class, and the grades by the standard of this record show what it gives here. '
    'If a bar states no standard for an area that problem_areas names, say so in limitations; a claim that belongs '
    'to that area then enters no grade. '
    'No item, level or threshold changes. '
    'The response shape of this turn is unchanged: an intermediate, source-request or staged task response gives '
    'only the fields that its task owns.')


AREAS_PARAGRAPH_VERSION_V3 = 'exactory-problem-areas-v3'
AREAS_PROMPT_V3 = (
    '\n\nThe further areas of this record were delivered as units in the reading turns of this series. '
    "Find them through their inventory handles and retained cards. Their reasons are the author's "
    'descriptions and are not evidence of value.\n\n'
    "For a bar, state the standard of the record's subject class and each further area separately. "
    'Address the six bar questions for each area: active work, nearby problems, substantial advances, '
    'levels of significance and comparative priority, uninteresting questions, and questions opened by '
    'refutations. Use delivered sources of that area. Identify any area whose standard the evidence '
    'does not establish. In a refreshed bar, retain the earlier standards that still apply and give '
    'the resulting standards in full.\n\n'
    'For a result review, judge each relation, earlier statement and alternative by the standard of '
    'its own area. Identify that area and explain its contribution in value.rubric_evidence. Give each '
    "grade in value.rubric by the standard of the record's subject class. A contribution in a further "
    "area counts only to the extent established by evidence and that area's standard. A missing area "
    'standard remains a limitation. No item, level or threshold changes.\n\n'
    'A page answers only its assigned targets. A closing turn answers only its closing fields and '
    'does not rewrite page judgments.')


# Written in the second writer pass of 0.93.0 (forms T17). A later edit of the text requires a new registered version.
REFRESH_CHAIN_PROMPT = (
    '\n\nA review in place of an earlier one (exactory-problem-refresh-chain-v1). '
    'This review is a new review of the record as it is now, in place of an earlier review of yours that no '
    'longer applies to this record. No turn of the earlier review is part of it. problem_refresh names the '
    'assignment of that review, and historical_reviews holds the earlier reviews of this slot. Where the text '
    'above says that this review continues your earlier one, it means that review.')


def _has_carry(role, packet):
    return CARRY_PARAMETER in packet


def _has_accounts(role, packet):
    accounts = (packet.get('problem_evidence', {}).get('value') or {}).get('accounts')
    return (isinstance(accounts, dict) and bool(accounts)
            and (role != 'adjudicator' or packet.get('rubric_definition', {}).get('item') in
                 ('A3', 'priority', 'calibration', 'significance')))


def _has_account_probes(role, packet):
    evidence = packet.get('problem_evidence', {})
    return (_has_accounts(role, packet) and (evidence.get('value') or {}).get('accounts_version') == 2
            and any(entry['cite']['record_kind'] == 'probe' and 'origin' not in entry['cite']
                    for entry in evidence.get('account_records', [])))


def _has_changes_if_resolved(role, packet):
    value = packet.get('problem_evidence', {}).get('value') or {}
    return (bool(value.get('changes_if_resolved'))
            and (role != 'adjudicator' or packet.get('rubric_definition', {}).get('item') in ('significance', 'calibration')))


def _has_forming_candidates(role, packet):
    return any(candidate.get('source', {}).get('kind') == 'phenomenon'
               or any(item.get('kind') == 'record' and item.get('record_kind') in FORMING_RECORD_KINDS
                      for item in candidate.get('source', {}).get('evidence', []))
               for candidate in packet.get('candidates', []))


def _has_place_review(role, packet):
    # The packet of a new slate assignment holds place_review since 0.91.6. A recorded slate packet, its continuation and its repair hold none.
    return packet.get(PLACE_REVIEW_KEY, {}).get('protocol') == SLATE_PLACES_PROTOCOL


def _has_slate_delivery(role, packet):
    # The packet of a slate chain that is a session of its own holds slate_delivery since 0.93.0.
    return packet.get(SLATE_DELIVERY_KEY, {}).get('protocol') == SLATE_DELIVERY_PROTOCOL


def _has_replacement(role, packet):
    accounts = (packet.get('problem_evidence', {}).get('value') or {}).get('accounts') or {}
    return (bool(accounts.get('replacement'))
            and (role != 'adjudicator' or packet.get('rubric_definition', {}).get('item') == 'A7'))


def _has_areas(role, packet):
    return bool(packet.get('problem_areas'))


def _has_refresh_chain(role, packet):
    # A refresh outside a session of the rules v4 starts a new chain, whose packet holds no continuation.
    return 'problem_refresh' in packet and 'continuation' not in packet


def _has_delivery_notice(role, packet):
    return packet.get(DELIVERY_NOTICE_KEY, {}).get('protocol') == DELIVERY_NOTICE_PROTOCOL


def _has_capacity_notice(role, packet):
    return packet.get(CAPACITY_NOTICE_KEY, {}).get('protocol') == CAPACITY_NOTICE_PROTOCOL


@dataclass(frozen=True)
class PromptParagraph:
    name: str
    roles: Tuple[str, ...]
    condition: Callable
    versions: Tuple[Tuple[str, str], ...]


# Fixed order. Every registered paragraph has shipped: the carry text with 0.82.0,
# the accounts, slate-forming and replacement texts with 0.84.0, and the areas text
# with 0.85.0. Preserve the bytes of a shipped version, and append a new version id
# for a changed text. The tests pin the hash of each version.
PARAGRAPHS = (
    PromptParagraph('objection-carry', ('slate', 'result'), _has_carry,
                    ((CARRY_PROTOCOL, CARRY_PROMPT),)),
    PromptParagraph('accounts', ('result', 'adjudicator'), _has_accounts,
        (('exactory-problem-accounts-v1',
          '\n\nThe accounts of the statement (exactory-problem-accounts-v1). '
          'The problem evidence holds, under value.accounts, the accounts that the author recorded with the value '
          'paragraphs. '
          'They keep the conjectured answer apart from the question, and they enter each fact once, with its scope and '
          'the date on which it became available. '
          'An entry cites the evidence of another entry by its id. '
          'answer gives the status of the conjectured answer: none, forecast (an answer stated without grounds) or '
          'conjectured. '
          'answer_evidence holds each fact that tells for or against that answer, with the alternative that it tells '
          'against. '
          'boundaries holds each fact that shows a relaxation or a hypothesis to be necessary. '
          'explanatory_use holds each fact that shows what the statement organizes. '
          'alternatives holds the nearest alternatives with their roles (stronger, weaker, same_assertion with another '
          'constant or exponent, other_assertion about the same objects), and for a weaker one the surplus, which is '
          'what the statement asserts beyond it, with its status (supported, used, supported_and_used or neither). '
          'An alternative that names a form and no declared neighbour was named after the formulation: its status '
          'rests on the searches that its entry names, and the openness finding does not cover it. '
          'strength lists the range of instances, the constants, the exponents and the exactness of the statement, each '
          'with the alternative that relaxes it or the reason that none exists. '
          'relations holds each relation of the statement to a named statement or body of facts, with its standing '
          '(established or expected), and for a consequence the alternative that it is credited to. '
          'checks, gain, search_coverage, refuted_conjectures and replacement are present where the record needs them. '
          'value.derived_accounts holds what the harness computed from the records, and the author did not write it. '
          'Its checks list every run whose plan names the present text of the statement (current) or an earlier text of '
          'its lineage (earlier), with the assessed status of each failure signal, and beside each run entered as a test '
          'the probes and runs that the record held before the plan, with their questions. '
          'Its history lists the forms from which the statement descends, with the outcome of each. '
          'Its counts give the forming calls, forms, recorded comparisons, probes and runs of that lineage and of the '
          'whole exploration. '
          'account_records delivers the cited searches, the run plans with their test declarations, the forming calls '
          'and the outcomes as records. '
          'Each value paragraph lists under delivered_evidence the evidence of the entries that it cites. '
          'The harness checked the form of the entries and of their references. '
          'It did not check that an entry is true, so judge each entry against the evidence that it cites. '
          'Read the rubric with the accounts as follows. '
          'No item, level or threshold changes. '
          'Where this paragraph is stricter than an anchor above, this paragraph governs. '
          'Relations. '
          'A relation is established when an accepted result, a full reading or an admitted computation within its '
          'stated scope shows it for the present text of the statement. '
          'Compare the claim of each cited result, and the claim of its objective where the packet gives one (claim and '
          'objective_claim under results), with the relation that its entry states. '
          'A result that was proved for an earlier form or for another statement does not establish the relation for '
          'the present text. '
          'Every other relation is expected and supports no premise. '
          'Significance. '
          'The levels of B1 and B2 grade what each answer to the question would settle. '
          'A consequence is credited to the weakest named alternative that gives it, and a consequence credited to a '
          'weaker alternative does not by itself raise a level of the statement posed. '
          'Evidence for the conjectured answer adds nothing to a level. '
          'That a statement gathers others is no evidence for its answer. '
          'Priority. '
          'The objection that a neighbour is the better question is answered for a weaker alternative only when the '
          'surplus over it is supported or used. '
          'It is supported by evidence for the conjectured answer that tells against that same alternative. '
          'It is used by a consequence that is credited to the statement and wanted on grounds independent of it. '
          'A surplus that is neither, such as an exact constant or exponent that no evidence supports and no '
          'consequence uses, leaves the objection unanswered and priority below level 2. '
          'For a consequence credited to the statement, the record says for each weaker alternative whether a '
          'derivation from it was attempted and how it ended. '
          'Weigh a derivation that was not attempted as a shortfall. '
          'The record says of each stronger alternative why it was not posed. '
          'That no alternative and no earlier statement was overlooked rests on the searches of search_coverage and is '
          'qualified by what they could not reach. '
          'Accessibility. '
          'A theorem that is the statement in a neighbouring setting is evidence for the conjectured answer and is no '
          'foothold. '
          'A theorem on a subclass of the instances of the statement itself is a foothold when it gives a meaningful '
          'entry or partial progress, as class E-F requires. '
          'Calibration. '
          'Each fact stands in one account. '
          'A stronger form proved false locates a boundary, and a recovered theorem shows explanatory use. '
          'Each speaks for the conjectured answer only through the argument that its entry states. '
          'A check is a test of the statement only when its plan, frozen before the execution, named the present text, '
          'the outcome that would contradict it, and an alternative that the record held at that time with the outcome '
          'that this alternative excludes, and when nothing shows that the outcome was known before. '
          'The harness checked the order of the records, the named alternative, the assessed failure signals, and that '
          'no earlier probe or run of the record asks the question of the plan word for word. '
          'It did not establish that the outcome was unknown to the model that planned the run, whether an earlier '
          'computation covers the tested quantity under another question, or what the search for the outcome in print '
          'found. '
          'Judge these from the test declaration of the plan, the independence entry of the check, the earlier '
          'computations listed beside the test, the probes that the forming calls of the history list with the role '
          'origin, and the delivered search. '
          'If you know the outcome from a source or a table, say so and name it. '
          'The check is then an observation. '
          'A run on an earlier text is the origin of a corrected text. '
          'It stays a test of the present text only where the check names its lineage and the forming call of the '
          'correction states that the corrected text keeps the tested prediction and that the correction was not chosen '
          'with the outcome of the run. '
          'Judge that statement against the ground of the correction and the dates of the run and of the correction. '
          'A passed test is experimental support for the conjectured answer against the alternative that its plan named, '
          'and against no other. '
          'Every other computed agreement is an observation or the origin of the statement. '
          'An agreement that was in view when the text, a constant or an exponent was chosen is the origin. '
          'It is a numerical pattern and supports no answer. '
          'Weigh an agreement that was found among many tries against the delivered counts. '
          'Where nothing speaks for an answer, the record conjectures none or states one as a forecast. '
          'The value paragraphs are the public text. '
          'They state only what a cited entry carries, and they use neither the name "conjecture of the abc kind" nor '
          'a comparison with a named conjecture as a claim about the standing of the statement. '
          'Contribution. '
          'Under A3 the record says which relation holds between the statement and each earlier statement (an '
          'equivalence, a strengthening, a generalization or a new presentation of existing results), shows it, and '
          'names every earlier statement that its searches found. '
          'Give a finding on the gain in value.rubric_evidence.A3 whenever the gain part claims one, and whenever the '
          'relations hold two or more established consequences with separate grounds of which at least one is credited '
          'to the statement, whatever the author claims. '
          'A gain is an established advantage of the one statement over the list of what it gathers. '
          'Statements have separate grounds when the works read state or study each for reasons of its own and present '
          'none as a case, a refinement or a consequence of another. '
          'No statement has a gain by its form. '
          'The gain has one of three forms. '
          'Ask the questions of the form that the record claims. '
          'First form, a common structure. '
          'Is each gathered statement derived from one and the same assertion of the statement, by applying it to a '
          'family of its instances or through a proved translation? '
          'Read which assertion each derivation uses, however the statement is written. '
          'A statement from which each gathered statement follows through a clause of its own, such as a conjunction of '
          'two statements written as one inequality on a minimum, gathers them as a list. '
          'What does the one statement add to the conjunction of what it gathers? '
          'Where the record proves it stronger in a stated respect, that respect is a surplus, which is supported or '
          'used as under Priority. '
          'Where it is equivalent to the conjunction, or the relation is not known, the record names what the one '
          'statement adds and establishes it, for example a construction or a method of proof shown on proved cases of '
          'two gathered statements. '
          'Equivalence with the conjunction excludes nothing by itself. '
          'Second form, an explanatory relation. '
          'Which two bodies of facts does the statement connect? '
          'On which cases were both known independently, each with its source and its date? '
          'Does a proof, a full reading or an admitted computation show that the statement determines the facts of one '
          'from those of the other on those cases? '
          'Were the cases chosen or adjusted with the outcome in view, which makes them the origin? '
          'Third form, another proved advantage. '
          'What is the advantage, in one sentence, and which proof in the record establishes it? '
          'For reductions under which a named line of proofs reaches results that it does not reach without the '
          'statement, more than one is proved. '
          'In each form the objects of the statement are the standard ones of an area, or the gain part justifies the '
          'new definition on grounds other than what the statement gathers. '
          'A gathered statement counts whichever alternative it is credited to. '
          'The gain belongs to the statement when at least one gathered statement with separate grounds is credited to '
          'the statement itself. '
          'When every gathered statement is credited to one weaker alternative, the structure belongs to that '
          'alternative. '
          'A claimed gain that is not established fails A3 until it is shown or withdrawn. '
          'Where the judgments go. '
          'The response shape of this turn is unchanged: an intermediate, source-request or staged task response gives '
          'only the fields that its task owns. '
          'In a completed result review the assurance problem_value covers the accounts. '
          'It fails when a relation marked established is not established for the present text, when an entry stands in '
          'the wrong account, or when a claimed gain is not shown. '
          'The grades of value.rubric and the texts of value.rubric_evidence for A3, B1, B2, priority, accessibility and '
          'calibration carry the judgments above. '
          'State these findings as material objections in objections: a nearer alternative or an earlier statement that '
          'the accounts do not name, a relation that the value case relies on and that is not established for the '
          'present text, a fact in a value paragraph that no cited entry carries, and a gain that the accounts establish '
          'and the gain part does not claim. '
          'An adjudicator who receives this paragraph with a rubric definition applies it to the one item that it '
          'decides and keeps its own response shape.'),)),
    PromptParagraph('account-probes', ('result', 'adjudicator'), _has_account_probes,
                    (('exactory-problem-account-probes-v1', ACCOUNT_PROBES_PROMPT),)),
    PromptParagraph('changes-if-resolved', ('result', 'adjudicator'), _has_changes_if_resolved,
                    (('exactory-problem-changes-if-resolved-v1', CHANGES_IF_RESOLVED_PROMPT),)),
    PromptParagraph('slate-forming', ('slate',), _has_forming_candidates,
        (('exactory-problem-slate-forming-v1',
          '\n\nCandidates formed in the record (exactory-problem-slate-forming-v1). '
          'A candidate whose source.kind is phenomenon, or whose source.evidence names a forming_call or a form_outcome '
          'record, is a statement that the record formed itself and did not find in a source. '
          'Its source.reference names the starting material, the move that produced the statement, the forms that it '
          'derives from and the outcome of each. '
          'Its observation states the gain that the record expects to establish and the work that would establish it. '
          'source.evidence names the forming records, and this packet does not deliver their content. '
          'Say in limitations what you could not judge without them. '
          'A gain is an established advantage of one statement over the list of what it gathers. '
          'No statement has a gain by its form: a conjunction of known statements, a strengthening or a generalization '
          'of one named statement, a variant in one parameter, and a statement about an object that is defined so that '
          'it unpacks into known statements each need the established gain, like any other statement. '
          'The number of statements that would follow from a candidate gives it no priority, and that a statement '
          'gathers others is no evidence for its answer. '
          'For each such candidate, answer these questions in value.reason and in your objections. '
          'Which form of gain does the candidate expect: a common structure, an explanatory relation between two bodies '
          'of facts, or another proved advantage? '
          'What would the statement gather, and do the gathered statements have separate grounds, which means that the '
          'works named state or study each for reasons of its own and present none as a case, a refinement or a '
          'consequence of another? '
          'For a common structure: would each gathered statement be derived from one and the same assertion of the '
          'candidate, by applying it to a family of its instances or through a proved translation? '
          'A candidate from which each gathered statement would follow through a clause of its own, however it is '
          'written, gathers a list. '
          'How would the statement stand to the conjunction of what it gathers: equivalent, stronger in a stated '
          'respect, or not known? '
          'Where it would be equivalent, or the relation is not known, what would the one statement add, and how would '
          'the record establish that? '
          'For an explanatory relation: on which cases are both bodies of facts known independently, and can the record '
          'show on them that the statement determines the facts of one from those of the other? '
          'For another advantage: what is it, and which proof would establish it? '
          'Does a nearer alternative, among the declared neighbours or known to you, already give what the candidate '
          'names: a weaker form, the same assertion with another constant or exponent, another assertion about the same '
          'objects, or an earlier statement? '
          'What it gives is credited to that alternative. '
          'Which part of the strength of the candidate (its range of instances, a constant, an exponent, its exactness) '
          'would be neither supported by evidence for its answer nor used by a consequence that is wanted on '
          'independent grounds? '
          'Are its objects the standard ones of an area, or does it rest on a new definition that only what it gathers '
          'motivates? '
          'Can the work that the observation names establish the expected relations and the gain, and which check or '
          'attack would refute the candidate first? '
          'The potential grades of such a candidate grade what the record would establish if the relations that it '
          'marks as expected are proved. '
          'Give level 1 where the expected gain rests on assertion, and say what evidence would raise it. '
          'Where a candidate gathers a list, where a nearer alternative already gives what it names, or where it rests '
          'on a numerical pattern, such as a bound or a constant fitted to computed values, say so as an objection that '
          'names the candidate in candidate_ids. '
          'The response shape of this turn is unchanged.'),
         ('exactory-problem-slate-forming-v2', SLATE_FORMING_PROMPT),
         ('exactory-problem-slate-forming-v3', SLATE_FORMING_PROMPT_V3))),
    PromptParagraph('slate-places', ('slate',), _has_place_review,
                    ((SLATE_PLACES_PROTOCOL, SLATE_PLACES_PROMPT),
                     ('exactory-problem-slate-places-v2', SLATE_PLACES_PROMPT_V2))),
    PromptParagraph('slate-delivery', ('slate',), _has_slate_delivery,
                    ((SLATE_DELIVERY_PROTOCOL, SLATE_DELIVERY_PROMPT),)),
    PromptParagraph('replacement', ('result', 'adjudicator'), _has_replacement,
        (('exactory-problem-replacement-v1',
          '\n\nA statement posed in place of a refuted one (exactory-problem-replacement-v1). '
          'The accounts of this statement hold a replacement part, value.accounts.replacement. '
          'Each entry names one refuted statement, with the refuting evidence and one account in words of how the '
          'present statement stands to it. '
          'The refuted statement is a refuted conjecture that the question concerns (refuted_id, an entry of '
          'refuted_conjectures), or a form that this record held as its expected statement and that a check or a proof '
          'refuted (form_id, a form of a delivered forming call). '
          'Item A7 is unchanged, and its test of purpose decides. '
          'Read the purpose from the question and its value case, not from its surface form. '
          'A statement posed in place of a refuted one meets three necessary conditions, of which none is sufficient. '
          'First, it speaks about every object of the refuted statement, the counterexamples among them, and says '
          'something of substance about them. '
          'Second, no clause of it and nothing that it leaves open is the refuted assertion on a class of objects. '
          'A case in which the refuted assertion is already a theorem is not left open. '
          'Third, the place at which it sets its bound, threshold or exponent is fixed by a stated ground other than how '
          'far the known counterexamples reach, such as a theorem, a derivation or a structural fact. '
          'A statement that keeps the refuted assertion on a class that leaves out the counterexamples fails the second '
          'condition, also when it adds a weaker bound on the rest. '
          'A statement that moves a constant or an exponent of the refuted assertion to a value that the known '
          'counterexamples have not reached fails the third condition. '
          'A statement that fails one of the three conditions fails A7. '
          'A statement that meets all three is still judged by its purpose: it fails A7 when its purpose is to find '
          'where the refuted statement still holds, with a value case that rests on that survival. '
          'Questions about the mechanism or the structure of the counterexamples and about the results that fall with '
          'the refuted statement stay admitted as A7 states them, and the first condition is not asked of them. '
          'A stronger form that the record wrote as an alternative, to test whether a hypothesis is necessary, and '
          'refuted, is evidence that locates a boundary and is no refuted statement in this sense. '
          'Check each condition against the statement, the refuting evidence and the account of each entry. '
          'Say in value.rubric_evidence.A7 which conditions hold, which fail, and what the purpose of the question is. '
          'The grade stays in value.rubric.admission.A7. '
          'If the question concerns a refuted conjecture that refuted_conjectures does not name, state that as a '
          'material objection in objections. '
          'The response shape of this turn is unchanged: an intermediate, source-request or staged task response gives '
          'only the fields that its task owns. '
          'An adjudicator who receives this paragraph with the definition of A7 decides by this reading only whether '
          'the question is of the excluded kind, and keeps its own response shape.'),)),
    PromptParagraph('areas', ('bar', 'result'), _has_areas,
        (('exactory-problem-areas-v1',
          '\n\nThe further areas of the record (exactory-problem-areas-v1). '
          'The statements of this record concern more than one area of mathematics. '
          'The area of the packet is the subject class of the record. '
          'It is the area of the post, and it was fixed when the record was opened. '
          'problem_areas lists each further area, with its subject class (area) and the reason for naming it. '
          'The reason is the description of the author. '
          'Read it to find the part of that area which the field question touches, and take it as no evidence of '
          'value. '
          'For a bar. '
          'State the standard of each area separately: once for the subject class of the record, and once for each '
          'further area. '
          'For each area, answer the six points of a bar (First to Sixth above) for that area alone: its active lines of '
          'work with the works that show the activity; its nearest known problems and conjectures, with what a '
          'resolution of each would give; what it counts as a substantial advance; the meaning that its specialists give '
          'to levels 2 and 3, on each ground of significance and for comparative priority; what makes a question '
          'uninteresting there; and its refuted conjectures, with the questions that each refutation opens. '
          'For a further area, the field is the part of its subject class that the field question of the packet and the '
          'reason of its entry point to. '
          'Write the standards one after another in value.reason, each under the name of its subject class, and begin '
          'with the subject class of the record. '
          'Rest each standard on delivered sources of its own area, and request the sources of an area that you need and '
          'do not have. '
          'Where the delivered sources do not let you state the standard of an area, name that area in limitations; its '
          'standard then stays unstated, and the standard of another area does not stand in for it. '
          'When the packet carries problem_refresh, this bar continues your earlier bar, and later readers receive it in '
          'place of that bar. '
          'Keep what the earlier bar states for the areas that it covers, add the standard of each area that it does not '
          'cover, and give every standard in full. '
          'For a result review. '
          'The bars of the packet state one standard for each area, and you apply each of them. '
          'Judge each relation, each earlier statement and each alternative by the standard of the area that it belongs '
          'to. '
          'The standard of that area says whether a consequence there is wanted, whether a statement there is an earlier '
          'statement of the same content, and whether an alternative there is the better question. '
          'Where the grade of an item rests on such a judgment, say in the text of that item under value.rubric_evidence '
          'which area the relation, the earlier statement or the alternative belongs to, and what the standard of that '
          'area shows. '
          'Give each grade of value.rubric by the standard of the subject class of the record, one grade for each item. '
          'The thresholds for posting read these grades. '
          'A consequence or a line of work in a further area enters them as far as it is established and the standard of '
          'its own area shows it to be wanted, and no further. '
          'A grade that the statement would have by the standard of a further area belongs to the evidence text of the '
          'item, and it is not the grade of the item. '
          'When the weight of the statement lies in a further area, say so in value.reason: such a statement belongs in '
          'a record of that subject class, and the grades by the standard of this record show what it gives here. '
          'If a bar states no standard for an area that problem_areas names, say so in limitations; a claim that belongs '
          'to that area then enters no grade. '
          'No item, level or threshold changes. '
          'The response shape of this turn is unchanged: an intermediate, source-request or staged task response gives '
          'only the fields that its task owns.'),
         ('exactory-problem-areas-v2', AREAS_PROMPT_V2),
         (AREAS_PARAGRAPH_VERSION_V3, AREAS_PROMPT_V3))),
    PromptParagraph('refresh-chain', ('bar', 'slate', 'result'), _has_refresh_chain,
                    (('exactory-problem-refresh-chain-v1', REFRESH_CHAIN_PROMPT),)),
    PromptParagraph('capacity-notice', ('bar', 'slate', 'result'), _has_capacity_notice,
                    ((CAPACITY_NOTICE_PROTOCOL, CAPACITY_NOTICE_PROMPT),)),
    PromptParagraph('delivery-notice', ('bar', 'slate', 'result'), _has_delivery_notice,
                    ((DELIVERY_NOTICE_PROTOCOL, DELIVERY_NOTICE_PROMPT),)),
    PromptParagraph('unread-final', ('native_math',), _has_unread_final,
                    ((UNREAD_FINAL_PARAGRAPH_VERSION, UNREAD_FINAL_PROMPT),
                     (UNREAD_CLOSING_PARAGRAPH_VERSION, UNREAD_CLOSING_PROMPT))),
    PromptParagraph('finding-units', ('native_math',), _has_finding_units,
                    ((FINDING_UNITS_PARAGRAPH_VERSION, FINDING_UNITS_PROMPT),
                     (FINDING_UNITS_PARAGRAPH_VERSION_V2, FINDING_UNITS_PROMPT_V2))),
    PromptParagraph('reading-notes-cost', ('native_math',), _has_notes_cost,
                    ((NOTES_COST_PARAGRAPH_VERSION, NOTES_COST_PROMPT),)),
    PromptParagraph('reading-list-rows', ('native_math',), _has_list_rows,
                    ((LIST_ROWS_PARAGRAPH_VERSION, LIST_ROWS_PROMPT),)),
    PromptParagraph('session-closing-notes', ('bar', 'slate', 'result'), _has_session_closing_notes,
                    ((SESSION_CLOSING_NOTES_VERSION, SESSION_CLOSING_NOTES_PROMPT),)),
    PromptParagraph('math-v2-handle-roles', ('native_math',), _has_math_v2_handle_roles,
                    ((MATH_V2_HANDLE_ROLES_VERSION, MATH_V2_HANDLE_ROLES_PROMPT),)),
    PromptParagraph('output-refusal-whole', ('bar', 'slate', 'result', 'adjudicator', 'verification', 'native_math', 'manuscript', 'standalone'),
                    _has_whole_refusal, ((REFUSAL_PARAGRAPH_VERSIONS['whole'], REFUSAL_WHOLE_PROMPT),
                                        (REFUSAL_PARAGRAPH_VERSIONS_V2['whole'], REFUSAL_WHOLE_PROMPT_V2))),
    PromptParagraph('output-refusal-bounded', ('bar', 'slate', 'result', 'adjudicator', 'verification', 'native_math', 'manuscript', 'standalone'),
                    _has_bounded_refusal, ((REFUSAL_PARAGRAPH_VERSIONS['bounded'], REFUSAL_BOUNDED_PROMPT),
                                          (REFUSAL_PARAGRAPH_VERSIONS_V2['bounded'], REFUSAL_BOUNDED_PROMPT_V2))))


# Preserve the released registry view for consumers that inventory its frozen bytes. Runtime selection and replay
# use the complete registry below; capacity planners adopting these additions must use the same complete view.
SUPPLEMENTAL_PARAGRAPHS = (
    PromptParagraph('normalized-quotes', ('native_math', 'bar', 'slate', 'result'), _has_normalized_quotes,
                    ((NORMALIZED_QUOTES_CONTRACT, NORMALIZED_QUOTES_PROMPT),)),
    PromptParagraph('openness-gap-basis', ('native_math',), _has_gap_basis,
                    ((GAP_BASIS_VERSION, GAP_BASIS_PROMPT),)),
    PromptParagraph('openness-refused-grounds', ('result',), _has_refused_grounds,
                    ((REFUSED_GROUNDS_VERSION, REFUSED_GROUNDS_PROMPT),)),
    PromptParagraph('openness-gap-basis-notice', ('native_math',), _has_gap_notice,
                    ((GAP_NOTICE_VERSION, GAP_NOTICE_PROMPT),)))


def list_prompt_paragraphs():
    """Return all supported versions in runtime order, retaining the released registry interface."""
    result, inserted = [], False
    for paragraph in PARAGRAPHS:
        if paragraph.name.startswith('output-refusal-'):
            if not inserted:
                result.extend(SUPPLEMENTAL_PARAGRAPHS)
                inserted = True
            form = paragraph.name[len('output-refusal-'):]
            version = REFUSAL_PARAGRAPH_VERSIONS_V2[form]
            if not any(key == version for key, _ in paragraph.versions):
                paragraph = PromptParagraph(paragraph.name, paragraph.roles, paragraph.condition,
                    paragraph.versions + ((version, REFUSAL_WHOLE_PROMPT_V2 if form == 'whole' else REFUSAL_BOUNDED_PROMPT_V2),))
        result.append(paragraph)
    if not inserted:
        result.extend(SUPPLEMENTAL_PARAGRAPHS)
    return tuple(result)


# The forms of a turn to which a paragraph version can be limited (rows S22 and P11 of the second writer pass): a
# turn of a session under the rules v4, a final, page or closing turn of a series of the parts protocol v3, another
# turn of such a series, and every other prompt.
SESSION_V4_FORM = 'session_v4'
PARTS_V3_FINAL_FORM = 'parts_v3_final'
PARTS_V3_TURN_FORM = 'parts_v3_turn'
BASE_FORM = 'base'
# The forms that a version serves, where it does not serve every form. A new assignment selects the last version that
# serves the form of its turn, and no version of a paragraph that no version serves in that form.
VERSION_FORMS = {
    'exactory-problem-slate-forming-v3': (SESSION_V4_FORM,),
    SLATE_PLACES_PROTOCOL: (BASE_FORM, SESSION_V4_FORM),
    'exactory-problem-slate-places-v2': (PARTS_V3_FINAL_FORM,),
    'exactory-problem-areas-v2': (SESSION_V4_FORM,),
    AREAS_PARAGRAPH_VERSION_V3: (PARTS_V3_FINAL_FORM,),
    'exactory-problem-refresh-chain-v1': (BASE_FORM,)}


def find_turn_form(packet, session_rules=None):
    """The form of the turn of this packet. session_rules names the rules of a session that the packet does not name:
    the logical packet of a chain of the rules v4 names the rules v3."""
    from .review_parts_v3 import PROTOCOL as PARTS_V3_PROTOCOL
    from .review_session_v4 import PROTOCOL as SESSION_V4_RULES
    if session_rules == SESSION_V4_RULES:
        return SESSION_V4_FORM
    header = packet.get('review_parts', {})
    if header.get('protocol') != PARTS_V3_PROTOCOL:
        return BASE_FORM
    if header.get('kind') == 'final' and header.get('final_form') in (None, 'page', 'closing'):
        return PARTS_V3_FINAL_FORM
    return PARTS_V3_TURN_FORM


def serves_form(version, form):
    return form in VERSION_FORMS.get(version, (form,))


def has_only_shared_paragraphs(versions):
    shared = [version for paragraph in list_prompt_paragraphs() if paragraph.name in SHARED_PARAGRAPH_NAMES
              for version, _ in paragraph.versions]
    return isinstance(versions, list) and all(version in shared for version in versions)


def has_capacity_paragraph(versions):
    return any(version in versions for paragraph in list_prompt_paragraphs() if paragraph.name == 'capacity-notice'
               for version, _ in paragraph.versions)


def select_prompt_parameters(role, packet, *, prior_prompt=None, session_rules=None, capacity_plan=None,
                             turn_kind=None):
    """Select the paragraphs called for by this delivered packet, including compact task contexts, in the versions
    that serve the form of its turn (find_turn_form, with session_rules)."""
    contracts = (capacity_plan or {}).get('prompt_contracts', {})
    enabled = contracts.get('paragraph_versions', []) if contracts.get('protocol') == PROMPT_CONTRACTS_PROTOCOL else []
    if capacity_plan is None and prior_prompt is not None:
        # A prompt-only replay retains its recorded additions. Chain authentication separately checks its plan.
        enabled = prior_prompt.get('parameters', {}).get(PARAMETER, [])
    merged_contracts = tuple(dict.fromkeys(
        tuple(getattr(packet, 'prompt_contract_versions', ())) + tuple(enabled)))
    packet = _ContractPacket(
        dict(packet, _prompt_contract_versions=merged_contracts, _prompt_turn_kind=turn_kind),
        merged_contracts)
    problem = packet.get('subject', {}).get('kind') == 'problem'
    if (not problem and not _has_delivery_notice(role, packet) and 'output_refusal' not in packet
            and not _has_unread_final(role, packet) and not _has_finding_units(role, packet)
            and not _has_notes_cost(role, packet) and not _has_list_rows(role, packet)
            and not _has_gap_basis(role, packet) and not _has_normalized_quotes(role, packet)
            and not _has_session_closing_notes(role, packet) and not _has_math_v2_handle_roles(role, packet)):
        return {}
    conditions = (packet.get(CONDITIONS) if 'value' not in packet.get('problem_evidence', {}) else None)
    from .bar_sources import PROTOCOL_V3
    indexed_closing = 'closing' in packet.get('reading_final', {}) and 'finding_index' in packet
    previous = set((prior_prompt or {}).get('parameters', {}).get(PARAMETER, []))
    form = find_turn_form(packet, session_rules)
    versions = []
    for paragraph in list_prompt_paragraphs()[1:]:
        if role not in paragraph.roles or (not problem and paragraph.name not in SHARED_PARAGRAPH_NAMES):
            continue
        if (paragraph.name == 'areas' and form == PARTS_V3_FINAL_FORM
                and 'areas' in packet.get(CONDITIONS, [])):
            applies = True
        elif conditions is not None and paragraph.name not in (
                'delivery-notice', 'capacity-notice', 'output-refusal-whole', 'output-refusal-bounded',
                'openness-gap-basis-notice', 'session-closing-notes', 'math-v2-handle-roles', 'normalized-quotes'):
            applies = paragraph.name in conditions
        else:
            applies = paragraph.condition(role, packet)
        if paragraph.name == 'openness-gap-basis' and prior_prompt is not None and 'reading_final' in packet:
            applies = GAP_BASIS_VERSION in previous
        if not applies:
            continue
        if paragraph.name in ('openness-gap-basis', 'openness-refused-grounds', 'normalized-quotes') and prior_prompt is not None:
            if not any(version in previous for version, _ in paragraph.versions):
                continue
        if paragraph.name in ('output-refusal-whole', 'output-refusal-bounded'):
            versions.append(refusal_paragraph_version(packet['output_refusal']))
            continue
        if paragraph.name == 'areas' and form == PARTS_V3_FINAL_FORM:
            # The frame keeps this condition only when its saved plan selects v3.
            versions.append(AREAS_PARAGRAPH_VERSION_V3 if 'areas' in packet.get(CONDITIONS, [])
                            else paragraph.versions[0][0])
            continue
        if paragraph.name == 'unread-final':
            # The kind of the turn decides this text, also in a replacement that changes the kind.
            versions.append(paragraph.versions[-1 if indexed_closing else 0][0])
            continue
        if paragraph.name == 'finding-units':
            # The frame members of the chain decide this text; a chain that a release recorded without them keeps
            # the first version.
            versions.append(paragraph.versions[-1 if _has_notes_cost(role, packet) else 0][0])
            continue
        served = [version for version, _ in paragraph.versions if serves_form(version, form)]
        if paragraph.name in ('session-closing-notes', 'math-v2-handle-roles'):
            versions.extend(version for version in served if version in enabled)
            continue
        if not served:
            continue
            continue
        earlier = paragraph.name == 'slate-forming' and packet.get('source_rules') != PROTOCOL_V3
        versions.append(next((version for version in served if version in previous), served[0 if earlier else -1]))
    if role in list_prompt_paragraphs()[0].roles and _has_carry(role, packet):
        carry_version = list_prompt_paragraphs()[0].versions[-1][0]
        if carry_version != CARRY_PROTOCOL:
            versions.insert(0, carry_version)
    parameters = {PARAMETER: versions} if versions else {}
    if role in list_prompt_paragraphs()[0].roles and _has_carry(role, packet):
        parameters[CARRY_PARAMETER] = packet[CARRY_PARAMETER]
    if has_capacity_paragraph(versions):
        parameters[CAPACITY_PARAMETER] = packet[CAPACITY_NOTICE_KEY]
    return parameters


def preserve_prompt_conditions(role, source, packet):
    """Keep the applicability facts when a staged task or continuation elides the delivered value."""
    selected = select_prompt_parameters(role, source).get(PARAMETER, [])
    names = [paragraph.name for paragraph in list_prompt_paragraphs()[1:]
             if any(version in selected for version, _ in paragraph.versions)]
    if names:
        packet[CONDITIONS] = names


def read_paragraph_parameters(prompt):
    """Replay the paragraph versions of an existing assignment when sizing another turn."""
    parameters = prompt['parameters']
    return {key: parameters[key] for key in (CARRY_PARAMETER, PARAMETER, CAPACITY_PARAMETER) if key in parameters}


def _select_versions(role, carried, versions):
    if versions is None:
        versions = []
    if not isinstance(versions, list) or not all(isinstance(version, str) for version in versions):
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)
    carry_versions = [version for version, _ in list_prompt_paragraphs()[0].versions if version in versions]
    # The original text version is implicit in the 0.82.0 marker; later text ids are explicit.
    if CARRY_PROTOCOL in versions or carry_versions and carried is None:
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)
    if carried is not None:
        fields(carried, ('protocol', 'import_set_digest'))
        if carried['protocol'] != CARRY_PROTOCOL or role not in list_prompt_paragraphs()[0].roles:
            raise ResearchError('invalid_review_context', 'Carried objection prompts belong to slate and result assignments')
    requested = ([CARRY_PROTOCOL] if carried is not None and not carry_versions else []) + versions
    selected = [(version, text) for paragraph in list_prompt_paragraphs() if role in paragraph.roles
                for version, text in paragraph.versions if version in requested]
    if requested != [version for version, _ in selected]:
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)
    # Two historical versions of one paragraph cannot appear on the same prompt.
    if any(sum(version in requested for version, _ in paragraph.versions) > 1 for paragraph in list_prompt_paragraphs()):
        raise ResearchError('invalid_review_context', INVALID_CONTEXT)
    return selected


def _render_selected_paragraphs(selected, capacity):
    capacity_versions = [version for paragraph in list_prompt_paragraphs() if paragraph.name == 'capacity-notice'
                         for version, _ in paragraph.versions]
    has_capacity = has_capacity_paragraph([version for version, _ in selected])
    if has_capacity:
        from .review_route_capacity import TURN_KINDS
        if (not isinstance(capacity, dict)
                or set(capacity) != {'protocol', 'kind', 'output_tokens', 'answer_bound'}
                or capacity['protocol'] != CAPACITY_NOTICE_PROTOCOL or capacity['kind'] not in TURN_KINDS
                or any(type(capacity[key]) is not int or capacity[key] <= 0
                       for key in ('output_tokens', 'answer_bound'))):
            raise ResearchError('invalid_review_context', INVALID_CAPACITY_NOTICE)
    elif capacity is not None:
        raise ResearchError('invalid_review_context', INVALID_CAPACITY_NOTICE)
    return ''.join(text.format(**capacity) if version in capacity_versions else text
                   for version, text in selected)


def append_prompt_paragraphs(base, role, carried=None, versions=None, capacity=None):
    selected = _select_versions(role, carried, versions)
    return _append_selected_paragraphs(base, carried, versions, selected, capacity)


def _append_selected_paragraphs(base, carried, versions, selected, capacity=None):
    parameters = dict(base['parameters'])
    if carried is not None:
        parameters[CARRY_PARAMETER] = carried
    if versions:
        parameters[PARAMETER] = list(versions)
    text = base['text'] + _render_selected_paragraphs(selected, capacity)
    if capacity is not None:
        parameters[CAPACITY_PARAMETER] = dict(capacity)
    return dict(template_id=base['template_id'] + _describe_template_suffix(selected),
                template_hash=digest(text), rendered_prompt_hash=digest(text), parameters=parameters, text=text)


def _describe_template_suffix(selected):
    return ''.join('/' + version[len('exactory-problem-') if version.startswith('exactory-problem-')
                               else len('exactory-'):] for version, _ in selected
                   if version not in tuple(ALL_REFUSAL_PARAGRAPH_VERSIONS) + (GAP_BASIS_VERSION, NORMALIZED_QUOTES_CONTRACT,
                                                                                    UNREAD_FINAL_PARAGRAPH_VERSION,
                                                                                    UNREAD_CLOSING_PARAGRAPH_VERSION,
                                                                                    FINDING_UNITS_PARAGRAPH_VERSION,
                                                                                    FINDING_UNITS_PARAGRAPH_VERSION_V2,
                                                                                    NOTES_COST_PARAGRAPH_VERSION,
                                                                                    LIST_ROWS_PARAGRAPH_VERSION))


def strip_prompt_paragraphs(prompt, role):
    """Return the exact base envelope, or None for an unregistered or altered addition."""
    parameters = prompt.get('parameters', {})
    if PARAMETER not in parameters and CARRY_PARAMETER not in parameters and CAPACITY_PARAMETER not in parameters:
        return prompt
    versions = parameters.get(PARAMETER)
    if PARAMETER in parameters and not versions:
        return None
    try:
        selected = _select_versions(role, parameters.get(CARRY_PARAMETER), versions)
        suffix = _render_selected_paragraphs(selected, parameters.get(CAPACITY_PARAMETER))
    except (ResearchError, TypeError, KeyError):
        return None
    template_suffix = _describe_template_suffix(selected)
    if not selected or not prompt.get('text', '').endswith(suffix) or not prompt.get('template_id', '').endswith(template_suffix):
        return None
    base_parameters = {key: value for key, value in parameters.items() if key not in (PARAMETER, CARRY_PARAMETER, CAPACITY_PARAMETER)}
    text = prompt['text'][:-len(suffix)]
    base = dict(template_id=(prompt['template_id'][:-len(template_suffix)] if template_suffix else prompt['template_id']), template_hash=digest(text),
                rendered_prompt_hash=digest(text), parameters=base_parameters, text=text)
    return base if _append_selected_paragraphs(base, parameters.get(CARRY_PARAMETER), versions, selected,
                                              parameters.get(CAPACITY_PARAMETER)) == prompt else None


def matches_packet_paragraphs(prompt, role, packet, *, capacity_plan=None):
    """Check applicability by paragraph family, retaining any admitted historical version."""
    actual = prompt.get('parameters', {})
    expected = select_prompt_parameters(role, packet, prior_prompt=prompt, capacity_plan=capacity_plan)
    if actual.get(CARRY_PARAMETER) != expected.get(CARRY_PARAMETER):
        return False
    if actual.get(CAPACITY_PARAMETER) != expected.get(CAPACITY_PARAMETER):
        return False
    versions = actual.get(PARAMETER, [])
    wanted = expected.get(PARAMETER, [])
    if ([v for v in versions if v in ALL_REFUSAL_PARAGRAPH_VERSIONS]
            != [v for v in wanted if v in ALL_REFUSAL_PARAGRAPH_VERSIONS]):
        return False
    return all(any(version in versions for version, _ in paragraph.versions)
               == any(version in wanted for version, _ in paragraph.versions) for paragraph in list_prompt_paragraphs()[1:])


def append_rubric_definition(packet):
    """Refresh the applicable paragraph beside the retained normative anchor for a new assignment."""
    definition = packet['rubric_definition']['definition']
    for paragraph in reversed(list_prompt_paragraphs()):
        for _, text in paragraph.versions:
            if definition.endswith(text):
                definition = definition[:-len(text)]
    selected = select_prompt_parameters('adjudicator', packet).get(PARAMETER, [])
    packet['rubric_definition']['definition'] = definition + ''.join(
        text for paragraph in list_prompt_paragraphs() for version, text in paragraph.versions if version in selected)
