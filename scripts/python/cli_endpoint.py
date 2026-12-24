"""Locate a running backcraft server's loopback CLI endpoint for test harnesses.

`backcraft mcp-serve` (every exposure) publishes
`<data-root>/.cli-endpoint.json`: a 0600 file naming its 127.0.0.1-only CLI
listener and a per-process bearer token. The authoring and maintenance tools
that the Local/Trading MCP endpoints no longer serve are reached by sending
the same JSON-RPC to that URL with `Authorization: Bearer <token>`.
"""

import json
import os
from pathlib import Path
import re
import stat
import time
import urllib.error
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
    # Open once without following a symlink or blocking on a FIFO, then check
    # and read that same descriptor so the file cannot be swapped in between.
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as error:
        if isinstance(error, FileNotFoundError):
            raise
        raise RuntimeError(f"{path} cannot be opened safely: {error.strerror}") from None
    with os.fdopen(descriptor, "rb") as handle:
        info = os.fstat(handle.fileno())
        if not stat.S_ISREG(info.st_mode):
            raise RuntimeError(f"{path} is not a regular file")
        if info.st_mode & 0o177:
            raise RuntimeError(f"{path} permissions must be 0600 or stricter")
        if info.st_uid != os.geteuid():
            raise RuntimeError(f"{path} is owned by another user")
        if info.st_size > _MAX_BYTES:
            raise RuntimeError(f"{path} exceeds {_MAX_BYTES} bytes")
        raw = handle.read(_MAX_BYTES + 1)
    if len(raw) > _MAX_BYTES:
        raise RuntimeError(f"{path} exceeds {_MAX_BYTES} bytes")
    record = json.loads(raw.decode("utf-8"))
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


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise urllib.error.HTTPError(req.full_url, code, "redirect refused", headers, fp)


def direct_opener():
    """URL opener that never routes through an environment proxy and never follows
    a redirect (the token must reach only the loopback listener; urllib would
    forward Authorization on 301/302/303)."""
    return urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirect())
