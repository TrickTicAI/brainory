"""Offline daily reconciliation of independent native, hook and EX-108 evidence.

Inputs are private, content-free exports from reviewed collectors. This reducer
cannot authenticate exports or create missing provider evidence. It makes no
network calls and emits only fixed-roster aggregates (never input event IDs).
"""
import argparse
from collections import Counter, defaultdict
import datetime as dt
import json
from pathlib import Path
import re

from native_evidence import CLASSIFICATIONS, identifier

HOSTS = {'memory-host', 'memory-host2'}
PROVIDERS = {'codex', 'claude', 'muse', 'agy'}
HEX = re.compile(r'[a-f0-9]{64}')


def instant(value):
    parsed = dt.datetime.fromisoformat(value.replace('Z', '+00:00'))
    if parsed.tzinfo is None:
        raise ValueError('timezone required')
    return parsed.astimezone(dt.timezone.utc)


def timestamp(value):
    return instant(value).isoformat() if value is not None else None


def unique(rows, field):
    result = {}
    for row in rows:
        key = identifier(row.get(field))
        if key is None or key in result and result[key] != row:
            raise ValueError('invalid or conflicting identity')
        result[key] = row
    return result


def summarize(data):
    if data.get('contract') != 'memory.native-coverage-input/v1':
        raise ValueError('unsupported evidence')
    start = instant(data['day'] + 'T00:00:00Z')
    end = start + dt.timedelta(days=1)
    if end > instant(data['as_of']):
        raise ValueError('day incomplete')
    groups = data['groups']
    if not isinstance(groups, list) or len(groups) > 8:
        raise ValueError('invalid roster')
    seen, summaries, owners = set(), [], {}
    # A server composition cannot certify two source events or two hosts.
    for group in groups:
        starts = {r.get('invocation_id'): r.get('native_event_id')
                  for r in group.get('hook_records', []) if r.get('stage') == 'invoked'}
        for row in group.get('hook_records', []):
            if row.get('stage') != 'composition' or not starts.get(row.get('invocation_id')):
                continue
            owner = (group.get('host'), group.get('provider'), starts[row['invocation_id']])
            event = row.get('event_id')
            if event in owners and owners[event] != owner:
                raise ValueError('composition reused across sources')
            owners[event] = owner
    for group in groups:
        key = group['host'], group['provider']
        if key[0] not in HOSTS or key[1] not in PROVIDERS or key in seen:
            raise ValueError('invalid roster')
        seen.add(key)
        summaries.append(summarize_group(group, start, end))
    return {'contract': 'memory.native-coverage-day/v1', 'day': data['day'],
            'as_of': timestamp(data['as_of']), 'groups': summaries,
            'missing_hosts': sorted(HOSTS - {k[0] for k in seen}),
            'usefulness': 'not_measured', 'model_consumption': 'not_measured'}


