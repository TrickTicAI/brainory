"""Owner policy refresh, output fencing and old-service compatibility."""
import copy
import uuid
from unittest.mock import patch
from capture.transport import ClientError
from context.client import ContextClient
from context.policy import negotiated_policy, VERSION
from test_capture import Fixture


class RecallPolicyTests(Fixture):
    def setUp(self):
        super().setUp()
        self.entry['session_id'] = str(uuid.uuid4())

    def policy(self):
        entry = self.config['workspaces'][str(self.repo)]
        return dict(version=VERSION, revision=2, configured=True,
                    binding_id=self.config['binding_id'], source_id=entry['source_id'],
                    session_id=entry['session_id'], observation_id=entry['observation_id'],
                    recall_composition=dict(mode='enabled', repository='fixture', max_bytes=8000, max_tokens=8000))

    def test_refresh_pins_scope_and_keeps_profile_unchanged(self):
        before = copy.deepcopy(self.client.config)
        entry = self.config['workspaces'][str(self.repo)]
        value = self.policy()
        with patch.object(self.client, 'request', return_value=value):
            self.assertEqual(negotiated_policy(self.client, entry), value)
        self.assertEqual(self.client.config, before)
        for key in ('source_id', 'binding_id', 'session_id', 'observation_id', 'version'):
            wrong = dict(value, **{key: str(uuid.uuid4())})
            with patch.object(self.client, 'request', return_value=wrong), self.assertRaises(ClientError):
                negotiated_policy(self.client, entry)

    def test_managed_and_provider_session_ids_can_differ(self):
        entry = self.config['workspaces'][str(self.repo)]
        policy = self.policy(); policy['session_id'] = str(uuid.uuid4())
        with patch.object(self.client, 'request', return_value=policy):
            self.assertEqual(negotiated_policy(self.client, entry, policy['session_id']), policy)

    def test_old_server_and_restriction_are_distinct(self):
        entry = self.config['workspaces'][str(self.repo)]
        for status in (404, 501):
            with patch.object(self.client, 'request', side_effect=ClientError(status=status)):
                self.assertIsNone(negotiated_policy(self.client, entry))
        for status in (403, 409, 503):
            with patch.object(self.client, 'request', side_effect=ClientError(status=status)), self.assertRaises(ClientError):
                negotiated_policy(self.client, entry)

    def test_enable_delivers_and_concurrent_rollback_emits_nothing(self):
        policy = self.policy(); calls = []; emitted = []
        text = 'Synthetic qualified instruction.'
        def request(path, body=None, key=None):
            calls.append((path, body))
            if path == '/context-pack':
                return dict(schema_version='memory.recall-composition/v1', pack_id='ctxpack_fixture',
                    reference_snapshot=dict(repository='fixture'), budget=dict(used_tokens=len(text)),
                    recall_composition=dict(version='memory.recall-composition/v1', text=text,
                        used_bytes=len(text), budget_bytes=8000, policy_revision=2))
            if path.startswith('/recall-policy/'):
                return current[0]
            return dict(body, injected=True)
        current = [policy]
        with patch.object(self.client, 'request', side_effect=request):
            ContextClient(self.client, str(self.repo)).automatic_task({}, 'Prepare export plan',
                'task_start', policy['session_id'], emitted.append, recall_policy=policy)
            self.assertEqual(emitted, [text])
            self.assertEqual(calls[0][1]['recall_composition']['policy_revision'], 2)
            current[0] = dict(policy, revision=3, recall_composition=dict(policy['recall_composition'], mode='off'))
            emitted.clear(); calls.clear()
            with self.assertRaises(ClientError) as error:
                ContextClient(self.client, str(self.repo)).automatic_task({}, 'Prepare export plan',
                    'task_start', policy['session_id'], emitted.append, recall_policy=policy)
            self.assertEqual(error.exception.reason, 'configuration_changed')
            self.assertEqual(emitted, [])
            self.assertFalse(any(path == '/context/deliveries' for path, _ in calls))

    def test_no_task_does_not_request_a_pack(self):
        policy = self.policy()
        with patch.object(self.client, 'request') as request:
            self.assertTrue(ContextClient(self.client, str(self.repo)).automatic_task({}, '',
                'skip_no_task', policy['session_id'], lambda text: self.fail('unexpected output'), recall_policy=policy))
        request.assert_not_called()
