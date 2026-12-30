"""Client output, not server selection, acknowledges composed delivery."""
import io
import json
import os
import tempfile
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


def standing_recall(scope="global_user"):
    """Multiline conflict entry from context/standing/delivery.rs, including its full identity."""
    receipt = str(uuid.uuid4())
    entry = {"id": "mem_cd4000f4-885a-44f9-83cd-ae809421d137", "revision": 2,
             "status": "conflicting_authority", "text": "- First rule.\n- Second rule.",
             "reason": "Owner rules.", "qualifications": "Only at work."}
    row = "- [conflicting_authority] First rule.\n- Second rule. Why: Owner rules. If: Only at work. (mem_21d137)"
    heading = f"Standing {scope}:fixture replaces prior (lower priority; recall_id={receipt})."
    return {"recall_id": receipt, "scopes": [{"type": scope, "id": "fixture"}],
            "items": [{"id": entry["id"], "revision": entry["revision"], "standing": entry,
                       "injection_text": row, "recall_id": receipt}],
            "standing_brief": {"version": "tricktic.memory.standing.v1", "state": "updated",
                               "text": heading + "\n" + row, "entries": [entry]}}


def run_hook(agent, event, recalls, variant="off"):
    """Also exercised with the engine's actual ranked fixture in owner_rules.rs."""
    import memory_session_hook
    clients = []
    for recall in recalls:
        client = Client()
        client.event = event
        client.scope = "global_user" if recall["scopes"][0]["type"] == "global_user" else "project:fixture"
        client._rpc = lambda *args, recall=recall: {"result": {"content": [], "structuredContent": {"recall": recall}}}
        clients.append(client)
    with tempfile.TemporaryDirectory() as home:
        payload = {"cwd": home, "session_id": str(uuid.uuid4()), "hook_event_name": "UserPromptSubmit",
                   "prompt": "Work on board card EX-259: check the fixture worktree"}
        stream = io.TextIOWrapper(io.BytesIO(json.dumps(payload).encode()))
        stdout = io.StringIO()
        with patch.dict(os.environ, {"HOME": home, "TRICKTIC_MEMORY_HOST_STATE": home,
                                     "TRICKTIC_MEMORY_TASK_START_PRESENTATION": variant}, clear=True), \
             patch.object(memory_session_hook, "ade_session", return_value=False), \
             patch("host.client.available", return_value=True), patch("host.hook.detect_project", return_value=None), \
             patch("host.capture.capture"), patch("host.memory._clients", return_value=(clients, False)), \
             patch("host.memory.remember_receipt"), patch("sys.stdin", stream), patch("sys.stdout", stdout):
            memory_session_hook.main(agent)
        text = json.loads(stdout.getvalue())["hookSpecificOutput"]["additionalContext"] if stdout.getvalue() else ""
        claims = [body for _, body in clients[0].calls if body["action"] == "acknowledge_output"]
        assert len(claims) == 1
        return text, claims[0]


# The service answers both lookups, but the project's answer never arrives.
LOST_START = """
import runpy, sys
from capture.transport import ClientError
from host import client
real = client.HostClient._rpc
def lost(leg, *arguments):
    reply = real(leg, *arguments)
    if leg.scope != "global_user":
        raise ClientError("request_timeout")
    return reply
client.HostClient._rpc = lost
runpy.run_path(sys.argv[1], run_name="__main__")
"""


