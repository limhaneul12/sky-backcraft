-- Extend the durable lifecycle request vocabulary with TACTICAL_ORDER, as 0028
-- and 0030 did; the table has no inbound references and keeps its rows and checks.
CREATE TABLE automation_session_requests_v5 (
    request_id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES automation_sessions(session_id),
    account_identity TEXT,
    action TEXT NOT NULL CHECK (action IN (
        'START', 'PAUSE', 'RESUME', 'STOP', 'CANCEL_ORDER', 'RECORD_BASELINE',
        'ACKNOWLEDGE_ACCOUNT_FLOW', 'SET_WINDOW', 'TACTICAL_ORDER'
    )),
    payload_digest TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    state TEXT NOT NULL CHECK (state IN ('PENDING', 'APPLIED', 'REJECTED')),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    reason TEXT,
    created_at_utc TEXT NOT NULL
) STRICT;

INSERT INTO automation_session_requests_v5 (
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
)
SELECT
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
FROM automation_session_requests;

DROP TABLE automation_session_requests;
ALTER TABLE automation_session_requests_v5 RENAME TO automation_session_requests;

-- Record synthetic intrabar/tactical observations in an additive side-table so
-- automation_candles keeps its exact schema and rows while pure finalized-candle
-- mark valuation, charts, and review snapshot bijections exclude synthetic ticks.
CREATE TABLE automation_synthetic_observations (
    session_id TEXT NOT NULL,
    observation_id TEXT NOT NULL,
    PRIMARY KEY (session_id, observation_id),
    FOREIGN KEY (session_id, observation_id)
        REFERENCES automation_candles(session_id, observation_id)
) STRICT;
