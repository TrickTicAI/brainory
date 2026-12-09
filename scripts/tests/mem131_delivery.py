"""Actual Rust retrieval pack -> installed client in a temporary home, fake HTTP.

Input is generated only by the disposable bounded-recall regression. No live
memory, provider, home or installed client is read. This is delivery proof,
not evidence that an answering model will solve a task better.
"""
import json
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'clients/agent'))
from test_capture import Fixture, Server


class Recorded(Server):
    def do_POST(self):
        if not self.path.endswith(('/context-pack', '/context/deliveries')):
            return super().do_POST()
        body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.requests.append((self.path, body, dict(self.headers)))
        result = self.server.pack if self.path.endswith('/context-pack') else self.server.receipt
        raw = json.dumps(result).encode()
        self.send_response(200)
        self.send_header('Content-Length', str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


def main():
    data = json.load(sys.stdin)
    fixture = Fixture()
    fixture.setUp()
    try:
        import re
        from installer.main import bundle
        manifest = (ROOT / 'crates/tricktic-memory/src/agent_bundle.rs').read_text()
        paths = re.findall(r'include_str!\("\.\./\.\./\.\./clients/agent/([^"\n]+)"\)', manifest)
        installed, _ = bundle(fixture.home, {name: (ROOT / 'clients/agent' / name).read_text() for name in paths})
        sys.path[0] = str(installed)
        from context.client import ContextClient
        from context.render import render_pack
        q = data['request']
        fixture.entry.update(source_id=q['source_id'], observation_id=q['observation_id'],
                             session_id=q['session_id'])
        fixture.server.RequestHandlerClass = Recorded
        fixture.server.pack = data['pack']
        fixture.server.receipt = data['receipt']
        context = ContextClient(fixture.client, str(fixture.repo))
        rendered = []
        def inject(pack):
            rendered.append(render_pack(pack, limit=12000, max_tokens=12000))
            return True
        pack, receipt = context.inject(q['subject'], 'bounded-delivery', q['repository'], inject,
                                       data['receipt']['sequence'], max_tokens=q['max_tokens'],
                                       bounded_recall=q['bounded_recall'])
        entries = pack['sections']['experiential_gotchas']['entries']
        assert len(entries) == 3
        assert all(e['memory_item_id'] in rendered[0] for e in entries)
        assert 'not a reason to disable retries elsewhere' in rendered[0]
        assert receipt == data['receipt']
        requests = [r for r in fixture.server.requests if '/context' in r[0]]
        assert len(requests) == 2
        assert requests[0][1]['bounded_recall'] == q['bounded_recall']
        # Any lower delivery budget preserves the entire linked set or none.
        for limit in range(1500, 6500, 200):
            small = render_pack(pack, limit=limit)
            count = sum(e['memory_item_id'] in small for e in entries)
            assert count in (0, 3)
        # No pack/evidence cache is written in the private client home.
        for path in fixture.home.rglob('*'):
            if path.is_file() and '.git' not in path.parts:
                assert b'Retry duplication' not in path.read_bytes()
        print(json.dumps({'delivered': len(entries), 'bounded_receipt': True}))
    finally:
        fixture.doCleanups()


if __name__ == '__main__':
    main()
