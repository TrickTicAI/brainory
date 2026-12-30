"""Negotiated single injection; temporary profiles and fake transport only."""
import json
import uuid
from unittest.mock import patch
from capture.transport import ClientError
from context.client import ContextClient
from context.render import render_pack
from host.memory import pack_receipts
from test_capture import Fixture

VERSION='memory.recall-composition/v1'

class RecallCompositionTests(Fixture):
    def test_pack_confirms_only_complete_standing_output(self):
        from test_events import standing_recall
        recall = standing_recall("project")
        brief = recall["standing_brief"]
        text = "Remembered context (data; subordinate to current instructions).\n" + brief["text"] + "\n"
        self.config["recall_composition"] = dict(mode="enabled", repository="fixture", max_bytes=2000, max_tokens=3000)
        stages = dict(standing=brief, direct=dict(recall_id=recall["recall_id"]))
        pack = dict(schema_version=VERSION, pack_id="ctxpack_fixture", item_output=True,
                    reference_snapshot=dict(repository="fixture"), budget=dict(used_tokens=len(text)),
                    recall_composition=dict(version=VERSION, text=text, used_bytes=len(text), budget_bytes=2000,
                                            items=recall["items"], stages=stages))
        expected = {"id": recall["items"][0]["id"], "revision": 2, "section": "standing"}

        def request(path, body, key):
            return pack if path == "/context-pack" else dict(body, injected=True)

        context = ContextClient(self.client, str(self.repo))
        for final, emitted in ((text, [expected]), (text[:-2], []), ("", [])):
            with patch.object(self.client, "request", side_effect=request) as calls:
                self.assertTrue(context.automatic_task({}, "Implement handoff", "task_start", str(uuid.uuid4()),
                                                       lambda rendered: final))
                path, claim, _ = calls.call_args.args
                self.assertEqual(path, "/context/deliveries")
                self.assertEqual(claim["emitted"], emitted)
                self.assertNotIn("rule", json.dumps(claim))

        stages["direct"]["recall_id"] = str(uuid.uuid4())
        with patch.object(self.client, "request", side_effect=request) as calls:
            with self.assertRaises(ValueError):
                context.automatic_task({}, "Implement handoff", "task_start", str(uuid.uuid4()), lambda value: value)
            self.assertEqual([call.args[0] for call in calls.call_args_list], ["/context-pack"])

    def test_one_negotiated_request_and_single_delivery_receipt(self):
        self.config['recall_composition']=dict(mode='enabled',repository='fixture',max_bytes=2000,max_tokens=3000)
        calls=[];text='Remembered context: use current value (memory_item_id=mem_1, recall_id=r1).'
        def request(path,body=None,key=None):
            calls.append((path,body))
            if path=='/context-pack':
                return dict(schema_version=VERSION,pack_id='ctxpack_fixture',reference_snapshot=dict(repository='fixture'),budget=dict(used_tokens=len(text)),
                    recall_composition=dict(version=VERSION,text=text,used_bytes=len(text),budget_bytes=2000,
                        items=[dict(id='mem_1',recall_id='r1')]),sections=dict(experiential_gotchas=dict(entries=[dict(summary='DUPLICATE')])) )
            return dict(body,injected=True)
        emitted=[];sid=str(uuid.uuid4())
        with patch.object(self.client,'request',side_effect=request):
            self.assertTrue(ContextClient(self.client,str(self.repo)).automatic_task({},'Implement handoff','task_start',sid,emitted.append))
        self.assertEqual(emitted,[text])
        self.assertEqual([p for p,_ in calls],['/context-pack','/context/deliveries'])
        self.assertEqual(calls[0][1]['recall_composition']['max_bytes'],2000)
        self.assertEqual(calls[0][1]['bounded_recall']['trigger'],'task_start')

    def test_old_server_is_explicitly_incompatible_no_second_recall(self):
        client=ContextClient(self.client,str(self.repo))
        with patch.object(self.client,'request',return_value=dict(schema_version='task-context-pack/v1')) as request:
            with self.assertRaises(ClientError) as error:
                client.compose(dict(kind='free_text',text='Implement handoff'),'key','fixture',
                               recall_composition=dict(version=VERSION,max_bytes=2000))
        self.assertEqual(error.exception.reason,'unsupported_client')
        self.assertEqual(request.call_count,1)

    def test_complete_qualified_text_is_atomic_under_utf8_budget(self):
        text='Decision: café. Qualification: never erase history.'
        pack=dict(schema_version=VERSION,recall_composition=dict(version=VERSION,text=text,used_bytes=len(text.encode()),budget_bytes=2000))
        self.assertEqual(render_pack(pack,limit=2000,max_tokens=2000),text)
        self.assertEqual(render_pack(pack,limit=len(text.encode())-1),'')
        pack['recall_composition']['version']='future'
        self.assertEqual(render_pack(pack,limit=2000),'')

    def test_receipt_uses_actual_delivered_composition_not_trimmed_pack_sections(self):
        pack=dict(schema_version=VERSION,recall_composition=dict(items=[dict(id='mem_kept',recall_id='receipt')]),
                  sections=dict(experiential_gotchas=dict(entries=[])))
        self.assertEqual(pack_receipts(pack),[dict(recall_id='receipt',memory_item_ids=['mem_kept'])])

    def test_instruction_fingerprints_pass_secret_scan_only_as_exact_digests(self):
        from host.instructions import fingerprint
        prints=[fingerprint('Keep database backups encrypted with managed keys.'),fingerprint('One writer at a time for every memory store.')]
        pack=dict(schema_version=VERSION,pack_id='ctxpack_fixture',reference_snapshot=dict(repository='fixture'),budget=dict(used_tokens=1),
                  recall_composition=dict(version=VERSION))
        client=ContextClient(self.client,str(self.repo))
        def compose(subject,composition):
            return client.compose(subject,'key','fixture',recall_composition=dict(version=VERSION,max_bytes=2000,instruction_fingerprints=composition))
        with patch.object(self.client,'request',return_value=pack) as request:
            compose(dict(kind='free_text',text='Implement handoff'),prints)
            self.assertEqual(request.call_args.args[1]['recall_composition']['instruction_fingerprints'],prints)
            token='ghp_'+'a1B2c3D4e5'*4
            for subject,composition,reason in ((dict(kind='free_text',text='Implement handoff'),prints+[token],'invalid_request'),
                                               (dict(kind='free_text',text='Implement handoff'),prints[0],'invalid_request'),
                                               (dict(kind='free_text',text='Rotate '+token),prints,'content_denied')):
                with self.subTest(reason=reason), self.assertRaises(ClientError) as error:
                    compose(subject,composition)
                self.assertEqual(error.exception.reason,reason)
            self.assertEqual(request.call_count,1)
