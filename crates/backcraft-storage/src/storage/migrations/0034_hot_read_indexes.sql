CREATE INDEX candle_observations_completed_close
    ON candle_observations(market, interval, close_time_ms)
    WHERE completed = 1;

CREATE INDEX automation_intents_pending
    ON automation_intents(session_id, decision_time_utc, intent_id)
    WHERE state = 'PENDING';

CREATE INDEX automation_account_snapshot_sequence
    ON automation_account_snapshots(account_identity, snapshot_sequence);

CREATE INDEX automation_orders_session_state
    ON automation_orders(session_id, state);
