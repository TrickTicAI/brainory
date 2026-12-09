import tempfile
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import unittest
from unittest.mock import patch
from automatic_context import prompt_query, skip_reason, boundary_query


class AutomaticContext(unittest.TestCase):
    def test_concurrent_prompts_claim_only_one_boundary_attempt(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',return_value=''):
            p={'cwd':root,'session_id':'concurrent','prompt':'Fix the backup'}
            with ThreadPoolExecutor(max_workers=8) as executor:
                sources=list(executor.map(lambda _:boundary_query(p,'repo','codex')[1],range(16)))
            self.assertEqual(sources.count('task_start'),1)
            self.assertEqual(sources.count('skip_task_unchanged'),15)

    def test_boundary_policy_defers_startup_then_recalls_once_per_task(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',return_value=''):
            p={'cwd':root,'session_id':'private-session','hook_event_name':'SessionStart'}
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_awaiting_task')
            p.update(hook_event_name='UserPromptSubmit',prompt='Fix backup encryption')
            self.assertEqual(boundary_query(p,'repo','codex')[1],'task_start')
            p['prompt']='Now check the restore'
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_task_unchanged')
            p.update(prompt='Work on board card EX-87: Fix memory')
            self.assertEqual(boundary_query(p,'repo','codex')[1],'task_change')
            p['prompt']='Add the regression test'
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_task_unchanged')
            p['prompt']='thanks'
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_acknowledgement')
            stored=''.join(f.read_text() for f in Path(root).rglob('*.json'))
            for private in ('private-session','backup','EX-87','repo',root):self.assertNotIn(private,stored)

    def test_boundary_is_session_and_agent_scoped_and_fails_closed(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',return_value=''):
            p={'cwd':root,'session_id':'one','prompt':'Fix auth'}
            self.assertEqual(boundary_query(p,'repo','codex')[1],'task_start')
            self.assertEqual(boundary_query(p,'repo','claude')[1],'task_start')
            self.assertEqual(boundary_query(dict(p,session_id='two'),'repo','codex')[1],'task_start')
            self.assertEqual(boundary_query(dict(p,session_id=''),'repo','codex')[1],'skip_missing_session')
            for f in Path(root).rglob('*.json'):f.write_text('{broken')
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_state_unavailable')

    def test_startup_and_prompt_with_same_card_are_one_attempt(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',side_effect=lambda cwd,*args: 'agent/ex-87' if args[0]=='branch' else ''):
            p={'cwd':root,'session_id':'one','prompt':'Work on board card EX-87: Fix memory','hook_event_name':'SessionStart'}
            self.assertEqual(boundary_query(p,'repo','codex')[1],'session_task_start')
            p.update(prompt='Fix memory now',hook_event_name='UserPromptSubmit')
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_task_unchanged')
            p['board_unit_id']='EX-88'
            self.assertEqual(boundary_query(p,'repo','codex')[1],'task_change')
            # The still-old worktree branch must not override an explicit card
            # on the next ordinary prompt, nor should moving to a subdirectory.
            del p['board_unit_id']
            p['cwd']=str(Path(root)/'src')
            self.assertEqual(boundary_query(p,'repo','codex')[1],'skip_task_unchanged')

    def test_conversation_only_not_short_work(self):
        for prompt in ('go', 'great go then', 'Okay, go ahead!', 'thanks!', 'How are we doing?', 'any updates?', 'שלום', 'מה הסטטוס?', '', '/clear'):
            self.assertIsNotNone(skip_reason(prompt), prompt)
        for prompt in ('fix auth', 'why 502?', 'deploy', 'go fix auth', 'Thanks, now fix the timeout',
                       'status endpoint returns 500', 'How are we doing on the SQL migration?',
                       'תתקן את הבאג', '/review src/auth.py'):
            self.assertIsNone(skip_reason(prompt), prompt)

    def test_skip_is_content_free_and_does_not_read_worktree(self):
        with patch('automatic_context.git', side_effect=AssertionError('no git on a skip')):
            self.assertEqual(prompt_query({'prompt':'go'}),
                             ('Automatic memory skipped','skip_acknowledgement'))

    def test_query_preserves_prompt_and_bounded_work_anchors(self):
        with tempfile.TemporaryDirectory() as root, patch('automatic_context.git', side_effect=[
                'agent/ex-87', 'src/auth.py\nsrc/db.py']):
            query, source = prompt_query({'cwd':root, 'prompt':'Fix the auth timeout',
                'board_unit_title':'Repair session expiry',
                'recently_touched_files':['src/session.py','/private/key','../outside'],
                'tool_context':'pytest session expiry failed'}, 'tricktic-memory')
        self.assertEqual(source, 'work_context')
        for value in ('Fix the auth timeout','tricktic-memory','EX-87','Repair session expiry',
                      'agent/ex-87','src/session.py','src/auth.py','pytest session expiry failed'):
            self.assertIn(value, query)
        self.assertNotIn('/private/key',query)
        self.assertNotIn('../outside',query)

    def test_bounded_secret_redaction_and_missing_git(self):
        with patch('automatic_context.git', return_value=''):
            query, source = prompt_query({'prompt':'Fix password=synthetic-private-value ' + 'x'*5000,
                'board_unit_title':'y'*5000}, 'repo')
        self.assertEqual(source,'work_context')
        self.assertLessEqual(len(query),3000)
        self.assertNotIn('synthetic-private-value',query)

    def test_explicit_card_launch_supplies_task_title_beyond_prompt_prefix(self):
        with patch('automatic_context.git', return_value=''):
            query, source = prompt_query({'prompt': 'Instructions\n' + 'x'*1500 +
                '\nWork on board card EX-87: Repair automatic recall\nBoard: synthetic'}, 'tricktic-memory')
        self.assertEqual(source,'work_context')
        self.assertIn('Task: EX-87',query)
        self.assertIn('Title: Repair automatic recall',query)


if __name__ == '__main__':
    unittest.main()
