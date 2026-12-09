"""Match normalized quotations to exact, contiguous source substrings."""

from __future__ import annotations

from array import array
import unicodedata


NORMALIZED_QUOTES_CONTRACT = 'exactory-review-normalized-quotes-v1'
NORMALIZATION_ALGORITHM = 'exactory-review-text-normalization-v2'
NORMALIZED_QUOTES_PARAGRAPH = (
    'For excerpts and passage anchors in this assignment, Unicode composition, compatibility forms and whitespace '
    'may differ from the delivered text. All other characters and their order must match. The harness retains the '
    'original source characters and their location. An anchor that does not occur produces a passage response '
    'with status not_found; it supplies no evidence. Repeating an anchor that already returned not_found for the '
    'same unit after normalization is refused. After 2 consecutive unsuccessful passage rounds without a delivered '
    'passage, another absent anchor is refused until a delivered passage resets the count. An excerpt that does '
    'not match is refused with the matching prefix length and a bounded source window at the first difference.')
EXCERPT_MISMATCH_MESSAGE = (
    'The excerpt at {path} does not match the text delivered for {unit}. The first {matching_prefix_characters} '
    'characters match after normalization. The source window begins at the first difference.')
REPEATED_ANCHOR_MISS_ERR_MSG = (
    'The passage anchor at {path} already returned not_found for {unit} after normalization. '
    'Request an anchor that occurs in {unit} or request a different unit.')
CONSECUTIVE_ANCHOR_MISS_ERR_MSG = (
    'The passage anchor at {path} does not occur in {unit}, and this chain already has '
    '{consecutive_passage_misses} consecutive unsuccessful passage rounds (limit {limit}). '
    'Deliver a matching passage to reset the count.')


def normalize_text(value: str) -> str:
    """Return the quotation contract's whole-string NFKC and collapsed whitespace."""
    return ' '.join(unicodedata.normalize('NFKC', value).split())


def passage_miss_seen(misses, request, *, contract=None):
    """Compare absent anchors under the saved contract, retaining legacy equality."""
    def identity(row):
        anchor = row['anchor']
        if contract == NORMALIZED_QUOTES_CONTRACT and anchor is not None:
            anchor = normalize_text(anchor)
        return row['unit'], anchor
    selected = identity(request)
    return any(identity(miss) == selected for miss in misses)


def normalize_with_intervals(value: str) -> tuple[str, list[tuple[int, int]]]:
    """Return whole-string NFKC with collapsed, trimmed whitespace and source intervals.

    Each half-open interval contains every source character contributing to its
    normalized character. Intervals can overlap or run backwards after canonical
    reordering. A substring match must also verify its original source substring.
    """
    normalized, intervals, _ = _map_normalization(value)
    return normalized, intervals


def _map_normalization(value):
    whole = unicodedata.normalize('NFKC', value)
    ordered, marks = [], []
    for offset, character in enumerate(value):
        for decomposed in unicodedata.normalize('NFKD', character):
            item = (decomposed, (offset,))
            if unicodedata.combining(decomposed):
                marks.append(item)
            else:
                ordered.extend(sorted(marks, key=lambda row: unicodedata.combining(row[0])))
                marks.clear()
                ordered.append(item)
    ordered.extend(sorted(marks, key=lambda row: unicodedata.combining(row[0])))

    composed, starter, previous_class = [], None, 0
    for character, origins in ordered:
        combining_class = unicodedata.combining(character)
        if starter is not None and (previous_class < combining_class or previous_class == 0):
            replacement = unicodedata.normalize('NFC', composed[starter][0] + character)
            if len(replacement) == 1:
                composed[starter] = (replacement, composed[starter][1] + origins)
                continue
        if combining_class == 0:
            starter = len(composed)
        composed.append((character, origins))
        previous_class = combining_class
    if ''.join(character for character, _ in composed) != whole:
        raise ValueError('Source interval mapping disagrees with whole-string NFKC.')

    collapsed = []
    for character, origins in composed:
        if character.isspace():
            if collapsed:
                if collapsed[-1][0] == ' ':
                    collapsed[-1][1].extend(origins)
                else:
                    collapsed.append((' ', list(origins)))
        else:
            collapsed.append((character, list(origins)))
    if collapsed and collapsed[-1][0] == ' ':
        collapsed.pop()
    intervals, owners = [], [[len(collapsed), -1] for _ in value]
    for index, (character, origins) in enumerate(collapsed):
        intervals.append((min(origins), max(origins) + 1))
        # Boundary whitespace emitted by a compatibility character may disappear
        # when its source substring is normalized alone. Only nonspace ownership
        # can prevent that substring from matching; internal spaces still have to
        # occur in the contiguous normalized match.
        if character != ' ':
            for origin in origins:
                owners[origin][0] = min(owners[origin][0], index)
                owners[origin][1] = max(owners[origin][1], index)
    return ''.join(character for character, _ in collapsed), intervals, owners


