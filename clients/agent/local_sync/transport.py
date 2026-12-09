"""A dedicated owner-authorized ingress credential, never an agent fallback."""
import os
from pathlib import Path
from capture.transport import Client, private_file


class LocalClient(Client):
    def __init__(self):
        path = Path(os.environ.get("REMOTE_SESSION_LOCAL_MEMORY_CONFIG", str(Path.home()/".config/remote-session/local-memory-client.json")))
        super().__init__(private_file(path))
        self.config_path = path
