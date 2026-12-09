"""Render an actual service pack with the installed client in a disposable home.

Stdin is synthetic test data. No provider, service connection or user config.
This proves context delivery, not an answering model's first-response benefit.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[3]


def main():
    pack = json.load(sys.stdin)
    with tempfile.TemporaryDirectory(prefix='mem124-client-') as temporary:
        home = Path(temporary)
        os.environ.clear()
        os.environ.update(HOME=temporary, PATH='/usr/bin:/bin')
        sys.path.insert(0, str(ROOT / 'clients/agent'))
        from installer.main import bundle
        source = (ROOT / 'crates/tricktic-memory/src/agent_bundle.rs').read_text()
        paths = re.findall(r'include_str!\("\.\./\.\./\.\./clients/agent/([^"\n]+)"\)', source)
        files = {name: (ROOT / 'clients/agent' / name).read_text() for name in paths}
        installed, revision = bundle(home, files)
        sys.path[0] = str(installed)
        from context import render
        assert Path(render.__file__).is_relative_to(installed)
        text = render.render_pack(pack, limit=6000)
        print(json.dumps({'text': text, 'bytes': len(text.encode()),
                          'bundle_revision': revision,
                          'renderer_sha256': hashlib.sha256(Path(render.__file__).read_bytes()).hexdigest(),
                          'model_calls': 0}))


if __name__ == '__main__':
    main()
