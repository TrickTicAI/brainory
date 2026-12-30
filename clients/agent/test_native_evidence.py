"""Temporary homes and fake authority; no installed hooks or live services."""
import copy
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
import uuid
from unittest.mock import patch

import automatic_context
from capture import profiles
from capture.transport import ClientError
from host import memory
import memory_session_hook
import native_evidence as evidence
from native_coverage import summarize


def uid():
    return str(uuid.uuid4())


class NativeEvidenceTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.home = Path(self.temp.name)
        self.journal = self.home / 'evidence.jsonl'
        self.journal.touch(mode=0o600)
        self.env = patch.dict(os.environ, {'HOME': str(self.home),
            'TRICKTIC_MEMORY_NATIVE_EVIDENCE': str(self.journal),
            'TRICKTIC_MEMORY_HOST_STATE': str(self.home / 'state')})
        self.env.start()
        self.addCleanup(self.env.stop)
        self.addCleanup(evidence.finish)
        self.addCleanup(profiles.reset_output)
        self.payload = {'session_id': 'private-session', 'cwd': str(self.home),
            'prompt': 'Fix private fixture problem', 'hook_event_name': 'UserPromptSubmit',
            'memory_native_event_id': uid()}
        self.events, self.calls = {}, []
        self.failure, self.empty = False, False
        owner = self

        class Client:
            def __init__(self, scope):
                self.scope = scope
            def request(self, path, body):
                owner.calls.append((self.scope, path, body))
                if body['action'] == 'begin':
                    event = {'contract': 'memory.recall-event/v1', 'event_id': uid(), 'ticket': uid()}
                    owner.events[event['event_id']] = body
                    return event
                return {'contract': 'memory.recall-event/v1'}
            def _rpc(self, name, args, read_only):
                if owner.failure and self.scope == 'global_user':
                    raise ClientError('policy_denied')
                rows = [] if owner.empty or args['query_source'].startswith('skip_') else [
                    {'id': 'synthetic-id', 'injection_text': '- private synthetic memory'}]
                return {'result': {'content': [], 'structuredContent': {'recall': {
                    'recall_id': uid(), 'items': rows}}}}
        self.clients = [Client('project:fixture'), Client('global_user')]

    def rows(self):
        return [json.loads(line) for line in self.journal.read_text().splitlines()]

    def invoke(self, payload=None, provider='codex'):
        payload = payload or self.payload
        def session(p, agent, confirms):
            self.assertTrue(confirms)
            query, source = automatic_context.boundary_query(p, 'fixture', agent)
            result = memory.recall({'automatic': True, 'automatic_event_id': uid(),
                'query': query, 'query_source': source, 'budget': {'max_chars': 1200}},
                str(self.home), session=False)
            return '' if source.startswith('skip_') else memory.format_items(memory.items(result), 'Context:')
        stream = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode()))
        output = io.StringIO()
        with patch.object(memory_session_hook, 'internal_execution', return_value=False), \
             patch.object(memory_session_hook, 'ade_session', return_value=False), \
             patch('host.client.available', return_value=True), \
             patch('host.hook.session', side_effect=session), \
             patch.object(memory, '_clients', return_value=(self.clients, False)), \
             patch.object(memory, 'remember_receipt'), \
             patch('automatic_context.git', return_value=''), \
             patch('sys.stdin', stream), patch('sys.stdout', output):
            self.assertEqual(memory_session_hook.main(provider), 0)
        return output.getvalue()

    def test_actual_hook_chain_empty_and_privacy(self):
        self.empty = True
        self.assertEqual(self.invoke(), '')
        rows = self.rows()
        self.assertEqual([r['stage'] for r in rows],
                         ['invoked', 'route', 'classified', 'request', 'composition', 'output', 'returned'])
        self.assertTrue(rows[-2]['acknowledged'])
        self.assertFalse(rows[-2]['nonempty'])
        self.assertEqual(len({r['invocation_id'] for r in rows}), 1)
        raw = self.journal.read_text()
        for private in ('private-session', str(self.home), 'private fixture', 'ticket', 'private synthetic'):
            self.assertNotIn(private, raw)
        self.assertRegex(rows[0]['runtime_revision'], r'^[a-f0-9]{64}$')

    def test_diagnostic_marker_reaches_server_without_changing_boundary(self):
        with patch.dict(os.environ, {'TRICKTIC_MEMORY_NATIVE_DIAGNOSTIC': '1'}):
            self.invoke()
        self.assertTrue(self.rows()[0]['diagnostic'])
        self.assertTrue(next(iter(self.events.values()))['diagnostic'])
        self.assertEqual(next(iter(self.events.values()))['automatic'], True)

    def test_native_start_prompt_duplicate_continuation_and_task_change(self):
        first = dict(self.payload, hook_event_name='SessionStart')
        self.assertIn('additionalContext', self.invoke(first))
        self.assertEqual(self.invoke(), '')
        self.assertEqual(self.invoke(dict(self.payload, prompt='Check the same work')), '')
        self.assertIn('additionalContext', self.invoke(dict(self.payload, board_unit_id='EX-999')))
        classes = [r['classification'] for r in self.rows() if r['stage'] == 'classified']
        self.assertEqual(classes, ['session_task_start', 'skip_task_unchanged', 'skip_task_unchanged', 'task_change'])

    def test_global_failure_never_emits_partial_context_or_output_ack(self):
        self.failure = True
        self.assertEqual(self.invoke(), '')
        self.assertNotIn('output', [r['stage'] for r in self.rows()])
        self.assertEqual(self.invoke(), '')  # Failed boundary stays consumed.
        self.failure = False
        self.assertIn('additionalContext', self.invoke(dict(self.payload, board_unit_id='EX-999')))

    def test_refused_recall_names_route_and_fixed_reason_only(self):
        # EX-153: a refused automatic recall used to leave no trace at all.
        self.failure = True
        self.assertEqual(self.invoke(), '')
        rows = self.rows()
        self.assertEqual([r['stage'] for r in rows][:2], ['invoked', 'route'])
        self.assertEqual(rows[1]['route'], 'host')
        self.assertEqual([r['reason'] for r in rows if r['stage'] == 'refused'], ['policy_denied'])
        self.assertEqual(rows[-1]['stage'], 'returned')
        evidence.start({}, 'claude')
        evidence.refused('upstream text with private detail')
        evidence.finish()
        self.assertEqual(self.rows()[-2]['reason'], 'unknown')
        for private in ('private-session', str(self.home), 'private fixture', 'private detail'):
            self.assertNotIn(private, self.journal.read_text())

    def test_holdout_session_is_withheld_by_name_without_recall(self):
        from host import hook
        calls = []

        class Gate:
            def __init__(self, scope, config=None):
                self.scope = scope
            def request(self, path, body=None, key=None):
                calls.append(path)
                return {'contract_version': 'memory.causal-ab/v1', 'holdout': True}
        stream = io.TextIOWrapper(io.BytesIO(json.dumps(self.payload).encode()))
        output = io.StringIO()
        with patch.object(memory_session_hook, 'internal_execution', return_value=False), \
             patch.object(memory_session_hook, 'ade_session', return_value=False), \
             patch('host.client.available', return_value=True), \
             patch('host.client.HostClient', Gate), \
             patch.object(hook, 'detect_project', return_value='fixture'), \
             patch.object(memory, 'recall', side_effect=AssertionError('holdout recalled')), \
             patch('sys.stdin', stream), patch('sys.stdout', output):
            self.assertEqual(memory_session_hook.main('claude'), 0)
        self.assertEqual(output.getvalue(), '')
        self.assertEqual(calls, ['/quality/causal-ab/session'])
        rows = self.rows()
        self.assertEqual([r['stage'] for r in rows], ['invoked', 'route', 'withheld', 'returned'])
        self.assertEqual((rows[1]['route'], rows[2]['reason']), ('host', 'causal_ab_holdout'))

    def test_disabled_full_missing_symlink_and_public_journal_do_not_change_recall(self):
        for mode in ('disabled', 'missing', 'public', 'full', 'symlink'):
            with self.subTest(mode=mode):
                path = self.home / mode
                if mode == 'public':
                    path.touch(mode=0o644)
                elif mode == 'full':
                    path.touch(mode=0o600)
                    with path.open('wb') as f:
                        f.truncate(evidence.LIMIT)
                elif mode == 'symlink':
                    path.symlink_to(self.journal)
                with patch.dict(os.environ, {'TRICKTIC_MEMORY_NATIVE_EVIDENCE': '' if mode == 'disabled' else str(path)}):
                    self.assertIn('additionalContext', self.invoke(dict(self.payload, session_id=mode)))
        self.assertEqual(self.journal.read_text(), '')

    def test_provider_identity_is_stable_without_prompt_and_unknown_startup_stays_unknown(self):
        payload = {'session_id': uid(), 'turn_id': uid(), 'hook_event_name': 'UserPromptSubmit'}
        key = evidence.native_event_id(payload, 'codex')
        self.assertIsNotNone(key)
        self.assertEqual(key, evidence.native_event_id(dict(payload, prompt='different private text'), 'codex'))
        self.assertNotEqual(key, evidence.native_event_id(dict(payload, turn_id=uid()), 'codex'))
        self.assertIsNone(evidence.native_event_id(dict(payload, hook_event_name='SessionStart'), 'codex'))
        self.assertIsNone(evidence.native_event_id(dict(payload, turn_id='private text'), 'codex'))

    def test_claude_prompt_id_joins_independent_source_through_empty_hook_output(self):
        # EXR-481: Claude writes promptId before invoking UserPromptSubmit and
        # supplies the same UUID as prompt_id, not turn_id, in the hook input.
        session, prompt, decoy_turn = uid(), uid(), uid()
        payload = dict(self.payload, session_id=session, prompt_id=prompt)
        payload.pop('memory_native_event_id')
        expected = str(uuid.uuid5(uuid.NAMESPACE_URL,
            f'memory.native-event/v1|claude|{session}|UserPromptSubmit|{prompt}'))
        self.empty = True
        self.assertEqual(self.invoke(payload, provider='claude'), '')
        rows = self.rows()
        self.assertEqual(rows[0]['native_event_id'], expected)
        self.assertEqual(rows[0]['provider'], 'claude')
        self.assertEqual([r['stage'] for r in rows],
                         ['invoked', 'route', 'classified', 'request', 'composition', 'output', 'returned'])
        self.assertTrue(rows[-2]['acknowledged'])
        self.assertFalse(rows[-2]['nonempty'])
        self.assertEqual(evidence.native_event_id(dict(payload, turn_id=decoy_turn,
            prompt='different private text'), 'claude'), expected)
        self.assertNotEqual(evidence.native_event_id(dict(payload, prompt_id=uid()), 'claude'), expected)
        for value in (session, prompt, decoy_turn, 'private fixture', 'ticket'):
            self.assertNotIn(value, self.journal.read_text())

    def test_provider_native_identity_fields_do_not_substitute_for_each_other(self):
        payload = {'session_id': uid(), 'prompt_id': uid(), 'turn_id': uid(),
                   'hook_event_name': 'UserPromptSubmit'}
        codex = evidence.native_event_id(payload, 'codex')
        self.assertEqual(codex, evidence.native_event_id(dict(payload, prompt_id=uid()), 'codex'))
        for value in (None, '', 'private text', 42, {}):
            with self.subTest(value=value):
                self.assertIsNone(evidence.native_event_id(dict(payload, prompt_id=value), 'claude'))
                self.assertIsNone(evidence.native_event_id(dict(payload, turn_id=value), 'codex'))
        self.assertIsNone(evidence.native_event_id(dict(payload, hook_event_name='SessionStart'), 'claude'))
        supplied = uid()
        self.assertEqual(evidence.native_event_id(dict(payload, memory_native_event_id=supplied), 'claude'), supplied)

    def test_script_entrypoint_fingerprint_uses_loaded_main_not_reimported_file(self):
        import types
        module = types.ModuleType('__main__')
        module.__file__ = '/private/memory_session_hook.py'
        module.main = types.FunctionType((lambda: 42).__code__, {'__name__': '__main__'})
        before = evidence.runtime_revision()
        with patch.dict('sys.modules', {'__main__': module}):
            self.assertNotEqual(evidence.runtime_revision(), before)

    def test_loaded_code_digest_changes_without_claiming_disk_or_provider_trust(self):
        before = evidence.runtime_revision()
        original = automatic_context.skip_reason.__code__
        try:
            automatic_context.skip_reason.__code__ = (lambda prompt: None).__code__
            self.assertNotEqual(evidence.runtime_revision(), before)
        finally:
            automatic_context.skip_reason.__code__ = original


