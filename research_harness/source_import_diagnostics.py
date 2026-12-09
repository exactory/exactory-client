"""Describe search dispositions for rows that could not become imported works."""

from __future__ import annotations


def describe_row_dispositions(pending, *, source_id=None):
    """Return guidance only for nonnegative integer indexes of invalid works."""
    indexes = sorted({item['index'] for item in pending if item.get('code') == 'invalid_work'
                      and type(item.get('index')) is int and item['index'] >= 0})
    if not indexes:
        return None
    guidance = {'indexes': indexes, 'message':
        'These returned rows could not be imported as works. A search that binds this response must account for '
        'each listed row with row_dispositions: [{source_id, index, reason}]. Without a disposition, the row '
        'remains a search integrity error.'}
    if source_id is None:
        guidance['message'] += (' Use the source_id from the committed import receipt when recording '
                                'row_dispositions for the listed indexes.')
    else:
        guidance['source_id'] = source_id
    return guidance