def _build_interval_tree(intervals):
    """Build linear storage for logarithmic interval-envelope queries."""
    size = 1
    while size < len(intervals):
        size *= 2
    minimum = array('q', [2 ** 63 - 1]) * (2 * size)
    maximum = array('q', [-1]) * (2 * size)
    for index, (start, end) in enumerate(intervals, size):
        minimum[index], maximum[index] = start, end
    for index in range(size - 1, 0, -1):
        minimum[index] = min(minimum[2 * index], minimum[2 * index + 1])
        maximum[index] = max(maximum[2 * index], maximum[2 * index + 1])
    return size, minimum, maximum


def _find_interval_envelope(tree, start, end):
    size, minimum, maximum = tree
    start, end = start + size, end + size
    low, high = 2 ** 63 - 1, -1
    while start < end:
        if start % 2:
            low, high = min(low, minimum[start]), max(high, maximum[start])
            start += 1
        if end % 2:
            end -= 1
            low, high = min(low, minimum[end]), max(high, maximum[end])
        start //= 2
        end //= 2
    return low, high


def _walk_prefixes(source, phrase):
    """Yield each ending position's longest phrase prefix in linear total time."""
    if not phrase:
        return
    fallback = [0] * len(phrase)
    matched = 0
    for index in range(1, len(phrase)):
        while matched and phrase[index] != phrase[matched]:
            matched = fallback[matched - 1]
        if phrase[index] == phrase[matched]:
            matched += 1
        fallback[index] = matched
    matched = 0
    for index, character in enumerate(source):
        while matched and (matched == len(phrase) or character != phrase[matched]):
            matched = fallback[matched - 1]
        if character == phrase[matched]:
            matched += 1
        yield index - matched + 1, matched


def find_text_match(source: str, text: str, *, start: int = 0) -> dict | None:
    """Find the first normalized match and return exact source text and offsets.

    ``start`` is the source span's offset in its unit. Empty normalized quotations
    supply no match. Ownership queries reject partial compatibility expansions and
    omitted reordered marks before the final exact-substring normalization check.
    Repeated candidates take O(log n) each, rather than rescanning their substrings.
    """
    normalized, intervals, owners = _map_normalization(source)
    phrase = normalize_text(text)
    if not phrase:
        return None
    spans = ownership = None
    for position, matched in _walk_prefixes(normalized, phrase):
        if matched != len(phrase):
            continue
        if spans is None:
            spans = _build_interval_tree(intervals)
            ownership = _build_interval_tree(owners)
        stop = position + len(phrase)
        low, high = _find_interval_envelope(spans, position, stop)
        first, last = _find_interval_envelope(ownership, low, high)
        if first >= position and last < stop:
            # Every character of this original span contributes only to this
            # match. This rules out partial expansions and reordered omissions
            # before normalizing any candidate substring.
            original = source[low:high]
            if normalize_text(original) == phrase:
                return dict(start=start + low, end=start + high, text=original)
    return None


def _count_complete_prefix(intervals, owners, matched):
    """Count a reviewer prefix without splitting expansions or compositions."""
    if matched == 0:
        return 0
    complete, highest, examined, required_end = 0, -1, 0, 0
    for offset, (_, last) in enumerate(owners):
        highest = max(highest, last)
        if highest >= matched:
            break
        while examined <= highest:
            required_end = max(required_end, intervals[examined][1])
            examined += 1
        if required_end <= offset + 1:
            complete = offset + 1
    return complete


def describe_text_mismatch(source: str, text: str, *, start: int = 0) -> dict:
    """Describe the longest normalized prefix anywhere, with an earliest-source tie.

    ``normalized_matching_prefix_characters`` counts normalized characters.
    ``matching_prefix_characters`` conservatively counts a complete original
    reviewer prefix: an original character is never counted for only part of its
    expansion or composition. The source window has at most 120 original
    characters, beginning at the source interval of the first normalized
    difference, or at the span's end if the source is exhausted. All offsets are
    absolute. Prefix search uses linear KMP and logarithmic interval queries,
    with linear storage, including long repetitive inputs.
    """
    normalized, intervals, _ = _map_normalization(source)
    phrase, reviewer_intervals, owners = _map_normalization(text)
    spans = None
    best = 0
    if intervals:
        best_position = min(range(len(intervals)), key=lambda idx: (intervals[idx][0], idx))
        source_position = intervals[best_position][0]
    else:
        best_position, source_position = 0, 0
    for position, matched in _walk_prefixes(normalized, phrase):
        if matched == 0 or matched < best:
            continue
        if spans is None:
            spans = _build_interval_tree(intervals)
        low, _ = _find_interval_envelope(spans, position, position + matched)
        if matched > best or (low, position) < (source_position, best_position):
            best, best_position, source_position = matched, position, low
    difference = best_position + best
    window_start = intervals[difference][0] if difference < len(intervals) else len(source)
    return dict(normalized_matching_prefix_characters=best,
                matching_prefix_characters=_count_complete_prefix(reviewer_intervals, owners, best),
                source_start=start + source_position, source_window_start=start + window_start,
                source_window=source[window_start:window_start + 120])
