"""The harness reads the CLI endpoint descriptor exactly as strictly as backcraft."""

import http.server
import json
import os
from pathlib import Path
import sys
import socket
import tempfile
import threading
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cli_endpoint import DESCRIPTOR, direct_opener, load_cli_endpoint, wait_for_cli_endpoint


GOOD = {
    "schema_version": "spot-lab-cli-endpoint-v1",
    "url": "http://127.0.0.1:43210/mcp",
    "token": "a" * 64,
    "pid": 42,
}


class CliEndpointTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = Path(self.directory.name)
        self.path = self.root / DESCRIPTOR

    def tearDown(self):
        self.directory.cleanup()

    def write(self, record, mode=0o600):
        self.path.write_text(json.dumps(record))
        os.chmod(self.path, mode)

    def test_valid_descriptor_yields_url_and_token(self):
        self.write(GOOD)
        self.assertEqual(
            load_cli_endpoint(self.root),
            {"url": GOOD["url"], "token": GOOD["token"]},
        )

    def test_missing_descriptor_means_no_server(self):
        with self.assertRaises(FileNotFoundError):
            load_cli_endpoint(self.root)
        with self.assertRaises(RuntimeError):
            wait_for_cli_endpoint(self.root, timeout=0.2, interval=0.05)

    def test_unsafe_or_malformed_descriptors_are_refused(self):
        cases = [
            (GOOD, 0o644),
            (GOOD, 0o640),
            ({**GOOD, "url": "http://localhost:43210/mcp"}, 0o600),
            ({**GOOD, "url": "http://127.0.0.1:43210/other"}, 0o600),
            ({**GOOD, "url": "http://127.0.0.1:99999/mcp"}, 0o600),
            ({**GOOD, "token": "z" * 64}, 0o600),
            ({**GOOD, "schema_version": "v0"}, 0o600),
            ({**GOOD, "extra": True}, 0o600),
        ]
        for record, mode in cases:
            with self.subTest(record=record, mode=oct(mode)):
                self.write(record, mode)
                with self.assertRaises(RuntimeError):
                    load_cli_endpoint(self.root)

    def test_symlinked_descriptor_is_refused(self):
        target = self.root / "target.json"
        target.write_text(json.dumps(GOOD))
        os.chmod(target, 0o600)
        self.path.symlink_to(target)
        with self.assertRaises(RuntimeError):
            load_cli_endpoint(self.root)

    def test_fifo_descriptor_is_refused_without_blocking(self):
        os.mkfifo(self.path, 0o600)
        outcome = {}

        def load():
            try:
                load_cli_endpoint(self.root)
            except Exception as error:  # recorded and asserted below
                outcome["error"] = error

        reader = threading.Thread(target=load, daemon=True)
        reader.start()
        reader.join(timeout=5)
        self.assertFalse(reader.is_alive(), "loading a FIFO descriptor blocked")
        self.assertIsInstance(outcome.get("error"), RuntimeError)

    def test_direct_opener_ignores_environment_proxies(self):
        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(204)
                self.end_headers()

            def log_message(self, *args):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        with socket.socket() as proxy:
            proxy.bind(("127.0.0.1", 0))
            proxy.listen()
            proxy.setblocking(False)
            proxy_url = "http://127.0.0.1:%d" % proxy.getsockname()[1]
            try:
                with patch.dict(os.environ, {"HTTP_PROXY": proxy_url, "http_proxy": proxy_url,
                                             "ALL_PROXY": proxy_url, "NO_PROXY": "*"}):
                    url = "http://127.0.0.1:%d/mcp" % server.server_address[1]
                    with direct_opener().open(url, timeout=5) as response:
                        self.assertEqual(response.status, 204)
                with self.assertRaises(BlockingIOError):
                    proxy.accept()
            finally:
                server.shutdown()
                server.server_close()


if __name__ == "__main__":
    unittest.main()
