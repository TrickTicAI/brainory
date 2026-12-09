import copy
import tempfile
import unittest
from pathlib import Path
from memory_pointer_resolver import resolve


class PointerResolverTests(unittest.TestCase):
    def test_allowlist_identity_traversal_symlink_and_missing(self):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root)
            (path / "file").write_text("synthetic fixture")
            (path / "link").symlink_to("/etc/passwd")
            request = {"version": 1, "command_id": "command", "root": root, "pointer": {
                "host_id": "host", "workspace_id": "workspace", "observation_id": "revision",
                "targets": [{"path": name, "expected_type": "file"} for name in ("file", "missing", "link")]}}
            settings = dict(host_id="host", workspace_id="workspace", observation_id="revision", allowed_roots=[root])
            result = resolve(request, **settings)
            self.assertEqual([o["state"] for o in result["observations"]], ["matched", "missing", "failed"])
            with self.assertRaises(ValueError):
                resolve(request, **dict(settings, host_id="wrong"))
            with self.assertRaises(ValueError):
                resolve(request, **dict(settings, allowed_roots=[]))
            bad = copy.deepcopy(request)
            bad["pointer"]["targets"][0]["path"] = "../secret"
            with self.assertRaises(ValueError):
                resolve(bad, **settings)
