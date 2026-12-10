//! Pins the version and policy labels the engine writes into run records and
//! checkpoints. They are literals, so moving the code between crates cannot
//! change them; this test makes any edit to them deliberate.

use super::{
    EPISODE_SAMPLING, EXECUTION_POLICY_VERSION, PASSIVE_LIMIT_POLICY_VERSION,
    PASSIVE_POLICY_VERSION, PROTECTION_POLICY_VERSION, STRATEGY_VERSION,
};
use crate::quality::MAINTENANCE_EVIDENCE_VERSION;
use backcraft_contracts::{ENGINE_VERSION, INDICATOR_VERSION, POLICY_SCHEMA_VERSION};

#[test]
fn persisted_engine_labels_are_pinned() {
    assert_eq!(ENGINE_VERSION, "backcraft-engine-v3-policy-state");
    assert_eq!(INDICATOR_VERSION, "ema-sma-seed-rsi-wilder-sample-vol-v1");
    assert_eq!(POLICY_SCHEMA_VERSION, "1.0");
    assert_eq!(STRATEGY_VERSION, "spot-lab-strategy-v1");
    assert_eq!(
        EXECUTION_POLICY_VERSION,
        "next-bar-open-v2-decision-mark-fixed-base-quantity"
    );
    assert_eq!(
        PASSIVE_POLICY_VERSION,
        "passive-buy-v1-strict-penetration-partial-once-ttl1"
    );
    assert_eq!(
        PASSIVE_LIMIT_POLICY_VERSION,
        "passive-limit-v1-strict-penetration-partial-once-ttl1"
    );
    assert_eq!(PROTECTION_POLICY_VERSION, "position-protection-oco-v1");
    assert_eq!(
        EPISODE_SAMPLING,
        "EXECUTION_CLOSE_AND_AFTER_FILL_NET_PNL_V1"
    );
    assert_eq!(MAINTENANCE_EVIDENCE_VERSION, "upbit-maintenance-2026-v1");
}
