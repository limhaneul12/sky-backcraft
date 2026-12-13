-- Provider timestamps can tie. Persist the order of receipt at the only
-- writer so VACUUM and later imports cannot change a cost-basis tie break.
-- The trade UUID remains the deduplication key. It is never a clock.
CREATE TABLE automation_fills_v31 (
    trade_uuid TEXT NOT NULL UNIQUE,
    client_identifier TEXT NOT NULL REFERENCES automation_orders(client_identifier),
    session_id TEXT NOT NULL REFERENCES automation_sessions(session_id),
    market TEXT NOT NULL,
    side TEXT NOT NULL CHECK (side IN ('BID', 'ASK')),
    price_krw TEXT NOT NULL,
    volume TEXT NOT NULL,
    funds_krw TEXT NOT NULL,
    trade_time_utc TEXT NOT NULL,
    source_digest TEXT NOT NULL,
    created_at_utc TEXT NOT NULL,
    receipt_sequence INTEGER PRIMARY KEY AUTOINCREMENT CHECK (receipt_sequence > 0),
    receipt_order_inferred INTEGER NOT NULL DEFAULT 0 CHECK (receipt_order_inferred IN (0, 1))
) STRICT;

-- Preserve the old account fold's receipt order. The historical rowid is
-- useful but cannot prove the actual relative arrival of tied receipts.
INSERT INTO automation_fills_v31 (
    trade_uuid, client_identifier, session_id, market, side, price_krw, volume,
    funds_krw, trade_time_utc, source_digest, created_at_utc,
    receipt_sequence, receipt_order_inferred
)
SELECT f.trade_uuid, f.client_identifier, f.session_id, f.market, f.side,
       f.price_krw, f.volume, f.funds_krw, f.trade_time_utc, f.source_digest,
       f.created_at_utc,
       ROW_NUMBER() OVER (ORDER BY f.created_at_utc, f.rowid),
       COUNT(*) OVER (
           PARTITION BY o.account_identity, f.market, f.trade_time_utc, f.created_at_utc
       ) > 1
FROM automation_fills AS f
LEFT JOIN automation_orders AS o ON o.client_identifier = f.client_identifier;

DROP TABLE automation_fills;
ALTER TABLE automation_fills_v31 RENAME TO automation_fills;
CREATE INDEX automation_fills_session_order
    ON automation_fills(session_id, client_identifier, trade_time_utc, receipt_sequence);
CREATE INDEX automation_fills_session_time
    ON automation_fills(session_id, trade_time_utc, receipt_sequence);
CREATE TRIGGER automation_fills_receipt_immutable
BEFORE UPDATE ON automation_fills
WHEN NEW.receipt_sequence != OLD.receipt_sequence
  OR NEW.receipt_order_inferred != OLD.receipt_order_inferred
BEGIN
    SELECT RAISE(ABORT, 'fill receipt order is immutable');
END;
