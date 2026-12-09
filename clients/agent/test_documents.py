"""Hermetic intake tests: no owner Hub, DNS, proxy or home is used."""
import hashlib
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from documents import intake

FIXTURES = Path(__file__).parent / "fixtures/document-ingest"


class Response:
    def __init__(self, status=200, body=b"<title>Service</title><p>Public instructions</p>", content_type="text/html"):
        self.status, self.body, self.content_type = status, body, content_type

    def getheader(self, name):
        return self.content_type if name == "Content-Type" else None

    def read1(self, limit):
        offset = getattr(self, "offset", 0)
        part = self.body[offset:offset+limit]
        self.offset = offset + len(part)
        return part


class Socket:
    def settimeout(self, _):
        pass


class Connection:
    response = Response()
    def __init__(self, host, port, address, tls):
        self.address = address
        self.sock = Socket()
    def request(self, *args, **kwargs):
        pass
    def getresponse(self):
        self.response.offset = 0
        return self.response
    def close(self):
        pass


class DocumentIntakeTests(unittest.TestCase):
    def test_markdown_fixture_and_complete_admission(self):
        calls = []
        path = FIXTURES / "service-notes.md"
        result = intake.prepare_document(str(path), str(FIXTURES), lambda *s: calls.append(s), 500)
        self.assertEqual(result["media_type"], "markdown")
        self.assertIn("candidate review queue", result["text"])
        self.assertEqual(result["source_sha256"], hashlib.sha256(path.read_bytes()).hexdigest())
        self.assertEqual(calls, [("path", str(path.resolve()))] * 3)
        self.assertEqual(result["review_policy"], "owner_required")

    def test_late_secret_and_oversize_leave_no_commit(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "notes.md"
            path.write_text("Safe sentence. " * 400 + "\n" + "ghp_" + "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789")
            calls = []
            with self.assertRaisesRegex(intake.DocumentError, "credential"):
                intake.prepare_document(str(path), temp, lambda *s: calls.append(s), 500)
            self.assertEqual(len(calls), 2)
            path.write_bytes(b"x" * (intake.MAX_SOURCE_BYTES + 1))
            with self.assertRaisesRegex(intake.DocumentError, "5 MiB"):
                intake.prepare_document(str(path), temp, lambda *s: None)

    def test_policy_change_before_read_and_after_extract(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "notes.txt"
            path.write_text("Accepted owner source")
            def denied(*_):
                raise intake.DocumentError("Policy changed")
            with patch.object(intake, "_read", side_effect=AssertionError("read after denial")):
                with self.assertRaisesRegex(intake.DocumentError, "Policy changed"):
                    intake.prepare_document(str(path), temp, denied)
            calls = 0
            def late(*_):
                nonlocal calls
                calls += 1
                if calls == 3:
                    raise intake.DocumentError("Policy changed")
            with self.assertRaisesRegex(intake.DocumentError, "Policy changed"):
                intake.prepare_document(str(path), temp, late)
            self.assertEqual(calls, 3)

    def test_pdf_fixture_and_failure_are_bounded(self):
        path = FIXTURES / "service-notes.pdf"
        with patch.object(intake, "_pdf", return_value="PDF service fact") as extract:
            result = intake.prepare_document(str(path), str(FIXTURES), lambda *s: None)
        self.assertEqual(result["media_type"], "pdf")
        self.assertTrue(extract.call_args.args[0].startswith(b"%PDF-1.4"))
        with patch.object(intake.shutil, "which", return_value=None):
            with self.assertRaisesRegex(intake.DocumentError, "pdftotext"):
                intake.prepare_document(str(path), str(FIXTURES), lambda *s: None)

    def test_private_network_and_redirect_are_rejected_without_second_hop(self):
        with patch.object(intake.socket, "getaddrinfo", return_value=[(None,None,None,None,("127.0.0.1",80))]):
            with self.assertRaisesRegex(intake.DocumentError, "private or reserved"):
                intake.prepare_document("http://docs.example.test/guide", None, lambda *s: None)
        Connection.response = Response(status=302)
        with patch.object(intake, "_public_addresses", return_value=["93.184.215.14"]), patch.object(intake, "_PinnedHttp", Connection):
            with self.assertRaisesRegex(intake.DocumentError, "redirected"):
                intake.prepare_document("https://docs.example.test/guide", None, lambda *s: None)

    def test_download_size_and_wall_deadline(self):
        Connection.response = Response(body=b"x" * (intake.MAX_SOURCE_BYTES + 1), content_type="text/plain")
        with patch.object(intake, "_public_addresses", return_value=["93.184.215.14"]), patch.object(intake, "_PinnedHttp", Connection):
            with self.assertRaisesRegex(intake.DocumentError, "5 MiB"):
                intake.prepare_document("https://docs.example.test/guide", None, lambda *s: None)
        Connection.response = Response()
        with patch.object(intake, "_public_addresses", return_value=["93.184.215.14"]), patch.object(intake, "_PinnedHttp", Connection), patch.object(intake.time, "monotonic", side_effect=[0, 31]):
            with self.assertRaisesRegex(intake.DocumentError, "timed out"):
                intake.prepare_document("https://docs.example.test/guide", None, lambda *s: None)

    def test_html_url_and_policy_change_after_download(self):
        Connection.response = Response()
        calls = []
        with patch.object(intake, "_public_addresses", return_value=["93.184.215.14"]), patch.object(intake, "_PinnedHttp", Connection):
            result = intake.prepare_document("https://docs.example.test/guide?view=full", None, lambda *s: calls.append(s))
        self.assertEqual(result["source_ref"], "https://docs.example.test/guide?view=full")
        self.assertEqual(result["title"], "Service")
        self.assertEqual(result["media_type"], "html")
        self.assertEqual(len(calls), 3)
        calls.clear()
        def changed(*s):
            calls.append(s)
            if len(calls) == 2:
                raise intake.DocumentError("Policy changed")
        with patch.object(intake, "_public_addresses", return_value=["93.184.215.14"]), patch.object(intake, "_PinnedHttp", Connection):
            with self.assertRaisesRegex(intake.DocumentError, "Policy changed"):
                intake.prepare_document("https://docs.example.test/guide", None, changed)
        self.assertEqual(len(calls), 2)

    def test_path_root_and_url_credentials(self):
        with self.assertRaisesRegex(intake.DocumentError, "outside"):
            intake.prepare_document(str(FIXTURES / "service-notes.md"), "/tmp", lambda *s: None)
        with self.assertRaisesRegex(intake.DocumentError, "credentials"):
            intake.prepare_document("https://user:pass@docs.example.test/guide", None, lambda *s: None)
        with self.assertRaisesRegex(intake.DocumentError, "credential"):
            intake.prepare_document("https://docs.example.test/guide?api_key=example", None, lambda *s: None)


if __name__ == "__main__":
    unittest.main()
