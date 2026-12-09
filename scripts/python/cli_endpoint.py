"""Locate a running spot-lab server's loopback CLI endpoint for test harnesses.

`spot-lab mcp-serve` (every exposure except --public-no-auth) publishes
`<data-root>/.cli-endpoint.json`: a 0600 file naming its 127.0.0.1-only CLI
listener and a per-process bearer token. The authoring and maintenance tools
that the Local/Bearer/OAuth MCP endpoints no longer serve are reached by sending
the same JSON-RPC to that URL with `Authorization: Bearer <token>`.
"""

import json
import os
from pathlib import Path
import re
import stat
import time
import urllib.request


DESCRIPTOR = ".cli-endpoint.json"
SCHEMA_VERSION = "spot-lab-cli-endpoint-v1"
_FIELDS = {"schema_version", "url", "token", "pid"}
_URL = re.compile(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})/mcp")
_TOKEN = re.compile(r"[0-9A-Fa-f]{64}")
_MAX_BYTES = 4096


def load_cli_endpoint(data_root):
    """Return {"url", "token"} from the descriptor, refusing unsafe or foreign files.

    Raises FileNotFoundError when no server published an endpoint for the root.
    """
    path = Path(data_root) / DESCRIPTOR
    info = os.lstat(path)
    if not stat.S_ISREG(info.st_mode):
        raise RuntimeError(f"{path} is not a regular file")
    if info.st_mode & 0o177:
        raise RuntimeError(f"{path} permissions must be 0600 or stricter")
    if info.st_uid != os.geteuid():
        raise RuntimeError(f"{path} is owned by another user")
    if info.st_size > _MAX_BYTES:
        raise RuntimeError(f"{path} exceeds {_MAX_BYTES} bytes")
    record = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(record, dict) or set(record) != _FIELDS:
        raise RuntimeError(f"{path} is not a CLI endpoint record")
    if record["schema_version"] != SCHEMA_VERSION:
        raise RuntimeError(f"{path} has unsupported schema_version")
    url = record["url"]
    match = _URL.fullmatch(url) if isinstance(url, str) else None
    if match is None or not 0 < int(match.group(1)) < 65536:
        raise RuntimeError(f"{path} url must be http://127.0.0.1:<port>/mcp")
    token = record["token"]
    if not isinstance(token, str) or not _TOKEN.fullmatch(token):
        raise RuntimeError(f"{path} token must be 64 hexadecimal characters")
    return {"url": url, "token": token}


def wait_for_cli_endpoint(data_root, timeout=20, interval=0.1):
    """Poll until the server has published its descriptor."""
    deadline = time.monotonic() + timeout
    while True:
        try:
            return load_cli_endpoint(data_root)
        except FileNotFoundError:
            if time.monotonic() >= deadline:
                raise RuntimeError(
                    f"no CLI endpoint published under {data_root} within {timeout}s"
                ) from None
            time.sleep(interval)


def direct_opener():
    """URL opener that never routes through an environment proxy (the token
    must reach only the loopback listener)."""
    return urllib.request.build_opener(urllib.request.ProxyHandler({}))