class CoverageTests(unittest.TestCase):
    def setUp(self):
        self.native, self.invocation, self.event, self.client = uid(), uid(), uid(), uid()
        self.at = '2026-10-31T12:00:00Z'
        self.group = {'host': 'memory-host', 'provider': 'codex', 'source_complete': True,
            'installed_at': '2026-10-30T12:00:00Z', 'last_report_at': self.at,
            'expected_runtime_revision': 'a'*64, 'expected_provider_revision': 'b'*64,
            'native_events': [{'native_event_id': self.native, 'at': self.at,
                'event': 'UserPromptSubmit', 'origin': 'native', 'population': 'organic',
                'eligible': True, 'runtime_trust': 'enabled_trusted', 'provider_revision': 'b'*64}],
            'hook_records': [self.row('invoked', provider='codex', event='UserPromptSubmit',
                native_event_id=self.native, runtime_revision='a'*64),
                self.row('request', client_event_id=self.client, classification='task_start', expected_legs=2),
                self.row('composition', event_id=self.event),
                self.row('output', event_id=self.event, acknowledged=True, nonempty=False)],
            'server_events': [{'contract': 'memory.recall-event/v1', 'at': self.at,
                'event_id': self.event, 'client_event_id': self.client, 'diagnostic': False,
                'status': 'successful', 'attribution_current': True, 'expected_legs': 2,
                'authorized_legs': 2, 'output_acknowledged': True, 'nonempty': False}]}

    def row(self, stage, **fields):
        return {'contract': 'memory.native-hook/v1', 'invocation_id': self.invocation,
                'at': self.at, 'stage': stage, **fields}

    def report(self):
        return summarize({'contract': 'memory.native-coverage-input/v1', 'day': '2026-10-31',
            'as_of': '2026-11-01T00:00:00Z', 'groups': [self.group]})['groups'][0]

    def test_legitimately_empty_proves_invocation_not_usefulness(self):
        result = self.report()
        self.assertEqual(result['coverage'], 'complete')
        self.assertEqual(result['counts']['acknowledged_empty'], 1)
        self.assertEqual(result['counts']['acknowledged_nonempty'], 0)
        self.assertEqual(result['invocation_rate'], 1)

    def test_installed_uninvoked_disabled_untrusted_absent_handler_fail(self):
        for reason in ('disabled', 'untrusted', 'absent_handler'):
            with self.subTest(reason=reason):
                self.group['native_events'][0]['runtime_trust'] = reason
                self.group['hook_records'] = []
                report = self.report()
                self.assertEqual(report['coverage'], 'incomplete')
                self.assertEqual(report['counts']['missing_invocations'], 1)
                self.assertIsNone(report['last_invoked_in_window_at'])
                self.assertIsNotNone(report['last_report_at'])

    def test_stale_runtime_missing_leg_erased_failed_and_missing_ack_fail(self):
        original = copy.deepcopy(self.group)
        for change in ('stale', 'leg', 'erased', 'failed', 'ack', 'trust', 'classification', 'provider'):
            with self.subTest(change=change):
                self.group = copy.deepcopy(original)
                if change == 'stale': self.group['expected_runtime_revision'] = 'b'*64
                if change == 'leg': self.group['server_events'][0]['authorized_legs'] = 1
                if change == 'erased': self.group['server_events'][0]['attribution_current'] = False
                if change == 'failed': self.group['server_events'][0]['status'] = 'failed'
                if change == 'ack': self.group['server_events'][0]['output_acknowledged'] = False
                if change == 'provider': self.group['native_events'][0]['provider_revision'] = 'c'*64
                if change == 'trust': self.group['native_events'][0]['runtime_trust'] = 'unavailable'
                if change == 'classification': self.group['hook_records'][1]['classification'] = 'skip_task_unchanged'
                self.assertEqual(self.report()['coverage'], 'incomplete')

    def test_managed_diagnostic_unknown_and_zero_are_never_organic_acceptance(self):
        original = copy.deepcopy(self.group)
        for change in ('managed', 'diagnostic', 'unclassified', 'zero', 'no_denominator'):
            with self.subTest(change=change):
                self.group = copy.deepcopy(original)
                if change == 'managed': self.group['native_events'][0]['origin'] = 'managed'
                if change == 'diagnostic': self.group['native_events'][0]['population'] = 'diagnostic'
                if change == 'unclassified': self.group['native_events'][0]['population'] = 'unknown'
                if change == 'zero': self.group['native_events'] = []
                if change == 'no_denominator': self.group['source_complete'] = False
                self.assertNotEqual(self.report()['coverage'], 'complete')
                self.assertIsNone(self.report()['invocation_rate'])

    def test_duplicate_callback_and_explicit_skip_do_not_inflate_denominator(self):
        duplicate = self.row('invoked', provider='codex', event='UserPromptSubmit',
                             native_event_id=self.native, runtime_revision='a'*64)
        duplicate['invocation_id'] = uid()
        self.group['hook_records'].append(duplicate)
        report = self.report()
        self.assertEqual(report['counts']['duplicate_callbacks'], 1)
        self.assertEqual(report['counts']['expected_eligible'], 1)
        self.assertEqual(report['counts']['acknowledged_empty'], 1)
        self.group['native_events'][0].update(eligible=False, classification='skip_task_unchanged')
        self.group['hook_records'][-2]['nonempty'] = True
        report = self.report()
        self.assertEqual(report['skips']['skip_task_unchanged'], 1)
        self.assertEqual(report['counts']['out_of_boundary_output'], 1)

    def test_unprovisioned_project_begin_then_authorized_global_fallback(self):
        self.group['hook_records'].insert(2, self.row('request', client_event_id=self.client,
            classification='task_start', expected_legs=1))
        self.group['server_events'][0].update(expected_legs=1, authorized_legs=1)
        self.assertEqual(self.report()['coverage'], 'complete')
        self.assertEqual(self.report()['counts']['requests'], 2)

    def test_same_composition_cannot_certify_two_host_sources(self):
        other = copy.deepcopy(self.group)
        other['host'] = 'memory-host2'
        with self.assertRaises(ValueError):
            summarize({'contract': 'memory.native-coverage-input/v1', 'day': '2026-10-31',
                       'as_of': '2026-11-01T00:00:00Z', 'groups': [self.group, other]})

    def test_later_ack_does_not_certify_earlier_day_and_output_has_no_ids(self):
        self.group['server_events'][0]['at'] = '2026-11-01T00:00:00Z'
        report = self.report()
        self.assertEqual(report['counts']['missing_output'], 1)
        raw = json.dumps(report)
        for identity in (self.native, self.event, self.client, self.invocation):
            self.assertNotIn(identity, raw)


if __name__ == '__main__':
    unittest.main()
