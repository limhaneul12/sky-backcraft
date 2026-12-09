-- Explicit operator acknowledgement of an external KRW cash flow (deposit or
-- withdrawal) on a LIVE account whose activation reference already exists.
-- The activation reference row is never rewritten: each acknowledgement is an
-- append-only fact that the account-balance ledger and the activation loss
-- guard add to the reference. An acknowledgement applies to the account read
-- it was computed from (snapshot_sequence) and to every read recorded after it.

-- Extend the durable lifecycle request vocabulary without changing prior
-- migrations. The table has no inbound references; keep its rows and checks.
CREATE TABLE automation_session_requests_v3 (
    request_id TEXT PRIMARY KEY,
    session_id TEXT REFERENCES automation_sessions(session_id),
    account_identity TEXT,
    action TEXT NOT NULL CHECK (action IN (
        'START', 'PAUSE', 'RESUME', 'STOP', 'CANCEL_ORDER', 'RECORD_BASELINE',
        'ACKNOWLEDGE_ACCOUNT_FLOW'
    )),
    payload_digest TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    state TEXT NOT NULL CHECK (state IN ('PENDING', 'APPLIED', 'REJECTED')),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    reason TEXT,
    created_at_utc TEXT NOT NULL
) STRICT;

INSERT INTO automation_session_requests_v3 (
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
)
SELECT
    request_id, session_id, account_identity, action, payload_digest,
    request_json, state, response_json, reason, created_at_utc
FROM automation_session_requests;

DROP TABLE automation_session_requests;
ALTER TABLE automation_session_requests_v3 RENAME TO automation_session_requests;

-- request_id deliberately carries no foreign key: the request table is rebuilt
-- whenever its action vocabulary grows, as above. The acknowledgement and its
-- APPLIED request row are written in one transaction.
CREATE TABLE automation_account_flow_acknowledgements (
    request_id TEXT PRIMARY KEY,
    account_identity TEXT NOT NULL
        REFERENCES automation_live_activation_references(account_identity) ON DELETE RESTRICT,
    session_id TEXT NOT NULL REFERENCES automation_sessions(session_id) ON DELETE RESTRICT,
    currency TEXT NOT NULL CHECK (currency = 'KRW'),
    amount_krw TEXT NOT NULL CHECK (length(amount_krw) BETWEEN 1 AND 64),
    snapshot_sequence INTEGER NOT NULL UNIQUE
        REFERENCES automation_account_snapshots(snapshot_sequence) ON DELETE RESTRICT,
    control_sequence INTEGER NOT NULL CHECK (control_sequence >= 0),
    acknowledged_at_utc TEXT NOT NULL
) STRICT;

CREATE INDEX automation_account_flow_acknowledgements_account
    ON automation_account_flow_acknowledgements(account_identity, snapshot_sequence);

-- INSERT OR REPLACE deletes the conflicting row without firing the delete
-- trigger (recursive triggers are off), so refuse any insert that would
-- collide with an existing key before conflict resolution runs.
CREATE TRIGGER automation_account_flow_acknowledgements_no_replace
    BEFORE INSERT ON automation_account_flow_acknowledgements
    WHEN EXISTS (
        SELECT 1 FROM automation_account_flow_acknowledgements
        WHERE request_id = NEW.request_id OR snapshot_sequence = NEW.snapshot_sequence
    )
BEGIN
    SELECT RAISE(ABORT, 'automation_account_flow_acknowledgements is append-only');
END;

CREATE TRIGGER automation_account_flow_acknowledgements_no_update
    BEFORE UPDATE ON automation_account_flow_acknowledgements
BEGIN
    SELECT RAISE(ABORT, 'automation_account_flow_acknowledgements is append-only');
END;

CREATE TRIGGER automation_account_flow_acknowledgements_no_delete
    BEFORE DELETE ON automation_account_flow_acknowledgements
BEGIN
    SELECT RAISE(ABORT, 'automation_account_flow_acknowledgements is append-only');
END;
