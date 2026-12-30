import json
import tempfile
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import unittest
from unittest.mock import patch
from automatic_context import prompt_query, settle_task, skip_reason, boundary_query, starts_session


def shown_query(payload,*args):
    """A prompt whose text came out, or that asked for nothing."""
    result=boundary_query(payload,*args)
    settle_task(payload,True)
    return result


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
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_awaiting_task')
            p.update(hook_event_name='UserPromptSubmit',prompt='Fix backup encryption')
            self.assertEqual(shown_query(p,'repo','codex')[1],'task_start')
            p['prompt']='Now check the restore'
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')
            p.update(prompt='Work on board card EX-87: Fix memory')
            self.assertEqual(shown_query(p,'repo','codex')[1],'task_change')
            p['prompt']='Add the regression test'
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')
            p['prompt']='thanks'
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_acknowledgement')
            stored=''.join(f.read_text() for f in Path(root).rglob('*.json'))
            for private in ('private-session','backup','EX-87','repo',root):self.assertNotIn(private,stored)

    def test_boundary_is_session_and_agent_scoped_and_fails_closed(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',return_value=''):
            p={'cwd':root,'session_id':'one','prompt':'Fix auth'}
            self.assertEqual(shown_query(p,'repo','codex')[1],'task_start')
            self.assertEqual(shown_query(p,'repo','claude')[1],'task_start')
            self.assertEqual(shown_query(dict(p,session_id='two'),'repo','codex')[1],'task_start')
            self.assertEqual(shown_query(dict(p,session_id=''),'repo','codex')[1],'skip_missing_session')
            for f in Path(root).rglob('*.json'):f.write_text('{broken')
            # Cut off while it was written: nothing says that a briefing was shown.
            self.assertEqual(shown_query(p,'repo','codex')[1],'task_start')
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')
            for f in Path(root).rglob('*.json'):f.chmod(0o644)
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_state_unavailable')

    def test_startup_and_prompt_with_same_card_are_one_attempt(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git',side_effect=lambda cwd,*args: 'agent/ex-87' if args[0]=='branch' else ''):
            p={'cwd':root,'session_id':'one','prompt':'Work on board card EX-87: Fix memory','hook_event_name':'SessionStart'}
            self.assertEqual(shown_query(p,'repo','codex')[1],'session_task_start')
            p.update(prompt='Fix memory now',hook_event_name='UserPromptSubmit')
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')
            p['board_unit_id']='EX-88'
            self.assertEqual(shown_query(p,'repo','codex')[1],'task_change')
            # The still-old worktree branch must not override an explicit card
            # on the next ordinary prompt, nor should moving to a subdirectory.
            del p['board_unit_id']
            p['cwd']=str(Path(root)/'src')
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')

    def boundary(self):
        """A private home, and one prompt in it: its payload and what it asks as."""
        root=tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        for active in (patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root.name}), patch('automatic_context.git',return_value='')):
            active.start()
            self.addCleanup(active.stop)
        return lambda prompt,session='one':(p:={'cwd':root.name,'session_id':session,'prompt':prompt},boundary_query(p,'repo','codex')[1])

    def test_a_task_stays_open_until_its_briefing_was_shown(self):
        ask=self.boundary()
        card='Work on board card EX-87: Fix memory'
        for session,task in (('one',card),('two','Fix the backup')):
            with self.subTest(task):
                payload,source=ask(task,session)
                self.assertEqual(source,'task_start')
                for _ in range(3):  # Failed or stopped: each next work prompt asks, however it names the task.
                    settle_task(payload,False)
                    self.assertEqual(ask('thanks',session)[1],'skip_acknowledgement')
                    payload,source=ask('Add the regression test',session)
                    self.assertEqual(source,'task_start')
                settle_task(payload,True)
                settle_task(payload,False)  # Settled; a second call changes nothing.
                self.assertEqual(ask('Now check the restore',session)[1],'skip_task_unchanged')
                self.assertEqual(ask(task,session)[1],'skip_task_unchanged')

    def test_nobody_asks_twice_or_waits_while_a_prompt_is_still_asking(self):
        ask=self.boundary()
        slow,_=ask('Fix the backup')
        with patch('automatic_context.time.sleep',side_effect=AssertionError('no wait')), ThreadPoolExecutor(max_workers=8) as executor:
            self.assertEqual({source for _,source in executor.map(lambda _:ask('Add the regression test'),range(16))},{'skip_task_unchanged'})
        other,source=ask('Add the regression test','two')  # Another session is not held up.
        self.assertEqual(source,'task_start')
        settle_task(slow,False)
        with ThreadPoolExecutor(max_workers=8) as executor:
            asked=list(executor.map(lambda _:ask('Add the regression test'),range(16)))
        self.assertEqual(sorted(source for _,source in asked),['skip_task_unchanged']*15+['task_start'])

    def test_a_new_task_waits_for_the_next_prompt_while_the_old_one_is_asked_for(self):
        for late in (True,False):
            with self.subTest(late=late):
                ask=self.boundary()
                newer='Work on board card EX-88: Fix backup'
                slow,_=ask('Work on board card EX-87: Fix memory')
                with ThreadPoolExecutor(max_workers=8) as executor:  # Never two lookups at once.
                    self.assertEqual({source for _,source in executor.map(lambda _:ask(newer),range(16))},{'skip_task_unchanged'})
                settle_task(slow,late)
                payload,source=ask(newer)
                self.assertEqual(source,'task_change')
                settle_task(payload,True)
                self.assertEqual(ask(newer)[1],'skip_task_unchanged')

    def test_a_briefing_that_could_not_be_settled_is_repeated_once_for_its_own_task(self):
        ask=self.boundary()
        card='Work on board card EX-87: Fix memory'
        payload,_=ask(card)
        with patch('automatic_context.os.pwrite',side_effect=OSError(28,'full')):
            settle_task(payload,True)
        payload,source=ask('Add the regression test')  # Still the card's task, though not named.
        self.assertEqual(source,'task_start')
        settle_task(payload,True)
        for prompt in (card,'Now check the restore',card):
            self.assertEqual(ask(prompt)[1],'skip_task_unchanged')

    def test_a_full_disk_costs_at_most_a_repeated_briefing(self):
        ask=self.boundary()
        full=lambda:patch('automatic_context.os.pwrite',side_effect=OSError(28,'full'))
        with full():  # Not even the attempt can be recorded: no lookup.
            self.assertEqual(ask('Fix the backup')[1],'skip_state_unavailable')
        payload,source=ask('Add the regression test')
        self.assertEqual(source,'task_start')
        with full():
            settle_task(payload,True)
        payload,source=ask('Now check the restore')
        self.assertEqual(source,'task_start')
        settle_task(payload,True)
        self.assertEqual(ask('Now check the restore')[1],'skip_task_unchanged')
        with full():  # The new task is not forgotten either.
            self.assertEqual(ask('Work on board card EX-88: Fix backup')[1],'skip_state_unavailable')
        self.assertEqual(ask('Add the regression test')[1],'task_start')

    def test_the_managed_route_settles_a_task_only_with_an_answer(self):
        import io
        import memory_session_hook
        from unittest.mock import Mock
        self.boundary()
        entry={'agent':'claude','session_id':'one','source_id':'synthetic','workspace_id':'synthetic','observation_id':'synthetic'}
        client=Mock(config={},degraded_profiles=None)
        client.request.return_value={'state':'verified','recall_allowed':True}
        fact={'result':{'content':[{'type':'text','text':'- A synthetic fact'}]}}
        def prompt(answer):
            client.rpc.side_effect=[answer]
            stream=io.TextIOWrapper(io.BytesIO(json.dumps({'session_id':'one','prompt':'Fix the backup'}).encode()))
            with patch.object(memory_session_hook,'Client',return_value=client), patch.object(memory_session_hook,'workspace',return_value=entry), \
                    patch('context.policy.negotiated_policy',return_value=None), patch('sys.stdin',stream), patch('sys.stdout',io.StringIO()) as out:
                self.assertEqual(memory_session_hook.main('claude'),0)
            return client.rpc.call_args.args[1]['query_source'],'synthetic fact' in out.getvalue()
        self.assertEqual(prompt({'error':{'code':-32000}}),('task_start',False))
        self.assertEqual(prompt(OSError('gone')),('task_start',False))
        self.assertEqual(prompt(fact),('task_start',True))
        self.assertEqual(prompt({'result':{'content':[]}}),('skip_task_unchanged',False))

    def test_the_state_of_an_older_client_counts_as_shown(self):
        ask=self.boundary()
        settle_task(ask('Fix the backup')[0],True)
        path,=(Path(os.environ['TRICKTIC_MEMORY_HOST_STATE'])/'automatic-boundaries').iterdir()
        state=json.loads(path.read_text())
        self.assertEqual(state.pop('shown'),1)
        path.write_text(json.dumps(state))
        self.assertEqual(ask('Add the regression test')[1],'skip_task_unchanged')

    def test_changed_files_are_read_only_for_a_task_start(self):
        with tempfile.TemporaryDirectory() as root, patch.dict(os.environ,{'TRICKTIC_MEMORY_HOST_STATE':root}), patch('automatic_context.git', side_effect=lambda cwd,*args: 'src/auth.py' if args[0]=='diff' else 'main') as git:
            p={'cwd':root,'session_id':'one','prompt':'Fix the auth timeout'}
            self.assertTrue(starts_session(p,'repo','codex'))
            query,source=shown_query(p,'repo','codex')
            self.assertEqual(source,'task_start')
            self.assertIn('Files: src/auth.py',query)
            self.assertFalse(starts_session(p,'repo','codex'))
            git.reset_mock()
            p['prompt']='Now check the restore'
            self.assertEqual(shown_query(p,'repo','codex')[1],'skip_task_unchanged')
            self.assertEqual([call.args[1] for call in git.call_args_list],['branch'])
            # A read already under way is used instead of a second one.
            query,_=shown_query(dict(p,session_id='two'),'repo','codex',lambda cwd:['src/ahead.py'])
            self.assertIn('Files: src/ahead.py',query)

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