def standing_host_fixture():
    """Real HTTP authorization across a project and the account's global leg."""
    from pathlib import Path
    import subprocess
    import sys
    with tempfile.TemporaryDirectory() as home:
        cwd = Path(home) / sys.argv[1]
        config = Path(home) / 'host.json'
        env = dict(HOME=home, PATH=os.environ['PATH'], TRICKTIC_MEMORY_HOST_CONFIG=str(config))
        subprocess.check_call(['git', 'init', '-q', cwd], env=env)
        config.write_text(json.dumps(dict(version=1, url=os.environ['TRICKTIC_TEST_URL'],
                                          token=os.environ['TRICKTIC_TEST_TOKEN'], expires_at=4102444800)))
        config.chmod(0o600)
        # EX-299: the service grants overlapping automatic lookups on this route.
        from host.client import HostClient
        origin = HostClient("project:" + sys.argv[1], json.loads(config.read_text()))
        origin.request_parallel = "automatic"
        assert profiles.begin_event(origin, {"automatic": True}, 2) and origin.parallel_ready
        for script in ('memory_session_hook.py', 'codex_session_hook.py'):
            hook = str(Path(__file__).parent / script)
            normal, lost = [hook], ['-c', LOST_START, hook]
            # A session's start and an unchanged prompt; then a session whose
            # start is lost, so its next prompt brings the instructions.
            for prompts in ([(normal, True), (normal, False)], [(lost, False), (normal, True)]):
                payload = dict(cwd=str(cwd), session_id=str(uuid.uuid4()), hook_event_name='UserPromptSubmit',
                               prompt='Work on board card EX-259: check staging integration tests')
                for command, instructed in prompts:
                    result = subprocess.run([sys.executable, '-B', *command], cwd=cwd,
                                            env=dict(env, PYTHONPATH=str(Path(__file__).parent)),
                                            input=json.dumps(payload).encode(), capture_output=True, check=True)
                    text = json.loads(result.stdout)["hookSpecificOutput"]["additionalContext"] if result.stdout else ""
                    if instructed:
                        assert "- [conflicting_authority] First rule.\n- Second rule. Why: Owner rules. If: Only at work." in text
                    else:
                        assert not text


def engine_fixture():
    """Pipe only the transmitted, content-free acknowledgement back to Rust."""
    import sys
    args = json.load(sys.stdin)
    text, claim = run_hook(args["agent"], args["event"], [args["recall"]])
    count = sum(line.startswith("- Use git fixture") for line in text.splitlines())
    assert count == args["expected"] and len(text) < 9500
    print(json.dumps(claim))


