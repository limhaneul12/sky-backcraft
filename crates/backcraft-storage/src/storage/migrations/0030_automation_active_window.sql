-- Optional per-session active window. Strategy decisions act only on candles
-- closing in [active_from_utc, active_until_utc); a NULL bound is open, and a
-- session without a row has no window. Kept out of risk_json, which every
-- active session on one account must share, and out of automation_sessions so
-- no existing row changes.
CREATE TABLE automation_session_windows (
    session_id TEXT PRIMARY KEY REFERENCES automation_sessions(session_id),
    active_from_utc TEXT,
    active_until_utc TEXT,
    CHECK (active_from_utc IS NULL OR active_until_utc IS NULL
        OR active_from_utc < active_until_utc)
) STRICT;

-- Extend the durable lifecycle request vocabulary with SET_WINDOW, as 0028
-- did; the table has no inbound references and keeps its rows and checks.
CREATE TABLE automation_session_requests_v4 (
    request_id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES automation_sessions(session_id),
    account_identity TEXT,
    action TEXT NOT NULL CHECK (action IN (
        'START', 'PAUSE', 'RESUME', 'STOP', 'CANCEL_ORDER', 'RECORD_BASELINE',
        'ACKNOWLEDGE_ACCOUNT_FLOW', 'SET_WINDOW'
    )),
    payload_digest TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    state TEXT NOT NULL CHECK (state IN ('PENDING', 'APPLIED', 'REJECTED')),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    reason TEXT,
    created_at_utc TEXT NOT NULL
) STRICT;

INSERT INTO automation_session_requests_v4 (
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
)
SELECT
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
FROM automation_session_requests;

DROP TABLE automation_session_requests;
ALTER TABLE automation_session_requests_v4 RENAME TO automation_session_requests;
