"""Fake transports and temporary CLI state; no live memory calls."""
import contextlib
import io
import json
import unittest
import urllib.error
from unittest.mock import patch
from capture.transport import Client, ClientError
from host import cli

class LookupErrors(unittest.TestCase):
    def test_deliberate_recall_can_finish_after_the_hook_transport_limit(self):
        client=Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        def delayed_reply(request, timeout):
            # Fake service completes at nineteen seconds; no real clock or provider.
            if timeout < 19:
                raise TimeoutError('private diagnostic')
            return io.BytesIO(b'{"jsonrpc":"2.0","id":1,"result":{"content":[]}}')
        body={"jsonrpc":"2.0","id":1,"method":"tools/call", "params":{"name":"recall","arguments":{"query":"synthetic"}}}
        with patch.object(client.opener,"open",side_effect=delayed_reply) as opened:
            self.assertIn('result',client.request('/mcp',body))
            self.assertEqual(opened.call_args.kwargs['timeout'],32)
            # EX-170: a task-start lookup outlasts the engine's six-second budget too.
            body['params']['arguments']['automatic']=True
            self.assertIn('result',client.request('/mcp',body))
            self.assertEqual(opened.call_args.kwargs['timeout'],22)
            # Any other request keeps the short limit.
            with self.assertRaises(ClientError) as caught:
                client.request('/mcp',{"jsonrpc":"2.0","id":1,"method":"tools/list"})
            self.assertEqual(caught.exception.reason,'request_timeout')
            self.assertEqual(opened.call_args.kwargs['timeout'],4)

    def test_only_valid_deliberate_recall_gets_the_longer_wait(self):
        from host.client import HostClient
        clients=[Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"}),
                 HostClient('global_user',config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic"})]
        for client in clients:
            for body in [None,{}, {'method':'tools/list'}, {'method':'tools/call','params':None},
                         {'method':'tools/call','params':{'name':'recall','arguments':{'automatic':'false'}}}]:
                self.assertEqual(client.timeout_for('/mcp',body),4)
            body={'method':'tools/call','params':{'name':'recall','arguments':{'automatic':False}}}
            self.assertEqual(client.timeout_for('/mcp',body),32)
            self.assertEqual(client.timeout_for('/binding',body),4)
            # EX-160: a save has its own, longer limit (test_save_timeout.py).
            self.assertEqual(client.timeout_for('/mcp',{'method':'tools/call','params':{'name':'remember','arguments':{}}}),15)

    def test_composed_recall_delivers_slow_global_leg_but_never_partial_success(self):
        from host import memory
        from host.client import HostClient
        project=HostClient('project:tricktic-memory',config={"url":"http://127.0.0.1:1","token":"synthetic"})
        global_=HostClient('global_user',config={"url":"http://127.0.0.1:1","token":"synthetic"})
        delay=29
        def answer(scope):
            def open_(request,timeout):
                if scope=='global_user' and timeout<delay:
                    raise TimeoutError('private diagnostic')
                return io.BytesIO(json.dumps({'result':{'content':[], 'structuredContent':{'recall':{
                    'recall_id':'00000000-0000-4000-8000-000000000001','items':[]}}}}).encode())
            return open_
        with patch.object(memory,'_clients',return_value=([project,global_],True)), \
             patch.object(project.opener,'open',side_effect=answer('project')) as p, \
             patch.object(global_.opener,'open',side_effect=answer('global_user')) as g, \
             patch.object(memory,'remember_receipt'):
            result=memory.recall({'query':'synthetic'},session=('codex','synthetic-session'))
            self.assertEqual(len(result['result']['structuredContent']['results']),2)
            self.assertEqual(p.call_count,2)  # Event registration then recall, no retrieval retry.
            self.assertTrue(p.call_args_list[0].args[0].full_url.endswith('/recall-events'))
            self.assertTrue(p.call_args_list[1].args[0].full_url.endswith('/mcp'))
            self.assertEqual(g.call_count,1)
            delay=33
            with self.assertRaises(ClientError) as caught:
                memory.recall({'query':'synthetic'},session=('codex','synthetic-session'))
            self.assertEqual(caught.exception.reason,'request_timeout')
            self.assertEqual(g.call_count,2)  # No hidden retry or partial-success fallback.

    def test_network_timeout_is_distinct_from_connection_failure_without_leaking_diagnostics(self):
        client=Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        for error,code in [(TimeoutError('private token'),'request_timeout'),
                           (urllib.error.URLError(TimeoutError('private token')),'request_timeout'),
                           (urllib.error.URLError(ConnectionRefusedError('private token')),'unavailable')]:
            with patch.object(client.opener,'open',side_effect=error), self.assertRaises(ClientError) as caught:
                client.request('/binding')
            self.assertEqual(caught.exception.reason,code)
            self.assertTrue(caught.exception.retryable)
            self.assertNotIn('private token',str(caught.exception))

    def test_cli_explains_safe_codes_and_retry(self):
        for code, words in [("provider_timeout", "Retrying may help"),
                            ("provider_unavailable", "Retrying may help"),
                            ("rate_limited", "before retrying"),
                            ("internal", "Retrying may help"),
                            ("feature_unconfigured", "Configure it before retrying"),
                            ("secret_prohibited", "secret detector found credential-like material")]:
            with self.subTest(code=code), patch("host.client.available", return_value=True), patch("host.cli.run", side_effect=ClientError(code)):
                output = io.StringIO()
                with contextlib.redirect_stderr(output):
                    self.assertEqual(cli.main(["recall", "synthetic"]), 1)
                self.assertIn(words, output.getvalue())
                self.assertIn(code, output.getvalue())

    def test_rpc_does_not_print_provider_text(self):
        with self.assertRaises(ClientError) as caught:
            cli.result_of({"error":{"data":{"code":"private provider body credential=secret"}}})
        self.assertEqual(caught.exception.reason,"internal")
        for code in ("provider_timeout","provider_unavailable","rate_limited","internal"):
            with self.assertRaises(ClientError) as caught:
                cli.result_of({"error":{"data":{"code":code}}})
            self.assertEqual(caught.exception.reason,code)
            self.assertTrue(caught.exception.retryable)

    def test_http_preserves_safe_cause_and_discards_untrusted_body(self):
        client=Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        for status, body, expected in [(504,{"code":"provider_timeout"},"provider_timeout"),
                                      (503,{"code":"provider_unavailable"},"provider_unavailable"),
                                      (429,{"code":"rate_limited"},"rate_limited"),
                                      (500,{"code":"private text"},"internal")]:
            error=urllib.error.HTTPError("http://127.0.0.1:1",status,"private provider text",{},io.BytesIO(json.dumps(body).encode()))
            with patch.object(client.opener,"open",side_effect=error), self.assertRaises(ClientError) as caught:
                client.request("/binding")
            self.assertEqual(caught.exception.reason,expected)
            self.assertTrue(caught.exception.retryable)

    def test_http_names_a_secret_rejection(self):
        client=Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        error=urllib.error.HTTPError("http://127.0.0.1:1",400,"private text",{},io.BytesIO(b'{"code":"secret_prohibited"}'))
        with patch.object(client.opener,"open",side_effect=error), self.assertRaises(ClientError) as caught:
            client.request("/host/write")
        self.assertEqual(caught.exception.reason,"secret_prohibited")
        self.assertFalse(caught.exception.retryable)

    def test_library_paths_are_not_secrets_but_keys_inside_them_are(self):
        from capture.redaction import redact_secret_spans, scan_for_secret
        for text in ["Query read-only with LD_LIBRARY_PATH=/opt/postgresql-16/usr/lib/x86_64-linux-gnu psql",
                     "LD_LIBRARY_PATH=/home/user/.local/pg/lib/x86_64-linux-gnu:/usr/lib/x86_64-linux-gnu",
                     "Set PKG_CONFIG_PATH=~/Build/Fixture-2026/lib/x86_64-linux-gnu/pkgconfig first"]:
            self.assertIsNone(scan_for_secret(text))
        key="Xq7Lm2Pz9Rt4Vb8Nc1Kd6Hf3Jg5Ws0Ye7Ua2Ti9Ok"
        for text, kept in [("FIXTURE_KEY="+key,"FIXTURE_KEY="),(key+"==",""),
                           ("/srv/fixture/"+key+"/data","/srv/fixture/"),("CACHE=/srv/"+key+"/x","CACHE=/srv/")]:
            redacted,labels=redact_secret_spans(text)
            self.assertEqual(labels,["opaque_credential"])
            self.assertTrue(redacted.startswith(kept+"[REDACTED:opaque_credential]"))

    def test_stdio_mcp_preserves_provider_error_codes(self):
        import tricktic_memory_mcp as mcp
        request=json.dumps({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"recall","arguments":{"query":"synthetic"}}})+"\n"
        for code in ("provider_timeout","provider_unavailable","rate_limited","internal"):
            stream=io.TextIOWrapper(io.BytesIO(request.encode()))
            output=io.StringIO()
            with patch("sys.stdin",stream), contextlib.redirect_stdout(output), patch.object(mcp,"internal_execution",return_value=False), patch.object(mcp,"ade_client",return_value=None), patch.object(mcp,"call_tool",side_effect=ClientError(code)):
                self.assertEqual(mcp.main(),0)
            reply=json.loads(output.getvalue())
            self.assertEqual(reply["error"]["data"]["code"],code)
            self.assertEqual(reply["error"]["code"],-32603 if code=="internal" else -32000)
            self.assertEqual(reply["id"],7)

    def test_conflict_is_not_reported_as_missing_project_memory(self):
        client = Client(config={"version": 1, "url": "http://127.0.0.1:1", "token": "synthetic", "binding_id": "synthetic"})
        for code in ("revision_conflict", "policy_changed"):
            error = urllib.error.HTTPError("http://127.0.0.1:1", 409, "private", {}, io.BytesIO(json.dumps({"code": code}).encode()))
            with patch.object(client.opener, "open", side_effect=error), self.assertRaises(ClientError) as caught:
                client.request("/context-pack")
            self.assertEqual(caught.exception.reason, code)
            self.assertFalse(caught.exception.retryable)
            output = io.StringIO()
            with patch("host.client.available", return_value=True), patch("host.cli.run", side_effect=caught.exception), contextlib.redirect_stderr(output):
                self.assertEqual(cli.main(["context-pack", "--text", "synthetic"]), 1)
            self.assertIn(code, output.getvalue())
            self.assertNotIn("no project memory", output.getvalue())

    def test_write_rejection_reaches_stdio_from_http_and_rpc(self):
        import tricktic_memory_mcp as mcp
        from capture.transport import ERROR_MESSAGES
        request = json.dumps({"jsonrpc":"2.0", "id":21, "method":"tools/call",
            "params":{"name":"remember", "arguments":{"content":"synthetic"}}}) + "\n"
        client = Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        codes = [(400,"secret_prohibited"), (400,"invalid_request"),
                 (403,"capability_denied"), (403,"policy_denied"), (409,"policy_changed")]
        for route in ("http", "rpc"):
            for status, code in codes:
                with self.subTest(route=route, code=code):
                    def host_call(*args):
                        return client.request("/host/write")
                    error = urllib.error.HTTPError("http://127.0.0.1:1", status, "private body", {},
                        io.BytesIO(json.dumps({"code":code,"message":"password=never-echo-this"}).encode()))
                    rpc = {"error":{"message":"password=never-echo-this","data":{"code":code}}}
                    output = io.StringIO()
                    with patch("sys.stdin", io.TextIOWrapper(io.BytesIO(request.encode()))), contextlib.redirect_stdout(output), \
                         patch.object(mcp,"internal_execution",return_value=False), \
                         patch.object(mcp,"ade_client",return_value=None), \
                         patch.object(mcp,"host_call",side_effect=host_call if route == "http" else lambda *a: rpc), \
                         patch.object(client.opener,"open",side_effect=error):
                        self.assertEqual(mcp.main(), 0)
                    reply = json.loads(output.getvalue())
                    self.assertEqual(reply["id"],21)
                    self.assertEqual(reply["error"]["data"], {"code":code,"retryable":False})
                    self.assertEqual(reply["error"]["message"], ERROR_MESSAGES[code])
                    self.assertNotIn("never-echo-this", output.getvalue())

    def test_cli_json_write_rejection_is_actionable_and_safe(self):
        with patch("host.client.available",return_value=True), patch("host.cli.run",side_effect=ClientError("secret_prohibited")):
            output=io.StringIO()
            with contextlib.redirect_stderr(output):
                self.assertEqual(cli.main(["remember","synthetic","--json"]),1)
            error=json.loads(output.getvalue())["error"]
            self.assertEqual(error["code"],"secret_prohibited")
            self.assertFalse(error["retryable"])
            self.assertIn("secret detector",error["message"])
            self.assertIn("named references",error["message"])

    def test_untrusted_http_code_types_do_not_escape(self):
        client=Client(config={"version":1,"url":"http://127.0.0.1:1","token":"synthetic","binding_id":"synthetic"})
        for code in (["secret_prohibited"], {"secret_prohibited":True}, "password=never-echo-this"):
            error=urllib.error.HTTPError("http://127.0.0.1:1",400,"private text",{},io.BytesIO(json.dumps({"code":code}).encode()))
            with patch.object(client.opener,"open",side_effect=error), self.assertRaises(ClientError) as caught:
                client.request("/host/write")
            self.assertEqual(caught.exception.reason,"http_error")
