-- Stage D Item 08: immutable strategy validation & live adoption approvals,
-- durable per-account enforcement policy, session-to-approval bindings,
-- idempotent adoption governance requests, and append-only audit trail.
--
-- New STRICT tables only: prior tables (including automation_sessions and
-- automation_session_requests) remain structurally unchanged so historical
-- databases upgrade with zero row drift.

CREATE TABLE automation_strategy_approvals (
    approval_id TEXT PRIMARY KEY,
    approval_digest TEXT NOT NULL,
    request_id TEXT NOT NULL UNIQUE,
    account_identity TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('MOCK', 'LIVE')),
    policy_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    definition_digest TEXT NOT NULL,
    dataset_id TEXT NOT NULL,
    dataset_semantic_digest TEXT NOT NULL,
    market TEXT NOT NULL,
    decision_interval TEXT NOT NULL,
    cost_assumptions_digest TEXT NOT NULL,
    fee_bps INTEGER NOT NULL CHECK (fee_bps BETWEEN 0 AND 10000),
    slippage_bps INTEGER NOT NULL CHECK (slippage_bps BETWEEN 0 AND 10000),
    approved_capital_krw TEXT NOT NULL,
    warmup_bars INTEGER NOT NULL CHECK (warmup_bars >= 0),
    approved_active_from_utc TEXT,
    approved_active_until_utc TEXT,
    hard_stop_loss_bps INTEGER CHECK (
        hard_stop_loss_bps IS NULL OR hard_stop_loss_bps BETWEEN 1 AND 10000
    ),
    reentry_cooldown_bars INTEGER CHECK (
        reentry_cooldown_bars IS NULL OR reentry_cooldown_bars BETWEEN 0 AND 1440
    ),
    approved_risk_json TEXT NOT NULL CHECK (json_valid(approved_risk_json)),
    acceptance_criteria_digest TEXT NOT NULL,
    criteria_frozen_at_utc TEXT NOT NULL,
    evaluation_completed_at_utc TEXT NOT NULL,
    in_sample_run_id TEXT NOT NULL,
    out_of_sample_run_id TEXT,
    research_suite_id TEXT,
    paper_session_id TEXT,
    valid_from_utc TEXT NOT NULL,
    valid_until_utc TEXT NOT NULL,
    local_policy_verified INTEGER NOT NULL CHECK (local_policy_verified IN (0, 1)),
    local_evidence_json TEXT NOT NULL CHECK (json_valid(local_evidence_json)),
    review_note TEXT,
    approval_json TEXT NOT NULL CHECK (json_valid(approval_json)),
    registered_at_utc TEXT NOT NULL,
    CHECK (criteria_frozen_at_utc <= evaluation_completed_at_utc),
    CHECK (valid_from_utc < valid_until_utc),
    CHECK (
        approved_active_from_utc IS NULL
        OR approved_active_until_utc IS NULL
        OR approved_active_from_utc < approved_active_until_utc
    )
) STRICT;

CREATE INDEX automation_strategy_approvals_account
    ON automation_strategy_approvals(account_identity, mode, registered_at_utc DESC, approval_id ASC);

CREATE INDEX automation_strategy_approvals_policy
    ON automation_strategy_approvals(policy_id, revision_id, definition_digest);

CREATE TRIGGER automation_strategy_approvals_no_replace
    BEFORE INSERT ON automation_strategy_approvals
    WHEN EXISTS (
        SELECT 1 FROM automation_strategy_approvals
        WHERE approval_id = NEW.approval_id OR request_id = NEW.request_id
    )
BEGIN
    SELECT RAISE(ABORT, 'automation_strategy_approvals is append-only');
END;

CREATE TRIGGER automation_strategy_approvals_no_update
    BEFORE UPDATE ON automation_strategy_approvals
BEGIN
    SELECT RAISE(ABORT, 'automation_strategy_approvals is immutable');
END;

