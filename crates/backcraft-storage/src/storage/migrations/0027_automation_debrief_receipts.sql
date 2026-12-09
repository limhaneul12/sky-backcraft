CREATE TABLE automation_debrief_receipts (
    account_identity TEXT NOT NULL,
    source_mode TEXT NOT NULL CHECK (source_mode IN ('MOCK', 'LIVE')),
    kst_date TEXT NOT NULL,
    logical_key TEXT NOT NULL,
    source_digest TEXT NOT NULL,
    observed_at_utc TEXT NOT NULL,
    receipt_json TEXT NOT NULL CHECK (json_valid(receipt_json)),
    PRIMARY KEY (account_identity, source_mode, kst_date, source_digest)
) STRICT;

CREATE INDEX automation_debrief_receipt_latest
    ON automation_debrief_receipts(account_identity, source_mode, kst_date DESC, observed_at_utc DESC);

CREATE INDEX automation_account_snapshot_observed
    ON automation_account_snapshots(account_identity, source_mode, observed_at_utc DESC, snapshot_sequence DESC);
