//! Fixtures shared by the policy-engine tests and by the research tests that
//! drive policies through plan admission.

use super::*;
use crate::contracts::{
    AssetQuantity, ContentHash, FrozenPolicyRevision, MarketId, PolicyDefinition, PolicyId,
    PolicyOrigin, PolicyProgram, PolicyRevisionId, PolicyRevisionRef, StrategyKind,
};

pub(crate) fn constant(value: f64) -> NumericExpr {
    NumericExpr::Constant { value }
}

pub(crate) fn definition(program: RulesProgram) -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "fixture".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules { program },
    }
}

pub(crate) fn market() -> MarketId {
    MarketId::parse_upbit("KRW-BTC").expect("market")
}

pub(crate) fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
}

pub(crate) fn frozen_revision(definition: PolicyDefinition, seed: &str) -> FrozenPolicyRevision {
    let digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(format!("policy-{seed}")).expect("policy id"),
            revision_id: PolicyRevisionId::new(format!("revision-{seed}")).expect("revision id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub(crate) fn revision_for(program: RulesProgram, seed: &str) -> FrozenPolicyRevision {
    frozen_revision(definition(program), seed)
}

pub(crate) fn cash() -> PositionView {
    PositionView::cash().expect("cash position view")
}

pub(crate) fn long(at: UtcTimestamp) -> PositionView {
    PositionView::basic(
        AssetQuantity::new(Decimal::ONE).expect("qty"),
        Weight::new(Decimal::ONE).expect("weight"),
        Some(at),
        Some(1),
    )
}