def summarize_group(group, start, end):
    def in_day(row):
        return start <= instant(row['at']) < end
    sources = unique([r for r in group.get('native_events', []) if in_day(r)], 'native_event_id')
    server = unique([r for r in group.get('server_events', []) if in_day(r)], 'event_id')
    journal = list({json.dumps(r, sort_keys=True): r for r in group.get('hook_records', []) if in_day(r)}.values())
    if any(r.get('contract') != 'memory.native-hook/v1' for r in journal):
        raise ValueError('unsupported journal')
    invocations = defaultdict(list)
    for row in journal:
        identity = identifier(row.get('invocation_id'))
        if identity is None:
            raise ValueError('invalid invocation')
        invocations[identity].append(row)
    by_source = defaultdict(list)
    counts = Counter({k: 0 for k in (
        'expected_eligible', 'observed_invocations', 'invoked_eligible', 'requests',
        'authorized_compositions', 'acknowledged_empty', 'acknowledged_nonempty',
        'missing_invocations', 'missing_output', 'stale_runtime', 'duplicate_callbacks',
        'unmatched_invocations', 'diagnostic_events', 'managed_events', 'unknown_events',
        'unknown_eligibility', 'out_of_boundary_output', 'failed_compositions',
        'unknown_runtime_trust', 'unknown_classification', 'stale_provider_runtime')})
    skips = Counter()
    hook_classes = Counter(r.get('classification') if r.get('classification') in CLASSIFICATIONS
                           else 'unknown' for r in journal if r['stage'] == 'classified')
    invoked_at = []
    expected_revision = group.get('expected_runtime_revision')
    for rows in invocations.values():
        starts = [r for r in rows if r['stage'] == 'invoked']
        # A repeated exact journal row can be an exporter retry; conflicting starts
        # are invalid evidence rather than an extra successful invocation.
        starts = list({json.dumps(r, sort_keys=True): r for r in starts}.values())
        if len(starts) != 1:
            counts['unmatched_invocations'] += 1
            continue
        invoked = starts[0]
        invoked_at.append(instant(invoked['at']))
        event_id = identifier(invoked.get('native_event_id'))
        if (event_id not in sources or invoked.get('provider') != group['provider']
                or invoked.get('event') != sources[event_id].get('event')
                or invoked.get('diagnostic') is True and sources[event_id].get('population') != 'diagnostic'
                or instant(invoked['at']) < instant(sources[event_id]['at'])):
            counts['unmatched_invocations'] += 1
            continue
        by_source[event_id].append(rows)
    for event_id, source in sources.items():
        population = source.get('population')
        if population != 'organic' or source.get('origin') != 'native':
            counts['diagnostic_events' if population == 'diagnostic' else
                   'managed_events' if source.get('origin') == 'managed' else 'unknown_events'] += 1
            continue
        if source.get('event') not in {'SessionStart', 'UserPromptSubmit'}:
            counts['unknown_events'] += 1
            continue
        eligible = source.get('eligible')
        if type(eligible) is not bool:
            counts['unknown_eligibility'] += 1
            continue
        callbacks = by_source[event_id]
        counts['observed_invocations'] += len(callbacks)
        counts['duplicate_callbacks'] += max(0, len(callbacks) - 1)
        if not eligible:
            reason = source.get('classification')
            skips[reason if reason in CLASSIFICATIONS and reason.startswith('skip_') else 'unknown'] += 1
            for rows in callbacks:
                if any(r['stage'] == 'output' and r.get('nonempty') is True for r in rows):
                    counts['out_of_boundary_output'] += 1
            continue
        counts['expected_eligible'] += 1
        if not callbacks:
            counts['missing_invocations'] += 1
            continue
        counts['invoked_eligible'] += 1
        provider_revision = group.get('expected_provider_revision')
        if (not isinstance(provider_revision, str) or not HEX.fullmatch(provider_revision)
                or source.get('provider_revision') != provider_revision):
            counts['stale_provider_runtime'] += 1
        if source.get('runtime_trust') != 'enabled_trusted':
            counts['unknown_runtime_trust'] += 1
        current = bool(isinstance(expected_revision, str) and HEX.fullmatch(expected_revision))
        current = current and all(any(r['stage'] == 'invoked' and
            r.get('runtime_revision') == expected_revision for r in rows) for rows in callbacks)
        if not current:
            counts['stale_runtime'] += 1
        rows = [r for callback in callbacks for r in callback]
        requests = [r for r in rows if r['stage'] == 'request' and
                    r.get('classification') in {'task_start', 'session_task_start', 'task_change'}]
        counts['requests'] += len(requests)
        request_ids = {identifier(r.get('client_event_id')) for r in requests}
        one_request = len(request_ids) == 1 and None not in request_ids
        if not one_request:
            counts['unknown_classification'] += 1
        composition_ids = {r.get('event_id') for r in rows if r['stage'] == 'composition'}
        completed = []
        for composition_id in composition_ids:
            proof = server.get(composition_id)
            if proof is None:
                continue
            # The export must come from EX-108's currently fenced attribution,
            # not selection counts or a hook's assertion about server authority.
            matching_requests = [r for r in requests if
                proof.get('client_event_id') == r.get('client_event_id') and
                proof.get('expected_legs') == r.get('expected_legs')]
            if proof.get('status') == 'failed':
                counts['failed_compositions'] += 1
            if (proof.get('contract') != 'memory.recall-event/v1'
                    or proof.get('diagnostic') is not False or proof.get('attribution_current') is not True
                    or proof.get('status') != 'successful' or not one_request or not matching_requests
                    or type(proof.get('expected_legs')) is not int
                    or type(proof.get('authorized_legs')) is not int
                    or proof.get('expected_legs') not in (1, 2)
                    or instant(proof['at']) < min(instant(r['at']) for r in matching_requests)
                    or proof.get('authorized_legs') != proof.get('expected_legs')):
                continue
            counts['authorized_compositions'] += 1
            acknowledgements = [r for r in rows if r['stage'] == 'output' and
                                r.get('event_id') == composition_id and r.get('acknowledged') is True
                                and instant(r['at']) >= min(instant(r['at']) for r in matching_requests)]
            if (proof.get('output_acknowledged') is True and acknowledgements
                    and type(proof.get('nonempty')) is bool
                    and all(r.get('nonempty') == proof['nonempty'] for r in acknowledgements)):
                completed.append(proof['nonempty'])
        if len(completed) == 1 and current and one_request:
            counts['acknowledged_nonempty' if completed[0] else 'acknowledged_empty'] += 1
        else:
            counts['missing_output'] += 1
    expected = counts['expected_eligible']
    missing = [key for key in ('missing_invocations', 'missing_output', 'stale_runtime',
               'unmatched_invocations', 'unknown_events', 'unknown_eligibility',
               'out_of_boundary_output', 'failed_compositions', 'unknown_runtime_trust',
               'unknown_classification', 'stale_provider_runtime') if counts[key]]
    if group.get('source_complete') is not True:
        missing.append('source_denominator_unavailable')
    if not expected:
        missing.append('no_eligible_traffic')
    if skips['unknown']:
        missing.append('unknown_skip_reason')
    return {'host': group['host'], 'provider': group['provider'],
            'installed_at': timestamp(group.get('installed_at')),
            'last_report_at': timestamp(group.get('last_report_at')),
            'last_invoked_in_window_at': max(invoked_at).isoformat() if invoked_at else None,
            'expected_eligible': expected if group.get('source_complete') is True else None,
            'counts': dict(counts), 'skips': dict(skips),
            'hook_classifications': dict(hook_classes), 'missingness': missing,
            'coverage': 'complete' if not missing else 'incomplete' if expected else 'unknown',
            'invocation_rate': counts['invoked_eligible'] / expected
            if expected and group.get('source_complete') is True else None}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('input', type=Path)
    args = parser.parse_args()
    try:
        with args.input.open('rb') as stream:
            raw = stream.read(32 * 1024 * 1024 + 1)
        if len(raw) > 32 * 1024 * 1024:
            raise ValueError('oversized evidence')
        report = summarize(json.loads(raw))
    except (OSError, ValueError, TypeError, KeyError, AttributeError):
        parser.exit(2, 'Native coverage input invalid or unavailable; no coverage claimed.\n')
    print(json.dumps(report, indent=2, sort_keys=True))


if __name__ == '__main__':
    main()
