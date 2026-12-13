"""Deterministic tests for the independent read-only LIVE protection watchdog."""

from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import protection_watch as pw


SESSION_ID = "live-btc-1"
T0 = datetime(2026, 12, 13, 8, 0, 0, tzinfo=timezone.utc)


def snapshot(
    observed_at,
    *,
    status="READY",
    qty="0.01",
    configured=True,
    blockers=None,
    mode="LIVE",
    session_id=SESSION_ID,
    session_state="RUNNING",
):
    return {
        "observed_at_utc": observed_at.isoformat().replace("+00:00", "Z"),
        "session": {
            "session_id": session_id,
            "mode": mode,
            "state": session_state,
        },
        "protection_availability": {
            "status": status,
            "strategy_quantity": qty,
            "hard_stop_configured": configured,
            "blockers": [] if blockers is None else blockers,
        },
    }


def write_private(path: Path, payload: dict) -> None:
    tmp = path.with_suffix(".tmp")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        json.dump(payload, handle)
    os.replace(tmp, path)


class ProtectionWatchTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self._tmp.name)
        os.chmod(self.dir, 0o700)
        self.snap = self.dir / f"{SESSION_ID}.json"

    def tearDown(self):
        self._tmp.cleanup()

    def test_transitions_deduplicate_causes_record_duration_and_survive_restart(self):
        write_private(self.snap, snapshot(T0))
        self.assertEqual(pw.poll(self.dir, SESSION_ID, T0 + timedelta(seconds=2), 30), [])

        # Slight <=5s future skew is tolerated without false invalidation.
        write_private(self.snap, snapshot(T0 + timedelta(seconds=10)))
        self.assertEqual(pw.poll(self.dir, SESSION_ID, T0 + timedelta(seconds=7), 30), [])

        # Outage starts: one START event with sorted deduplicated causes.
        t1 = T0 + timedelta(seconds=20)
        write_private(
            self.snap,
            snapshot(
                t1,
                status="BLOCKED",
                blockers=["LIVE_SEND_DISABLED", "PRIVATE_NOT_READY", "LIVE_SEND_DISABLED"],
            ),
        )
        events = pw.poll(self.dir, SESSION_ID, t1 + timedelta(seconds=1), 30)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["event"], "START")
        self.assertEqual(events[0]["status"], "BLOCKED")
        self.assertEqual(events[0]["causes"], ["LIVE_SEND_DISABLED", "PRIVATE_NOT_READY"])

        # Same causes on next poll emit nothing (deduplication).
        t2 = t1 + timedelta(seconds=10)
        write_private(
            self.snap,
            snapshot(t2, status="BLOCKED", blockers=["PRIVATE_NOT_READY", "LIVE_SEND_DISABLED"]),
        )
        self.assertEqual(pw.poll(self.dir, SESSION_ID, t2 + timedelta(seconds=1), 30), [])

        # Cause set changes -> END previous with duration + START new.
        t3 = t1 + timedelta(seconds=25)
        write_private(
            self.snap,
            snapshot(t3, status="BLOCKED", blockers=["EMERGENCY_STOP"]),
        )
        events = pw.poll(self.dir, SESSION_ID, t3 + timedelta(seconds=1), 30)
        self.assertEqual([e["event"] for e in events], ["END", "START"])
        self.assertEqual(events[0]["duration_seconds"], 25)
        self.assertEqual(events[0]["new_causes"], ["EMERGENCY_STOP"])
        self.assertEqual(events[1]["causes"], ["EMERGENCY_STOP"])

        # Recovery to flat NO_POSITION ends the active incident and persists history.
        t4 = t3 + timedelta(seconds=15)
        write_private(
            self.snap,
            snapshot(t4, status="NO_POSITION", qty="0", blockers=[]),
        )
        events = pw.poll(self.dir, SESSION_ID, t4 + timedelta(seconds=1), 30)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["event"], "END")
        self.assertEqual(events[0]["duration_seconds"], 15)
        self.assertEqual(events[0]["ended_by"], "NO_POSITION")

        checkpoint = pw.read_private(self.dir / f"{SESSION_ID}.state.json")
        self.assertIsNone(checkpoint["incident"])
        self.assertEqual(len(checkpoint["history"]), 4)
        self.assertEqual(checkpoint["status"], "NO_POSITION")

    def test_heartbeat_expiry_missing_and_invalid_observations_fail_closed(self):
        # Missing snapshot triggers OBSERVATION_MISSING.
        events = pw.poll(self.dir, SESSION_ID, T0, 30)
        self.assertEqual(events[0]["event"], "START")
        self.assertEqual(events[0]["causes"], ["OBSERVATION_MISSING"])

        # Recover to READY, then stop writing until heartbeat expires (app died).
        t1 = T0 + timedelta(seconds=5)
        write_private(self.snap, snapshot(t1))
        events = pw.poll(self.dir, SESSION_ID, t1 + timedelta(seconds=1), 30)
        self.assertEqual(events[0]["event"], "END")

        t_expired = t1 + timedelta(seconds=31)
        events = pw.poll(self.dir, SESSION_ID, t_expired, 30)
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["event"], "START")
        self.assertEqual(events[0]["causes"], ["HEARTBEAT_EXPIRED"])
        self.assertEqual(events[0]["last_seen"], t1.isoformat())

        # Invalid cases all yield OBSERVATION_INVALID (never READY).
        invalid_payloads = [
            snapshot(t_expired, mode="MOCK"),
            snapshot(t_expired, session_id="other-session"),
            snapshot(t_expired, status="READY", qty="0"),
            snapshot(t_expired, status="READY", configured=False),
            snapshot(t_expired, status="READY", session_state="PAUSED"),
            snapshot(t_expired, status="BLOCKED", blockers=["FUTURE_UNKNOWN_CODE"]),
            snapshot(t_expired + timedelta(seconds=20)),  # >5s future skew
            snapshot(t1 - timedelta(seconds=1)),  # clock rollback before last_seen
        ]
        for idx, payload in enumerate(invalid_payloads):
            write_private(self.snap, payload)
            now = t_expired + timedelta(seconds=idx + 1)
            out = pw.poll(self.dir, SESSION_ID, now, 30)
            state = pw.read_private(self.dir / f"{SESSION_ID}.state.json")
            self.assertEqual(state["incident"]["causes"], ["OBSERVATION_INVALID"], f"case {idx}: {out}")

        # World-readable file permissions and symlinks must be rejected.
        write_private(self.snap, snapshot(t_expired + timedelta(seconds=20)))
        os.chmod(self.snap, 0o644)
        pw.poll(self.dir, SESSION_ID, t_expired + timedelta(seconds=21), 30)
        state = pw.read_private(self.dir / f"{SESSION_ID}.state.json")
        self.assertEqual(state["incident"]["causes"], ["OBSERVATION_INVALID"])

        real_target = self.dir / "real.json"
        write_private(real_target, snapshot(t_expired + timedelta(seconds=25)))
        self.snap.unlink()
        self.snap.symlink_to(real_target)
        pw.poll(self.dir, SESSION_ID, t_expired + timedelta(seconds=26), 30)
        state = pw.read_private(self.dir / f"{SESSION_ID}.state.json")
        self.assertEqual(state["incident"]["causes"], ["OBSERVATION_INVALID"])


if __name__ == "__main__":
    unittest.main()
