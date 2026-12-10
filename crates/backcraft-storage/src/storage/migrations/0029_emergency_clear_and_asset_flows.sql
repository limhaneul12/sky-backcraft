-- Three additive tables; no existing table or row changes.

-- One row per operator clear of the emergency latch, written in the same
-- transaction that clears the latch, leaves trading control PAUSED and turns
-- live order sending OFF.
CREATE TABLE trading_control_emergency_clears (
    request_id TEXT PRIMARY KEY CHECK (length(request_id) BETWEEN 1 AND 128),
    expected_sequence INTEGER NOT NULL CHECK (expected_sequence >= 0),
    resulting_sequence INTEGER NOT NULL CHECK (resulting_sequence > expected_sequence),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 512),
    approval_evidence TEXT NOT NULL CHECK (length(approval_evidence) BETWEEN 1 AND 128),
    live_order_sequence INTEGER NOT NULL CHECK (live_order_sequence >= 0),
    cleared_at_utc TEXT NOT NULL
) STRICT;

CREATE TRIGGER trading_control_emergency_clears_no_replace
    BEFORE INSERT ON trading_control_emergency_clears
    WHEN EXISTS (
        SELECT 1 FROM trading_control_emergency_clears WHERE request_id = NEW.request_id
    )
BEGIN
    SELECT RAISE(ABORT, 'trading_control_emergency_clears is append-only');
END;

CREATE TRIGGER trading_control_emergency_clears_no_update
    BEFORE UPDATE ON trading_control_emergency_clears
BEGIN
    SELECT RAISE(ABORT, 'trading_control_emergency_clears is append-only');
END;

CREATE TRIGGER trading_control_emergency_clears_no_delete
    BEFORE DELETE ON trading_control_emergency_clears
BEGIN
    SELECT RAISE(ABORT, 'trading_control_emergency_clears is append-only');
END;

-- Operator acknowledgement of an external non-KRW flow (a coin bought, sold or
-- moved outside the app) on a LIVE account. The quantity moves the user's own
-- baseline of the asset in the account ledger; value_krw (quantity at the
-- finalized mark the acknowledgement used) moves the activation loss
-- reference. A KRW part of the same acknowledgement stays in
-- automation_account_flow_acknowledgements under the same request id and
-- snapshot sequence.
CREATE TABLE automation_account_asset_flow_acknowledgements (
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 1 AND 128),
    currency TEXT NOT NULL CHECK (currency <> 'KRW' AND length(currency) BETWEEN 1 AND 32),
    account_identity TEXT NOT NULL
        REFERENCES automation_live_activation_references(account_identity) ON DELETE RESTRICT,
    session_id TEXT NOT NULL REFERENCES automation_sessions(session_id) ON DELETE RESTRICT,
    quantity TEXT NOT NULL CHECK (length(quantity) BETWEEN 1 AND 64),
    mark_price_krw TEXT NOT NULL CHECK (length(mark_price_krw) BETWEEN 1 AND 64),
    mark_observation_id TEXT NOT NULL,
    value_krw TEXT NOT NULL CHECK (length(value_krw) BETWEEN 1 AND 64),
    snapshot_sequence INTEGER NOT NULL
        REFERENCES automation_account_snapshots(snapshot_sequence) ON DELETE RESTRICT,
    control_sequence INTEGER NOT NULL CHECK (control_sequence >= 0),
    acknowledged_at_utc TEXT NOT NULL,
    PRIMARY KEY (request_id, currency),
    UNIQUE (snapshot_sequence, currency)
) STRICT;

CREATE INDEX automation_account_asset_flow_acknowledgements_account
    ON automation_account_asset_flow_acknowledgements(account_identity, snapshot_sequence);

CREATE TRIGGER automation_account_asset_flow_acknowledgements_no_replace
    BEFORE INSERT ON automation_account_asset_flow_acknowledgements
    WHEN EXISTS (
        SELECT 1 FROM automation_account_asset_flow_acknowledgements
        WHERE (request_id = NEW.request_id AND currency = NEW.currency)
           OR (snapshot_sequence = NEW.snapshot_sequence AND currency = NEW.currency)
    )
BEGIN
    SELECT RAISE(ABORT, 'automation_account_asset_flow_acknowledgements is append-only');
END;

CREATE TRIGGER automation_account_asset_flow_acknowledgements_no_update
    BEFORE UPDATE ON automation_account_asset_flow_acknowledgements
BEGIN
    SELECT RAISE(ABORT, 'automation_account_asset_flow_acknowledgements is append-only');
END;

CREATE TRIGGER automation_account_asset_flow_acknowledgements_no_delete
    BEFORE DELETE ON automation_account_asset_flow_acknowledgements
BEGIN
    SELECT RAISE(ABORT, 'automation_account_asset_flow_acknowledgements is append-only');
END;

-- Operator release of a STOPPED LIVE session's whole remaining position claim,
-- for coins the owner sold or moved outside the app. Nothing is sold and no
-- fill or price is recorded: the session's position becomes its net fills
-- minus the released quantity, and the coins still on the exchange become the
-- user's own once an account-flow acknowledgement explains the difference.
CREATE TABLE automation_position_releases (
    request_id TEXT PRIMARY KEY CHECK (length(request_id) BETWEEN 1 AND 128),
    session_id TEXT NOT NULL UNIQUE REFERENCES automation_sessions(session_id) ON DELETE RESTRICT,
    account_identity TEXT NOT NULL,
    market TEXT NOT NULL CHECK (length(market) BETWEEN 1 AND 32),
    quantity TEXT NOT NULL CHECK (length(quantity) BETWEEN 1 AND 64),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 512),
    approval_evidence TEXT NOT NULL CHECK (length(approval_evidence) BETWEEN 1 AND 128),
    released_at_utc TEXT NOT NULL
) STRICT;

CREATE INDEX automation_position_releases_account
    ON automation_position_releases(account_identity, market, released_at_utc);

CREATE TRIGGER automation_position_releases_no_replace
    BEFORE INSERT ON automation_position_releases
    WHEN EXISTS (
        SELECT 1 FROM automation_position_releases
        WHERE request_id = NEW.request_id OR session_id = NEW.session_id
    )
BEGIN
    SELECT RAISE(ABORT, 'automation_position_releases is append-only');
END;

CREATE TRIGGER automation_position_releases_no_update
    BEFORE UPDATE ON automation_position_releases
BEGIN
    SELECT RAISE(ABORT, 'automation_position_releases is append-only');
END;

CREATE TRIGGER automation_position_releases_no_delete
    BEFORE DELETE ON automation_position_releases
BEGIN
    SELECT RAISE(ABORT, 'automation_position_releases is append-only');
END;