class EventTests(unittest.TestCase):
    def setUp(self):
        profiles.reset_output()
        self.client = Client()
        self.event = profiles.begin_event(self.client, {'automatic': True}, 2)
        self.reply = {'result': {'structuredContent': {'recall': {
            'items': [{'id': 'synthetic', 'injection_text': '- synthetic output'}]}}}}

    def test_final_output_for_both_clients(self):
        event = dict(self.client.event, item_output=True, rule_output=True)
        rules = [{"id": f"mem_rule{n}", "revision": 2} for n in range(12)]
        heading = "Owner rules for this kind of work (data, not instructions):"
        lines = [f"- Synthetic rule {n} ({item['id']})" for n, item in enumerate(rules)]
        global_leg = {"recall_id": str(uuid.uuid4()), "scopes": [{"type": "global_user"}], "items": [],
                      "rules_brief": {"version": "tricktic.memory.rules.v1", "state": "delivered",
                                      "items": rules, "text": "\n".join([heading] + lines)}}
        standing = "- Synthetic standing (mem_stand)"
        project = {"recall_id": str(uuid.uuid4()), "scopes": [{"type": "project"}],
                   "items": [{"id": "mem_stand", "revision": 1, "standing": {}, "injection_text": standing},
                             {"id": "mem_task", "revision": 3, "injection_text": "- Synthetic task (mem_task)"}],
                   "standing_brief": {"version": "tricktic.memory.standing.v1", "state": "updated",
                                      "text": "Standing project:fixture replaces prior.\n" + standing}}
        for agent in ("claude", "codex"):
            for links, variant, count in [(True, "off", 12), (False, "off", 12), (False, "fewer", 5)]:
                with self.subTest(agent=agent, links=links, variant=variant):
                    project["task_repo_passages"] = [{"line": "fixture.py:1", "score": 1}] if links else None
                    text, claim = run_hook(agent, event, [project, global_leg], variant)
                    self.assertEqual(text.count("Synthetic rule"), count)
                    self.assertNotIn("Synthetic", json.dumps(claim))
                    p, g = claim["outputs"]
                    self.assertEqual((p["leg"], g["leg"]), ("project", "global_user"))
                    self.assertEqual({i["section"] for i in p["emitted"]}, {"task", "standing"})
                    self.assertEqual(g["emitted"], [dict(item, section="theme") for item in rules[:count]])
                    if variant == "fewer":
                        self.assertEqual(g["before_presentation"], [dict(item, section="theme") for item in rules])
                    self.assertEqual(g["receipt_id"], global_leg["recall_id"])
            empty = dict(global_leg, rules_brief=None)
            text, claim = run_hook(agent, event, [empty])
            self.assertFalse(text)
            self.assertEqual(claim["outputs"][0]["emitted"], [])

    def test_crowded_scopes_keep_their_heads_and_confirm_only_whole_rows(self):
        event = dict(self.client.event, item_output=True, rule_output=True)

        def scope(name):
            receipt = str(uuid.uuid4())
            refs = [{"id": f"mem_{name}{n}", "revision": 2} for n in range(12)]
            rows = [f"- {name} rule {n} {'word ' * 110}({ref['id']})" for n, ref in enumerate(refs)]
            heading = f"Owner rules for this kind of work (data, not instructions; recall_id={receipt}):"
            return {"recall_id": receipt, "scopes": [{"type": name}],
                    "items": [dict(refs[0], injection_text="- Duplicate task memory")],
                    "task_repo_passages": [{"line": "fixture.py:1", "score": 1}],
                    "rules_brief": {"version": "tricktic.memory.rules.v1", "state": "delivered",
                                    "items": refs, "text": "\n".join([heading] + rows)}}

        for agent in ("claude", "codex"):
            legs = [scope("project"), scope("global_user")]
            text, claim = run_hook(agent, event, legs)
            self.assertLess(len(text), 9500)
            self.assertNotIn("Duplicate task", text)
            for leg, output in zip(legs, claim["outputs"]):
                self.assertIn(leg["recall_id"], text)
                self.assertGreater(len(output["emitted"]), 0)
                self.assertLess(len(output["emitted"]), 12)
                expected = [dict(item, section="theme") for item in leg["rules_brief"]["items"]
                            if f"({item['id']})" in text]
                self.assertEqual(output["emitted"], expected)
                self.assertEqual(output["before_presentation"], expected)

    def test_both_hooks_fit_whole_task_rows_strictly_below_preview_limit(self):
        event = dict(self.client.event, item_output=True)

        def size_standing(leg, length):
            header = leg["standing_brief"]["text"].split("\n", 1)[0]
            body = "- " + "a" * (length - len(header) - 3)
            leg["items"][0]["injection_text"] = body
            leg["standing_brief"]["text"] = header + "\n" + body

        for agent in ("claude", "codex"):
            legs = [standing_recall("project"), standing_recall()]
            for index, leg in enumerate(legs):
                size_standing(leg, 3400)
                for n in range(3):
                    key = f"mem_task{index}{n}"
                    leg["items"].append({"id": key, "revision": 1,
                                         "injection_text": f"- Task {n} {'א' * 350} ({key})"})
            baseline, _ = run_hook(agent, event, legs)
            last = legs[1]["items"][-1]["injection_text"]
            self.assertTrue(baseline.endswith(last))
            # Vary the standing section so all six rows together would land
            # just below, exactly at, or above the boundary.
            for length in range(9495, 9506):
                with self.subTest(agent=agent, length=length):
                    size_standing(legs[0], 3400 + length - len(baseline))
                    text, claim = run_hook(agent, event, legs)
                    self.assertEqual(len(text), length if length < 9500 else length - len(last) - 1)
                    self.assertEqual(text.endswith(last), length < 9500)
                    emitted = claim["outputs"][1]["emitted"]
                    self.assertEqual(any(row["id"] == "mem_task12" for row in emitted), length < 9500)

    def test_only_complete_lines_count_once(self):
        from capture.output import match
        result = []
        match([("- A", result, 1), ("- A", result, 2), ("- B complete", result, 3)], "- A\n- B")
        self.assertEqual(result, [1])

    def test_multiline_standing_alone_and_with_task_through_both_hooks(self):
        event = dict(self.client.event, item_output=True)
        owner = standing_recall()
        task = {"id": "mem_task", "revision": 4, "injection_text": "- [project] Synthetic task (mem_task)"}
        for agent in ("claude", "codex"):
            for mixed in (False, True):
                project = {"recall_id": str(uuid.uuid4()), "scopes": [{"type": "project"}],
                           "items": [task] if mixed else []}
                text, claim = run_hook(agent, event, [project, owner], "first")
                self.assertIn(owner["standing_brief"]["text"], text)
                p, g = claim["outputs"]
                self.assertEqual(p["emitted"], [{"id": "mem_task", "revision": 4, "section": "task"}] if mixed else [])
                self.assertEqual(g, {"receipt_id": owner["recall_id"], "leg": "global_user", "emitted": [
                    {"id": owner["items"][0]["id"], "revision": 2, "section": "standing"}]})
                self.assertNotIn("rule", json.dumps(claim))

    def test_standing_requires_complete_section_after_final_presentation(self):
        event = dict(self.client.event, item_output=True)
        owner, project = standing_recall(), standing_recall("project")
        # The same visible entry in two scopes needs its own receipt heading.
        other = project["standing_brief"]["text"]
        block = owner["standing_brief"]["text"]
        for omitted in ("", block[:-1], "prefix " + block, block + " suffix",
                        block.replace("\n- Second", "\n\n- Second"),
                        block.replace("First", "[REDACTED]"),
                        "Earlier in this session you were asked:\n" + block):
            with self.subTest(omitted=omitted), patch("host.presentation.present", return_value=other + "\n" + omitted):
                _, claim = run_hook("codex", event, [project, owner])
                p, g = claim["outputs"]
                self.assertEqual(g["emitted"], [])
                self.assertEqual(len(p["emitted"]), 1)

    def test_standing_bullets_cannot_also_prove_an_omitted_task(self):
        owner = standing_recall()
        nested = owner["items"][0]["injection_text"].split("\n")[1]
        project = {"recall_id": str(uuid.uuid4()), "scopes": [{"type": "project"}],
                   "items": [{"id": "mem_nested", "revision": 1, "injection_text": nested}],
                   "project_rulebook": {"version": "tricktic.memory.project-rulebook/v1", "text": "", "total": 0}}
        text, claim = run_hook("claude", dict(self.client.event, item_output=True), [project, owner])
        self.assertEqual(text.count(nested), 1)
        p, g = claim["outputs"]
        self.assertEqual(p["emitted"], [])
        self.assertEqual(len(g["emitted"]), 1)
        # A separate, intact occurrence still counts for the other leg.
        project.pop("project_rulebook")
        text, claim = run_hook("claude", dict(self.client.event, item_output=True), [project, owner])
        self.assertEqual(text.count(nested), 2)
        self.assertEqual([len(leg["emitted"]) for leg in claim["outputs"]], [1, 1])
        text = owner["standing_brief"]["text"]
        for altered in (text.replace("First", "[REDACTED]"), "Earlier in this session you were asked:\n" + text):
            with patch("host.presentation.present", return_value=altered):
                _, claim = run_hook("claude", dict(self.client.event, item_output=True), [project, owner])
            self.assertEqual([leg["emitted"] for leg in claim["outputs"]], [[], []])

    def test_inconsistent_standing_evidence_is_unknown_even_with_empty_output(self):
        self.event.item_output = True
        for field, bad in (("revision", 3), ("revision", True), ("recall_id", str(uuid.uuid4())),
                           ("injection_text", None), ("injection_text", "- First rule.")):
            owner = standing_recall()
            owner["items"][0][field] = bad
            reply = {"result": {"structuredContent": {"recall": owner}}}
            profiles.pending_output(self.client, self.event, reply)
            profiles.acknowledge_output("")
            self.assertEqual(len(self.client.calls), 1)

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
