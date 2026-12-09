#!/usr/bin/env python3
"""Disposable hosting fixture: a local 20 ms model in a measured CLI child."""
import ctypes
import http.server
import json
import os
import signal
import time


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        length = int(self.headers.get('Content-Length', '0'))
        if length > 65536:
            self.send_error(413)
            return
        self.rfile.read(length)
        time.sleep(0.020)
        body = json.dumps({'output': None}).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == '__main__':
    parent = os.getppid()
    # Linux fixture only: a killed worker cannot leave a model child behind.
    if ctypes.CDLL(None).prctl(1, signal.SIGKILL, 0, 0, 0) != 0:
        raise SystemExit('parent-death signal unavailable')
    if os.getppid() != parent:
        raise SystemExit('worker exited during startup')
    with http.server.ThreadingHTTPServer(('127.0.0.1', 0), Model) as server:
        print(server.server_port, flush=True)
        server.serve_forever(poll_interval=0.05)
