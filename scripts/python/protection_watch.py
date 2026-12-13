"""Independent, read-only LIVE protection watchdog for a Heterarchy observer.

The observer publishes a minimal dashboard projection to a private inbox by
atomic rename. This process never opens Backcraft's data root or holds a token.
State and a bounded incident history survive restarts. Only transitions go to
stdout. The operator decides where to deliver those notifications.
"""

import argparse
from datetime import datetime, timedelta, timezone
from decimal import Decimal, InvalidOperation
import fcntl
import json
import os
from pathlib import Path
import re
import stat
import tempfile
import time


BLOCKERS = frozenset("""
POSITION_UNKNOWN HARD_STOP_NOT_CONFIGURED TRIGGER_UNAVAILABLE SESSION_NOT_RUNNING
RECONCILIATION_REQUIRED UNRESOLVED_ORDERS ACCOUNT_UNAVAILABLE BALANCE_NOT_FRESH
INSUFFICIENT_FREE_BALANCE FEED_NOT_FRESH MARKET_NOT_READY PRIVATE_NOT_READY
EMERGENCY_STOP ADMISSION_BLOCKED LIVE_SEND_DISABLED ORDER_LIMIT ORDER_BOUNDS
ORDER_RULES_UNKNOWN ADMISSION_UNKNOWN
""".split())
MAX_HISTORY = 64
MAX_BYTES = 128 * 1024
MAX_FUTURE_SKEW_SECONDS = 5


def read_private(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as f:
        info = os.fstat(fd)
        if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077 or info.st_nlink != 1):
            raise ValueError("unsafe monitor file")
        data = f.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES:
        raise ValueError("oversized monitor file")
    return json.loads(data, parse_float=Decimal)


def utc(value):
    if not isinstance(value, str):
        raise ValueError("missing clock")
    at = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if at.tzinfo is None:
        raise ValueError("missing time zone")
    return at.astimezone(timezone.utc)


def assess(data, session_id, now, max_age, last_seen):
    """Validate identity, freshness and the server verdict. Never infer a trigger."""
    session = data["session"]
    if session["mode"] != "LIVE" or session["session_id"] != session_id:
        raise ValueError("wrong observation scope")
    observed = utc(data["observed_at_utc"])
    if observed > now + timedelta(seconds=MAX_FUTURE_SKEW_SECONDS) or (
        last_seen and observed < utc(last_seen)
    ):
        raise ValueError("invalid clock")
    if (now - observed).total_seconds() >= max_age:
        return "UNKNOWN", ["HEARTBEAT_EXPIRED"], last_seen
    view = data["protection_availability"]
    status, reasons = view["status"], view["blockers"]
    if not isinstance(reasons, list) or not all(v in BLOCKERS for v in reasons):
        raise ValueError("unknown blocker")
    qty = view["strategy_quantity"]
    if qty is not None:
        qty = Decimal(str(qty))
        if not qty.is_finite() or qty < 0:
            raise ValueError("invalid position")
    configured = view["hard_stop_configured"]
    if type(configured) is not bool:
        raise ValueError("missing stop configuration")
    if status == "READY":
        if not configured or not qty or reasons or session["state"] != "RUNNING":
            raise ValueError("inconsistent ready state")
    elif status == "NO_POSITION":
        if qty != 0 or reasons:
            raise ValueError("unproven flat position")
    elif status not in ("UNKNOWN", "BLOCKED") or not reasons:
        raise ValueError("missing protection evidence")
    return status, sorted(set(reasons)), observed.isoformat()


def poll(directory, session_id, now, max_age):
    checkpoint = directory / (session_id + ".state.json")
    try:
        previous = read_private(checkpoint)
    except FileNotFoundError:
        previous = {"history": [], "last_seen": None, "incident": None}
    last_seen = previous["last_seen"]
    try:
        snapshot = read_private(directory / (session_id + ".json"))
        status, causes, seen = assess(snapshot, session_id, now, max_age, last_seen)
    except FileNotFoundError:
        status, causes, seen = "UNKNOWN", ["OBSERVATION_MISSING"], last_seen
    except (ValueError, KeyError, TypeError, OSError, InvalidOperation, OverflowError, RecursionError):
        status, causes, seen = "UNKNOWN", ["OBSERVATION_INVALID"], last_seen
    incident = previous["incident"]
    events = []
    at = now.isoformat()
    unhealthy = status in ("UNKNOWN", "BLOCKED")
    changed = incident and (incident["status"] != status or incident["causes"] != causes)
    if incident and (changed or not unhealthy):
        duration = (now - utc(incident["started_at"])).total_seconds()
        if duration < 0:
            raise ValueError("monitor clock moved backwards")
        events.append({**incident, "event": "END", "ended_at": at,
                       "duration_seconds": int(duration), "ended_by": status,
                       "new_causes": causes})
        incident = None
    if unhealthy and not incident:
        incident = {"status": status, "causes": causes, "started_at": at}
        events.append({**incident, "event": "START"})
    if events or seen != last_seen or previous.get("status") != status:
        state = {"session_id": session_id, "last_seen": seen, "status": status,
                 "incident": incident, "history": (previous["history"] + events)[-MAX_HISTORY:]}
        with tempfile.NamedTemporaryFile(dir=directory, mode="w", delete=False) as tmp:
            pending = Path(tmp.name)
            try:
                json.dump(state, tmp, separators=(",", ":"))
                tmp.flush()
                os.fsync(tmp.fileno())
                os.replace(pending, checkpoint)
            finally:
                pending.unlink(missing_ok=True)
    return [{"session_id": session_id, "last_seen": seen, **event} for event in events]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--session-id", required=True)
    parser.add_argument("--max-age-seconds", type=int, required=True)
    parser.add_argument("--once", action="store_true", help="one sample for an independent scheduler")
    args = parser.parse_args()
    if not re.fullmatch(r"[a-zA-Z0-9_-]{1,96}", args.session_id) or args.max_age_seconds < 1:
        parser.error("invalid session ID or heartbeat limit")
    try:
        directory = args.directory
        guard = os.open(directory, os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW)
        try:
            info = os.fstat(guard)
            if info.st_uid != os.getuid() or info.st_mode & 0o077:
                parser.error("use a dedicated private observer directory (0700)")
            # A separate directory per watcher prevents competing checkpoint updates.
            fcntl.flock(guard, fcntl.LOCK_EX | fcntl.LOCK_NB)
            while True:
                for event in poll(directory, args.session_id, datetime.now(timezone.utc),
                                  args.max_age_seconds):
                    print(json.dumps(event, separators=(",", ":")), flush=True)
                if args.once:
                    return
                time.sleep(min(5, args.max_age_seconds / 2))
        finally:
            os.close(guard)
    except (OSError, ValueError, KeyError, TypeError, OverflowError, RecursionError):
        parser.exit(1, "protection watch unavailable: check private files, lock and clock\n")


if __name__ == "__main__":
    main()
