"""Optional native task boundaries, fake HTTP and private temporary homes."""
import uuid
from unittest.mock import patch
from automatic_context import boundary_query, settle_task
from context.client import ContextClient
from test_context import ContextServer
from test_capture import Fixture


class BoundedRecallTests(Fixture):
    def setUp(self):
        super().setUp()
        self.server.RequestHandlerClass = ContextServer

    def test_native_task_boundary_is_once_and_keeps_explicit_budgets(self):
        self.config['bounded_recall'] = dict(enabled=True, repository='fixture', max_tokens=4000, max_bytes=6000)
        client = ContextClient(self.client, str(self.repo))
        session = str(uuid.uuid4())
        payload = dict(session_id=session, cwd=str(self.repo), prompt='Implement amber latch', task_id='release')
        emitted = []
        for event in [payload, dict(payload, prompt='thanks'), payload,
                      dict(payload, task_id='repair', prompt='Repair recovery')]:
            query, source = boundary_query(event, 'fixture', 'codex')
            self.assertTrue(client.automatic_task(event, query, source, session, emitted.append))
            settle_task(event, True)
        requests = [r for r in self.server.requests if r[0].endswith('/context-pack')]
        self.assertEqual(len(requests), 2)
        self.assertEqual([r[1]['bounded_recall']['trigger'] for r in requests], ['task_start', 'task_change'])
        self.assertTrue(all(r[1]['automatic'] for r in requests))
        self.assertTrue(all(r[1]['max_tokens'] == 4000 for r in requests))
        self.assertEqual(len(emitted), 2)
        self.assertTrue(all(len(text.encode()) <= 4000 for text in emitted))
        self.assertEqual(self.client.timeout_for('/context-pack', requests[0][1]), 48)

    def test_default_disabled_and_untrusted_never_fetch(self):
        client = ContextClient(self.client, str(self.repo))
        with patch.object(self.client, 'request') as request:
            self.assertFalse(client.automatic_task({}, 'Task', 'task_start', str(uuid.uuid4()), lambda _: None))
            self.config['bounded_recall'] = dict(enabled=True, trusted=False)
            self.assertTrue(client.automatic_task({}, 'Task', 'task_start', str(uuid.uuid4()), lambda _: None))
            request.assert_not_called()
