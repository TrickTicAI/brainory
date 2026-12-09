"""Client output, not server selection, acknowledges composed delivery."""
import unittest
import uuid
from unittest.mock import patch
from capture import profiles
from capture.transport import ClientError
from host import memory


class Client:
    def __init__(self):
        self.calls = []
        self.event = {'contract': 'memory.recall-event/v1', 'event_id': str(uuid.uuid4()), 'ticket': str(uuid.uuid4())}

    def request(self, path, body):
        self.calls.append((path, body))
        return self.event


class EventTests(unittest.TestCase):
    def setUp(self):
        profiles.reset_output()
        self.client = Client()
        self.event = profiles.begin_event(self.client, {'automatic': True}, 2)
        self.reply = {'result': {'structuredContent': {'recall': {
            'items': [{'id': 'synthetic', 'injection_text': '- synthetic output'}]}}}}

    def test_selected_but_no_render_has_no_ack(self):
        profiles.pending_output(self.client, self.event, self.reply)
        self.assertEqual(len(self.client.calls), 1)
        profiles.acknowledge_output('omitted row')
        self.assertEqual(len(self.client.calls), 1)

    def test_complete_emitted_rows_acknowledged_once(self):
        profiles.pending_output(self.client, self.event, self.reply)
        profiles.acknowledge_output('Header\n- synthetic output')
        profiles.acknowledge_output('Header\n- synthetic output')
        self.assertEqual(len(self.client.calls), 2)
        self.assertEqual(self.client.calls[-1][1]['action'], 'acknowledge_output')
        self.assertNotIn('output', self.client.calls[-1][1])

    def test_emit_failure_never_acknowledges(self):
        from memory_session_hook import emit
        profiles.pending_output(self.client, self.event, self.reply)
        with patch('builtins.print', side_effect=BrokenPipeError):
            with self.assertRaises(BrokenPipeError):
                emit({}, '- synthetic output')
        self.assertEqual(len(self.client.calls), 1)

    def test_old_server_is_explicitly_unattributed(self):
        with patch.object(self.client, 'request', side_effect=ClientError('not_found', False, 404)):
            self.assertIsNone(profiles.begin_event(self.client, {'automatic': True}, 2))

    def test_failure_does_not_fall_back_to_unattributed_success(self):
        with patch.object(self.client, 'request', side_effect=ClientError('request_timeout')):
            with self.assertRaises(ClientError):
                profiles.begin_event(self.client, {'automatic': True}, 2)


if __name__ == '__main__':
    unittest.main()
