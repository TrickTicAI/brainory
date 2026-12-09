import contextlib
import io
import json
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch
from host import cli, scorecard
from capture.transport import ClientError


class ScorecardTests(unittest.TestCase):
    def fixture(self):
        return {"contract_version": scorecard.VERSION, "partial": True,
                "summary": {"scores": {"overall": {"value": 7.5}},
                            "trends": {"1": {"overall": {"value": -0.5}}},
                            "weekly": {"saves": {"value": 0}},
                            "latest_benchmark": {"value": None, "reason": "No benchmark run yet."}},
                "projects": [{"project": "sample", "reason": "No daily snapshot yet.", "value": None}]}

    def test_plain_report_has_scores_changes_zero_and_missing_reasons(self):
        rendered = scorecard.render(self.fixture())
        for text in ("Overall: 7.5/10", "-0.5 points", "saves: 0", "Helping: Unavailable:",
                     "No benchmark run yet.", "Project: sample", "No daily snapshot yet."):
            self.assertIn(text, rendered)

    def test_account_pooled_scores_coverage_and_projects_not_enough_yet(self):
        report = self.fixture()
        report["summary"].update({
            "aggregation": "pooled_counts", "definitions_version": "memory.scorecard/v5",
            "scores": {"overall": {"value": None, "reason": "The overall score needs both use and helping evidence."},
                       "helping": {"value": 8.4}},
            "projects_helping": {"with_score": 1, "not_enough_yet": 6},
            "helping_evidence": {"window_days": 7, "judged": 144, "helped": 0.84, "cant_tell": 1107,
                                 "minimum": 43, "max_margin": 0.15, "enough": True},
            "injection_quality": {"window_days": 7, "injected": 837, "decided": 27, "cant_tell": 119, "unchecked": 691,
                                  "coverage": 27 / 837, "assessed_precision": 26 / 27, "enough": False,
                                  "distinct_items": 3, "distinct_sessions": 2, "missing_session_items": 1, "population_bounds": [0.03, 0.99]}})
        report["projects"] = [{"project": "quiet", "definitions_version": "memory.scorecard/v5",
                               "scores": {"helping": {"value": None, "reason": "Not enough yet: 29 of 43 memories judged with a clear verdict."}},
                               "helping_evidence": {"judged": 29, "helped": 0.9, "cant_tell": 300, "minimum": 43, "max_margin": 0.15, "enough": False}}]
        rendered = scorecard.render(report)
        for text in ("Account: all projects pooled", "Helping: 8.4/10",
                     "144 memories with a clear verdict, 84% helped", "1107 more were checked, but the grader couldn't tell",
                     "837 shown; 27 checked with a clear verdict (3% coverage); of those, 96% helped",
                     "119 checked but unclear, 691 not checked; neither counts as a miss", "Too few checked to score yet.",
                     "Projects with their own Helping score: 1; not enough yet: 6.",
                     "Project: quiet", "Helping: Unavailable: Not enough yet: 29 of 43",
                     "A score needs 43 (a display threshold, not statistical confidence).",
                     "3 distinct items across 2 known sessions", "Missing-label sensitivity bounds: 3%–99%",
                     "No population confidence interval."):
            self.assertIn(text, rendered)
        self.assertNotIn("earlier scorecard definitions", rendered)
        del report["summary"]["definitions_version"]
        self.assertIn("Stored with earlier scorecard definitions", scorecard.render(report))

    def test_cli_json_and_daily_path(self):
        for extra, path in (([], "report"), (["--daily"], "daily-summary")):
            with patch.object(scorecard, "OwnerClient") as client, contextlib.redirect_stdout(io.StringIO()) as out:
                client.return_value.request.return_value = self.fixture()
                self.assertEqual(cli.main(["scorecard", "--owner-config", "/private/owner.json", "--json", *extra]), 0)
                self.assertEqual(json.loads(out.getvalue()), self.fixture())
                client.return_value.request.assert_called_once_with("/scorecard/" + path)

    def test_explicit_owner_and_no_credential_fallback(self):
        with patch.object(scorecard, "OwnerClient") as owner, patch.object(scorecard, "Client") as client:
            owner.return_value.request.return_value = self.fixture()
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cli.main(["scorecard", "--owner-config", "/private/owner.json"]), 0)
            client.assert_not_called()
        with patch.object(scorecard, "OwnerClient") as client, contextlib.redirect_stderr(io.StringIO()) as err:
            client.return_value.request.side_effect = ClientError("policy_denied")
            self.assertEqual(cli.main(["scorecard", "--owner-config", "/private/owner.json"]), 1)
            self.assertIn("policy_denied", err.getvalue())

    def test_unknown_version_fails_closed(self):
        with patch.object(scorecard, "OwnerClient") as client, contextlib.redirect_stderr(io.StringIO()) as err:
            client.return_value.request.return_value = {"contract_version": "future"}
            self.assertEqual(cli.main(["scorecard", "--owner-config", "/private/owner.json"]), 1)
            self.assertIn("unsupported_scorecard_version", err.getvalue())

    def test_no_config_explains_permission_without_loading_agent_credentials(self):
        with patch.dict("os.environ", {}, clear=True), patch("host.client.available") as available, patch.object(scorecard, "Client") as client, contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["scorecard"]), 1)
            self.assertIn("Agent credentials cannot inspect quality", err.getvalue())
            client.assert_not_called()
            available.assert_not_called()

    def test_account_report_can_exceed_single_project_transport_limit(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "owner.json"
            path.write_text(json.dumps({"version": 1, "url": "http://127.0.0.1:1", "token": "synthetic-owner"}))
            path.chmod(0o600)
            client = scorecard.OwnerClient(path)
            report = self.fixture()
            report["projects"] = [{"project": f"project-{n}", "reason": "x" * 4000} for n in range(100)]
            raw = json.dumps(report).encode()
            self.assertGreater(len(raw), 256 * 1024)
            with patch.object(client.opener, "open") as opened:
                opened.return_value.__enter__.return_value = io.BytesIO(raw)
                self.assertEqual(client.request("/scorecard/report"), report)

    def test_password_session_uses_site_bindings_and_signs_out(self):
        for daily in (False, True):
            calls = []
            def request(client, path, body=None):
                calls.append((path, body, client.binding))
                if path.endswith('/bindings'):
                    return {'items': [{'scope': {'binding_id': 'synthetic-binding'}}]}
                return self.fixture()
            with patch('sys.stdin.isatty', return_value=True), patch.object(scorecard, 'internal_execution', return_value=False), patch.object(scorecard.getpass, 'getpass', return_value='synthetic-password'), patch.object(scorecard.SiteClient, 'request', request), contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(cli.main(['scorecard', '--json', *(['--daily'] if daily else [])]), 0)
                self.assertEqual(json.loads(out.getvalue()), self.fixture())
            self.assertEqual(calls[0][:2], ('/api/settings/v1/sign-in', {'password': 'synthetic-password', 'account': None}))
            self.assertEqual(calls[2], ('/api/memory/v1/scorecard/' + ('daily-summary' if daily else 'report'), None, 'synthetic-binding'))
            self.assertEqual(calls[-1], ('/api/settings/v1/sign-out', {}, None))

    def test_site_password_never_sent_to_an_unsafe_address(self):
        with patch.object(scorecard.getpass, 'getpass') as password:
            with self.assertRaises(ClientError):
                scorecard.SiteClient('http://untrusted.example')
            password.assert_not_called()

    def test_failed_report_revokes_the_ephemeral_session(self):
        with patch('sys.stdin.isatty', return_value=True), patch.object(scorecard, 'internal_execution', return_value=False), patch.object(scorecard.getpass, 'getpass', return_value='synthetic-password'), patch.object(scorecard.SiteClient, 'request') as request:
            request.side_effect = [{}, ClientError('owner_access_denied'), {}]
            client = scorecard.SiteClient('http://127.0.0.1:8192')
            with self.assertRaises(ClientError):
                client.report(False)
            self.assertEqual(request.call_args.args, ('/api/settings/v1/sign-out', {}))

    def test_site_transport_keeps_cookie_and_owner_binding_on_the_same_origin(self):
        import http.server
        import threading
        seen = []
        report = self.fixture()
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                seen.append((self.path, dict(self.headers), body))
                self.send_response(200)
                if self.path.endswith('sign-in'):
                    self.send_header('Set-Cookie', 'memory_session=synthetic-cookie; Path=/; HttpOnly')
                self.end_headers()
                self.wfile.write(b'{}')
            def do_GET(self):
                seen.append((self.path, dict(self.headers), None))
                self.send_response(200)
                self.end_headers()
                value = {'items': [{'scope': {'binding_id': 'synthetic-binding'}}]} if self.path.endswith('bindings') else report
                self.wfile.write(json.dumps(value).encode())
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        url = f'http://127.0.0.1:{server.server_port}'
        try:
            with patch('sys.stdin.isatty', return_value=True), patch.object(scorecard, 'internal_execution', return_value=False), patch.object(scorecard.getpass, 'getpass', return_value='synthetic-password'), contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cli.main(['scorecard', '--site-url', url]), 0)
            self.assertEqual([r[0] for r in seen], ['/api/settings/v1/sign-in', '/api/memory/v1/bindings', '/api/memory/v1/scorecard/report', '/api/settings/v1/sign-out'])
            for _, headers, _ in seen[1:]:
                self.assertEqual(headers['Cookie'], 'memory_session=synthetic-cookie')
                self.assertNotIn('Authorization', headers)
            self.assertEqual(seen[0][1]['Origin'], url)
            self.assertEqual(seen[2][1]['X-Memory-Binding'], 'synthetic-binding')
            self.assertNotIn('synthetic-password', json.dumps(seen[1:]))
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2)
