-- Stage D Item 05: account-wide shared capital caps, approval-bound per-strategy
-- capital allocations, append-only allocation/recall ledger events, and idempotent
-- capital governance requests.
--
-- New STRICT tables only: prior tables remain structurally unchanged so historical
-- databases upgrade with zero row drift and legacy sessions keep unattributed
-- `capital_allocation: None` rather than guessed backfills.

CREATE TABLE automation_account_capital_caps (
    account_identity TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('MOCK', 'LIVE')),
    max_account_capital_krw TEXT NOT NULL,
    max_account_order_notional_krw TEXT NOT NULL,
    max_account_daily_notional_krw TEXT NOT NULL,
    max_account_asset_exposure_krw TEXT NOT NULL,
    max_account_daily_loss_krw TEXT NOT NULL,
    account_held_funds_krw TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    updated_at_utc TEXT NOT NULL,
    request_id TEXT NOT NULL,
    operator_note TEXT,
    PRIMARY KEY (account_identity, mode)
) STRICT;

CREATE TABLE automation_strategy_capital_allocations (
    allocation_id TEXT PRIMARY KEY,
    account_identity TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('MOCK', 'LIVE')),
    policy_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    definition_digest TEXT NOT NULL,
    session_id TEXT REFERENCES automation_sessions(session_id),
    approval_id TEXT NOT NULL REFERENCES automation_strategy_approvals(approval_id),
    approval_digest TEXT NOT NULL,
    allocated_amount_krw TEXT NOT NULL,
    strategy_held_funds_krw TEXT NOT NULL,
    max_order_notional_krw TEXT NOT NULL,
    max_asset_exposure_krw TEXT NOT NULL,
    max_loss_krw TEXT NOT NULL,
    hard_stop_loss_bps INTEGER CHECK (
        hard_stop_loss_bps IS NULL OR hard_stop_loss_bps BETWEEN 1 AND 10000
    ),
    valid_from_utc TEXT NOT NULL,
    valid_until_utc TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    state TEXT NOT NULL CHECK (state IN ('ACTIVE', 'RECALLED')),
    created_at_utc TEXT NOT NULL,
    updated_at_utc TEXT NOT NULL,
    last_request_id TEXT NOT NULL,
    note TEXT,
    CHECK (valid_from_utc < valid_until_utc)
) STRICT;

CREATE INDEX automation_capital_allocations_account
    ON automation_strategy_capital_allocations(account_identity, mode, state, allocation_id);

CREATE UNIQUE INDEX automation_capital_allocations_active_session
    ON automation_strategy_capital_allocations(session_id)
    WHERE session_id IS NOT NULL AND state = 'ACTIVE';

CREATE INDEX automation_capital_allocations_approval
    ON automation_strategy_capital_allocations(approval_id, allocation_id);

CREATE TABLE automation_strategy_capital_events (
    event_sequence INTEGER PRIMARY KEY AUTOINCREMENT CHECK (event_sequence > 0),
    event_kind TEXT NOT NULL CHECK (
        event_kind IN (
            'ACCOUNT_CAP_SET',
            'CAPITAL_ALLOCATED',
            'CAPITAL_UPDATED',
            'CAPITAL_RECALLED',
            'ALLOCATION_SESSION_BOUND'
        )
    ),
    account_identity TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('MOCK', 'LIVE')),
    allocation_id TEXT REFERENCES automation_strategy_capital_allocations(allocation_id),
    session_id TEXT REFERENCES automation_sessions(session_id),
    approval_id TEXT REFERENCES automation_strategy_approvals(approval_id),
    request_id TEXT NOT NULL,
    version INTEGER NOT NULL CHECK (version >= 1),
    delta_allocated_krw TEXT NOT NULL,
    allocated_after_krw TEXT NOT NULL,
    held_funds_after_krw TEXT NOT NULL,
    valid_from_utc TEXT,
    valid_until_utc TEXT,
    detail_json TEXT NOT NULL CHECK (json_valid(detail_json)),
    observed_at_utc TEXT NOT NULL
) STRICT;

CREATE INDEX automation_capital_events_account
    ON automation_strategy_capital_events(account_identity, event_sequence DESC);

CREATE INDEX automation_capital_events_allocation
    ON automation_strategy_capital_events(allocation_id, event_sequence DESC);

CREATE INDEX automation_capital_events_session
    ON automation_strategy_capital_events(session_id, event_sequence DESC);

CREATE TRIGGER automation_strategy_capital_events_no_update
    BEFORE UPDATE ON automation_strategy_capital_events
BEGIN
    SELECT RAISE(ABORT, 'automation_strategy_capital_events is append-only');
END;

CREATE TRIGGER automation_strategy_capital_events_no_delete
    BEFORE DELETE ON automation_strategy_capital_events
BEGIN
    SELECT RAISE(ABORT, 'automation_strategy_capital_events is append-only');
END;

CREATE TABLE automation_capital_requests (
    request_id TEXT PRIMARY KEY,
    action TEXT NOT NULL CHECK (
        action IN (
            'SET_ACCOUNT_CAP',
            'ALLOCATE_CAPITAL',
            'UPDATE_ALLOCATION',
            'RECALL_CAPITAL',
            'BIND_ALLOCATION_SESSION'
        )
    ),
    account_identity TEXT,
    allocation_id TEXT,
    session_id TEXT,
    approval_id TEXT,
    payload_digest TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    state TEXT NOT NULL CHECK (state IN ('APPLIED', 'REJECTED')),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    reason TEXT,
    created_at_utc TEXT NOT NULL
) STRICT;