CREATE TRIGGER automation_strategy_approvals_no_delete
    BEFORE DELETE ON automation_strategy_approvals
BEGIN
    SELECT RAISE(ABORT, 'automation_strategy_approvals is append-only');
END;

CREATE TABLE automation_adoption_policies (
    account_identity TEXT NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('MOCK', 'LIVE')),
    enforcement TEXT NOT NULL CHECK (
        enforcement IN ('OBSERVE_LEGACY', 'ENFORCE_LIVE_APPROVAL')
    ),
    sequence INTEGER NOT NULL CHECK (sequence >= 1),
    request_id TEXT NOT NULL,
    operator_note TEXT,
    updated_at_utc TEXT NOT NULL,
    PRIMARY KEY (account_identity, mode)
) STRICT;

CREATE TABLE automation_session_approvals (
    session_id TEXT PRIMARY KEY REFERENCES automation_sessions(session_id),
    approval_id TEXT NOT NULL REFERENCES automation_strategy_approvals(approval_id),
    approval_digest TEXT NOT NULL,
    binding_source TEXT NOT NULL CHECK (binding_source IN ('START', 'BIND_APPROVAL')),
    bound_request_id TEXT NOT NULL,
    bound_at_utc TEXT NOT NULL
) STRICT;

CREATE INDEX automation_session_approvals_approval
    ON automation_session_approvals(approval_id, session_id);

CREATE TABLE automation_adoption_requests (
    request_id TEXT PRIMARY KEY,
    action TEXT NOT NULL CHECK (
        action IN ('REGISTER_APPROVAL', 'SET_ADOPTION_POLICY', 'BIND_APPROVAL')
    ),
    account_identity TEXT,
    session_id TEXT REFERENCES automation_sessions(session_id),
    approval_id TEXT,
    payload_digest TEXT NOT NULL,
    request_json TEXT NOT NULL CHECK (json_valid(request_json)),
    state TEXT NOT NULL CHECK (state IN ('APPLIED', 'REJECTED')),
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    reason TEXT,
    created_at_utc TEXT NOT NULL
) STRICT;

CREATE TABLE automation_adoption_audit_events (
    event_sequence INTEGER PRIMARY KEY AUTOINCREMENT CHECK (event_sequence > 0),
    event_kind TEXT NOT NULL CHECK (
        event_kind IN (
            'APPROVAL_REGISTERED',
            'ADOPTION_POLICY_UPDATED',
            'SESSION_APPROVAL_BOUND',
            'START_REFUSED',
            'RESUME_REFUSED',
            'SET_WINDOW_REFUSED',
            'BIND_REFUSED',
            'ORDER_EXPIRED_ENTRY_BLOCKED'
        )
    ),
    account_identity TEXT,
    mode TEXT CHECK (mode IS NULL OR mode IN ('MOCK', 'LIVE')),
    session_id TEXT,
    approval_id TEXT,
    request_id TEXT,
    reason_code TEXT NOT NULL,
    reason_detail TEXT NOT NULL,
    mismatches_json TEXT NOT NULL CHECK (json_valid(mismatches_json)),
    observed_at_utc TEXT NOT NULL
) STRICT;

CREATE INDEX automation_adoption_audit_account
    ON automation_adoption_audit_events(account_identity, event_sequence DESC);

CREATE INDEX automation_adoption_audit_session
    ON automation_adoption_audit_events(session_id, event_sequence DESC);

CREATE TRIGGER automation_adoption_audit_events_no_update
    BEFORE UPDATE ON automation_adoption_audit_events
BEGIN
    SELECT RAISE(ABORT, 'automation_adoption_audit_events is append-only');
END;

CREATE TRIGGER automation_adoption_audit_events_no_delete
    BEFORE DELETE ON automation_adoption_audit_events
BEGIN
    SELECT RAISE(ABORT, 'automation_adoption_audit_events is append-only');
END;
