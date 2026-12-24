//! Durable strategy automation commands, identities, and read projections.
//!
//! Automation is an execution lifecycle over one frozen policy revision. It is
//! distinct from historical replay and persistent simulated-paper sessions.

use super::{
    AssetQuantity, CandleInterval, ContentHash, LabError, MarketId, ObservationId,
    PolicyRevisionRef, PriceKrw, QuoteAmount, RequestId, SignedAmount, UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// A client identifier that Upbit accepts for durable order readback.
///
/// Values are account-wide and must never be reused. Only the storage owner
/// allocates identifiers for accepted automation intents.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct AutomationOrderIdentifier(String);

impl AutomationOrderIdentifier {
    /// Validate an exchange identifier.
    ///
    /// # Errors
    /// Rejects empty, oversized, or unsafe identifiers.
    pub fn new(value: impl Into<String>) -> Result<Self, LabError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(LabError::InvalidConfig(
                "automation order identifier must contain 1..64 ASCII letters, digits, hyphens or underscores".into(),
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn from_intent(intent_id: &AutomationIntentId) -> Self {
        let digest = ContentHash::of_bytes(intent_id.as_str().as_bytes());
        // `auto-` plus 59 hexadecimal characters is stable, safe, and <=64.
        Self(format!("auto-{}", &digest.as_str()[..59]))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AutomationOrderIdentifier {
    type Error = LabError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<AutomationOrderIdentifier> for String {
    fn from(value: AutomationOrderIdentifier) -> Self {
        value.0
    }
}

impl fmt::Display for AutomationOrderIdentifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

macro_rules! automation_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(try_from = "String", into = "String")]
        #[schemars(with = "String")]
        pub struct $name(String);

        impl $name {
            /// Construct a bounded opaque automation identity.
            /// # Errors
            /// Rejects empty, oversized, or unsafe identities.
            pub fn new(value: impl Into<String>) -> Result<Self, LabError> {
                let value = value.into();
                if value.is_empty()
                    || value.len() > 96
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
                {
                    return Err(LabError::InvalidConfig(
                        concat!(
                            stringify!($name),
                            " must contain 1..96 ASCII letters, digits, hyphens or underscores"
                        )
                        .into(),
                    ));
                }
                Ok(Self(value))
            }

            #[must_use]
            pub fn from_seed(seed: &str) -> Self {
                Self(format!(
                    "{}-{}",
                    $prefix,
                    ContentHash::of_bytes(seed.as_bytes())
                ))
            }

            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = LabError;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}
pub(crate) use automation_id;

automation_id!(AutomationSessionId, "automation");
automation_id!(AutomationIntentId, "intent");
automation_id!(AutomationBaselineId, "baseline");

/// Provenance of an account daily starting baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationBaselineSource {
    OperatorAttested,
    ExchangeObservedDayStart,
    PriorDayVerifiedLedgerRollover,
    DurableMockVenueSeed,
}

/// Verification status of an account daily starting baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationBaselineVerificationState {
    Verified,
    BlockedInsufficientEvidence,
}

/// Valuation basis for a single currency in a daily starting baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAssetValuationBasis {
    QuoteCurrencyParity,
    ZeroBalance,
    FinalizedCandleClose,
    OperatorAttestedPrice,
}

/// Per-asset entry submitted in an account daily starting baseline request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationBaselineAssetInput {
    pub currency: String,
    pub free: AssetQuantity,
    pub locked: AssetQuantity,
    pub valuation_basis: AutomationAssetValuationBasis,
    #[serde(default)]
    pub mark_price_krw: Option<PriceKrw>,
}

impl AutomationBaselineAssetInput {
    /// Validate currency symbol, non-negative quantities, and valuation basis compatibility.
    ///
    /// # Errors
    /// Rejects malformed currency codes or incompatible valuation basis and mark price fields.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.currency.len() < 2
            || self.currency.len() > 16
            || !self
                .currency
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return Err(LabError::InvalidConfig(format!(
                "invalid baseline asset currency '{}'",
                self.currency
            )));
        }
        let total = self
            .free
            .get()
            .checked_add(self.locked.get())
            .ok_or_else(|| {
                LabError::InvalidConfig("baseline asset free + locked overflows Decimal".into())
            })?;
        if self.currency == "KRW" {
            if self.valuation_basis != AutomationAssetValuationBasis::QuoteCurrencyParity {
                return Err(LabError::InvalidConfig(
                    "KRW baseline asset must use QUOTE_CURRENCY_PARITY valuation_basis".into(),
                ));
            }
            if let Some(mark) = self.mark_price_krw
                && mark.get() != rust_decimal::Decimal::ONE
            {
                return Err(LabError::InvalidConfig(
                    "KRW baseline asset mark_price_krw must be omitted or equal to 1".into(),
                ));
            }
        } else {
            if self.valuation_basis == AutomationAssetValuationBasis::QuoteCurrencyParity {
                return Err(LabError::InvalidConfig(format!(
                    "non-KRW asset {} cannot use QUOTE_CURRENCY_PARITY",
                    self.currency
                )));
            }
            if total == rust_decimal::Decimal::ZERO {
                if self.valuation_basis == AutomationAssetValuationBasis::OperatorAttestedPrice
                    && self.mark_price_krw.is_none()
                {
                    return Err(LabError::InvalidConfig(format!(
                        "zero-balance asset {} with OPERATOR_ATTESTED_PRICE requires mark_price_krw",
                        self.currency
                    )));
                }
            } else {
                match self.valuation_basis {
                    AutomationAssetValuationBasis::ZeroBalance => {
                        return Err(LabError::InvalidConfig(format!(
                            "non-zero asset {} cannot use ZERO_BALANCE valuation_basis",
                            self.currency
                        )));
                    }
                    AutomationAssetValuationBasis::OperatorAttestedPrice => {
                        if self.mark_price_krw.is_none() {
                            return Err(LabError::InvalidConfig(format!(
                                "non-zero asset {} with OPERATOR_ATTESTED_PRICE requires mark_price_krw",
                                self.currency
                            )));
                        }
                    }
                    AutomationAssetValuationBasis::FinalizedCandleClose
                    | AutomationAssetValuationBasis::QuoteCurrencyParity => {}
                }
            }
        }
        Ok(())
    }
}

/// Operator or recovery input for an account daily starting baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountDayBaselineInput {
    pub account_identity: String,
    pub day_utc: String,
    pub reference_time_utc: UtcTimestamp,
    pub source: AutomationBaselineSource,
    pub assets: Vec<AutomationBaselineAssetInput>,
    #[serde(default)]
    pub operator_note: Option<String>,
}

impl AutomationAccountDayBaselineInput {
    /// Validate canonical date format, timestamp date alignment, and asset list uniqueness.
    ///
    /// # Errors
    /// Rejects empty, duplicate, or date-mismatched baseline inputs before DB mutations.
    pub fn validate(&self) -> Result<(), LabError> {
        if self.account_identity.is_empty() || self.account_identity.len() > 128 {
            return Err(LabError::InvalidConfig(
                "baseline account_identity must be non-empty".into(),
            ));
        }
        let _ = parse_day_start_utc(&self.day_utc)?;
        let reference_day = self.reference_time_utc.0.format("%Y-%m-%d").to_string();
        if reference_day != self.day_utc {
            return Err(LabError::InvalidConfig(format!(
                "baseline reference_time_utc ({}) does not belong to day_utc ({})",
                self.reference_time_utc.to_rfc3339(),
                self.day_utc
            )));
        }
        if self.assets.is_empty() || self.assets.len() > 64 {
            return Err(LabError::InvalidConfig(
                "baseline assets must contain 1..=64 currency entries".into(),
            ));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut has_krw = false;
        for asset in &self.assets {
            asset.validate()?;
            if !seen.insert(asset.currency.as_str()) {
                return Err(LabError::InvalidConfig(format!(
                    "duplicate currency '{}' in baseline input",
                    asset.currency
                )));
            }
            if asset.currency == "KRW" {
                has_krw = true;
            }
        }
        if !has_krw {
            return Err(LabError::InvalidConfig(
                "baseline assets must explicitly include KRW quote currency".into(),
            ));
        }
        if let Some(note) = &self.operator_note
            && note.len() > 512
        {
            return Err(LabError::InvalidConfig(
                "baseline operator_note must not exceed 512 bytes".into(),
            ));
        }
        Ok(())
    }
}

/// Evaluated per-asset entry persisted in an account daily starting baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationBaselineAssetEntry {
    pub currency: String,
    pub free: AssetQuantity,
    pub locked: AssetQuantity,
    pub total: AssetQuantity,
    pub valuation_basis: AutomationAssetValuationBasis,
    pub mark_price_krw: Option<PriceKrw>,
    pub valuation_krw: Option<QuoteAmount>,
    pub candle_observation_id: Option<ObservationId>,
    pub candle_content_digest: Option<ContentHash>,
}

/// Exchange-proven evidence paired against an account daily starting baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationBaselineExchangeEvidence {
    pub snapshot_sequence: Option<u64>,
    pub snapshot_observed_at_utc: Option<UtcTimestamp>,
    pub snapshot_received_at_utc: Option<UtcTimestamp>,
    pub snapshot_balances_digest: Option<ContentHash>,
    pub prior_day_baseline_digest: Option<ContentHash>,
}

/// Durable read projection for an account daily starting baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountDayBaselineView {
    pub baseline_id: AutomationBaselineId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub day_utc: String,
    pub reference_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub source: AutomationBaselineSource,
    pub verification_state: AutomationBaselineVerificationState,
    pub sufficient_for_risk_admission: bool,
    pub total_equity_krw: Option<QuoteAmount>,
    pub assets: Vec<AutomationBaselineAssetEntry>,
    pub exchange_evidence: Option<AutomationBaselineExchangeEvidence>,
    pub block_reasons: Vec<String>,
    pub baseline_digest: ContentHash,
    pub request_id: Option<RequestId>,
    pub operator_note: Option<String>,
}

/// Explicit aggregate readback for the `LEGACY_LOCAL_MOCK_LEDGER` compatibility scope.
/// This carries no per-asset valuation proof, and `recorded_at_utc` is the local SQLite
/// record time rather than provider or exchange as-of evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationLegacyMockBaselineView {
    pub account_identity: String,
    pub day_utc: String,
    pub baseline_equity_krw: QuoteAmount,
    pub balances_digest: ContentHash,
    pub recorded_at_utc: UtcTimestamp,
}

/// Readback response for the `baseline` session query action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountDayBaselineStatus {
    pub session_id: AutomationSessionId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub day_utc: String,
    pub admission_blocked: bool,
    pub block_reasons: Vec<String>,
    pub baseline: Option<AutomationAccountDayBaselineView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_mock_baseline: Option<AutomationLegacyMockBaselineView>,
}

/// Buy/sell direction before conversion to Upbit's `bid` / `ask` wire values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationSide {
    Bid,
    Ask,
}

/// Exact order shape accepted by the Upbit venue adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum AutomationOrderKind {
    Limit {
        volume: AssetQuantity,
        price: PriceKrw,
    },
    MarketBuy {
        budget: QuoteAmount,
    },
    MarketSell {
        volume: AssetQuantity,
    },
}

/// Durable order request passed to the venue boundary after intent admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationOrderRequest {
    pub client_identifier: AutomationOrderIdentifier,
    pub market: MarketId,
    pub side: AutomationSide,
    pub order: AutomationOrderKind,
}

impl AutomationOrderRequest {
    /// Validate side/order compatibility and strictly positive economics.
    /// # Errors
    /// Rejects malformed request combinations before any venue effect.
    pub fn validate(&self) -> Result<(), LabError> {
        let valid = match (&self.side, &self.order) {
            (
                AutomationSide::Bid | AutomationSide::Ask,
                AutomationOrderKind::Limit { volume, price },
            ) => {
                volume.get() > rust_decimal::Decimal::ZERO
                    && price.get() > rust_decimal::Decimal::ZERO
            }
            (AutomationSide::Bid, AutomationOrderKind::MarketBuy { budget }) => {
                budget.get() > rust_decimal::Decimal::ZERO
            }
            (AutomationSide::Ask, AutomationOrderKind::MarketSell { volume }) => {
                volume.get() > rust_decimal::Decimal::ZERO
            }
            (AutomationSide::Bid, AutomationOrderKind::MarketSell { .. })
            | (AutomationSide::Ask, AutomationOrderKind::MarketBuy { .. }) => false,
        };
        if valid {
            Ok(())
        } else {
            Err(LabError::InvalidConfig(
                "automation order side and positive order amounts do not agree".into(),
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationSessionMode {
    Mock,
    Live,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationSessionState {
    Running,
    Paused,
    Stopped,
    NeedsReconciliation,
    BlockedApproval,
    Faulted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAction {
    Start,
    Pause,
    Resume,
    Stop,
    CancelOrder,
    RecordBaseline,
    AcknowledgeAccountFlow,
    SetWindow,
    TacticalOrder,
}

/// Literal operator confirmation required by `acknowledge_account_flow`.
pub const ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION: &str =
    "ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationCommandOutcome {
    Applied,
    Replayed,
    NoOp,
    Pending,
    Denied,
}

/// Durable session lifecycle commands with request idempotency and sequence CAS.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationSessionWrite {
    Start {
        request_id: RequestId,
        policy_ref: PolicyRevisionRef,
        market: MarketId,
        decision_interval: CandleInterval,
        mode: AutomationSessionMode,
        risk: AutomationRiskPolicy,
        /// Decisions on candles closing before this instant hold (UTC).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_from: Option<UtcTimestamp>,
        /// Decisions on candles closing at or after this instant hold; once
        /// past it a session with no position and no open order stops.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_until: Option<UtcTimestamp>,
        /// Optional frozen strategy adoption approval verified before session creation.
        /// Required for `LIVE` starts when account enforcement is `ENFORCE_LIVE_APPROVAL`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<crate::AutomationApprovalId>,
    },
    Pause {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
    },
    Resume {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
    },
    Stop {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
    },
    CancelOrder {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        client_identifier: AutomationOrderIdentifier,
    },
    RecordBaseline {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        baseline: AutomationAccountDayBaselineInput,
    },
    /// Explain the currently observed external flow (deposit is positive,
    /// withdrawal negative) on the session's LIVE account: KRW cash and, named
    /// in `expected_asset_deltas`, coins bought, sold or moved outside the app.
    /// The backend reads the account fresh; every named difference must equal
    /// the computed unexplained difference exactly (`expected_delta_krw` is 0
    /// when only coins differ). Every RUNNING LIVE session on the account and
    /// every session fenced for this flow becomes PAUSED with no reason, never
    /// RUNNING; an explicit `resume` is required. A STOPPED acting session
    /// (accepted only while no LIVE session on the account is RUNNING, PAUSED
    /// or `NEEDS_RECONCILIATION`) stays STOPPED.
    AcknowledgeAccountFlow {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        expected_delta_krw: SignedAmount,
        /// Must be `ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW`.
        confirmation: String,
        /// Every differing non-KRW currency with its exact difference, as the
        /// preview's `asset_deltas` shows it. Empty acknowledges KRW only.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        expected_asset_deltas: Vec<AutomationAccountAssetDelta>,
    },
    /// Replace both bounds of a non-terminal session's active window; an
    /// omitted bound is open. It starts or resumes nothing.
    SetWindow {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_from: Option<UtcTimestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        active_until: Option<UtcTimestamp>,
    },
    /// Place an AI-directed tactical order on a RUNNING LIVE session through
    /// every durable capital-allocation, liquidity-guard, risk-limit, and
    /// position-protection rail. `Bid` requires positive `quote_amount_krw`
    /// only. `Ask` requires positive `volume` XOR positive `sell_fraction`
    /// (`<= 1`), strictly capped to this session's own releasable quantity.
    TacticalOrder {
        request_id: RequestId,
        session_id: AutomationSessionId,
        expected_sequence: u64,
        side: AutomationSide,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quote_amount_krw: Option<QuoteAmount>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        volume: Option<AssetQuantity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sell_fraction: Option<crate::Weight>,
        /// Concise auditable rationale persisted on the decision record (1..=280 chars).
        rationale: String,
    },
}

/// Strategy decisions act only on candles closing in `[from, until)`; an
/// absent bound is open.
#[must_use]
pub fn inside_active_window(
    from: Option<UtcTimestamp>,
    until: Option<UtcTimestamp>,
    close: UtcTimestamp,
) -> bool {
    from.is_none_or(|from| from <= close) && until.is_none_or(|until| close < until)
}

/// # Errors
/// Rejects a window on a session without `hard_stop_loss_bps` (past the
/// window only the stop-loss can exit), a bound with a fraction of a second
/// (stored at whole seconds), `from >= until`, and an `until` that is not
/// after `now`.
pub fn validate_active_window(
    from: Option<UtcTimestamp>,
    until: Option<UtcTimestamp>,
    hard_stop_loss_bps: Option<u32>,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    if (from.is_some() || until.is_some()) && hard_stop_loss_bps.is_none() {
        return Err(LabError::InvalidConfig(
            "an active window requires risk hard_stop_loss_bps".into(),
        ));
    }
    if [from, until]
        .into_iter()
        .flatten()
        .any(|bound| bound.0.timestamp_subsec_nanos() != 0)
    {
        return Err(LabError::InvalidConfig(
            "active_from and active_until must be whole seconds".into(),
        ));
    }
    if let Some(until) = until {
        if until <= now {
            return Err(LabError::InvalidConfig(
                "active_until must be in the future".into(),
            ));
        }
        if from.is_some_and(|from| from >= until) {
            return Err(LabError::InvalidConfig(
                "active_from must be before active_until".into(),
            ));
        }
    }
    Ok(())
}

impl AutomationSessionWrite {
    /// An acknowledgement with any outflow: a KRW withdrawal or a coin that
    /// left the account. Each lowers the activation loss reference, so only
    /// the desktop operator may acknowledge one, never a remote grant.
    #[must_use]
    pub fn acknowledges_an_outflow(&self) -> bool {
        match self {
            Self::AcknowledgeAccountFlow {
                expected_delta_krw,
                expected_asset_deltas,
                ..
            } => {
                // `< 0`, not the sign bit: "-0" is no outflow.
                expected_delta_krw.get() < rust_decimal::Decimal::ZERO
                    || expected_asset_deltas
                        .iter()
                        .any(|asset| asset.delta.get() < rust_decimal::Decimal::ZERO)
            }
            _ => false,
        }
    }

    /// Fail-closed validation for `TacticalOrder` payloads before any durable
    /// admission or venue read.
    ///
    /// # Errors
    /// Rejects empty/oversized rationales or side/sizing field mismatches.
    pub fn validate_tactical_order(&self) -> Result<(), LabError> {
        let Self::TacticalOrder {
            side,
            quote_amount_krw,
            volume,
            sell_fraction,
            rationale,
            ..
        } = self
        else {
            return Ok(());
        };
        let trimmed = rationale.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 280 {
            return Err(LabError::InvalidConfig(
                "tactical_order rationale must contain 1..=280 non-whitespace characters".into(),
            ));
        }
        match side {
            AutomationSide::Bid => {
                if !quote_amount_krw
                    .is_some_and(|amount| amount.get() > rust_decimal::Decimal::ZERO)
                    || volume.is_some()
                    || sell_fraction.is_some()
                {
                    return Err(LabError::InvalidConfig(
                        "tactical_order BID requires positive quote_amount_krw and must omit volume and sell_fraction".into(),
                    ));
                }
            }
            AutomationSide::Ask => {
                if quote_amount_krw.is_some() {
                    return Err(LabError::InvalidConfig(
                        "tactical_order ASK must omit quote_amount_krw".into(),
                    ));
                }
                match (volume, sell_fraction) {
                    (Some(qty), None) if qty.get() > rust_decimal::Decimal::ZERO => {}
                    (None, Some(fraction))
                        if fraction.get() > rust_decimal::Decimal::ZERO
                            && fraction.get() <= rust_decimal::Decimal::ONE => {}
                    _ => {
                        return Err(LabError::InvalidConfig(
                            "tactical_order ASK requires positive volume XOR positive sell_fraction (<= 1)".into(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Shared account risk bounds frozen into every automation session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationRiskPolicy {
    pub max_order_notional_krw: QuoteAmount,
    pub max_daily_notional_krw: QuoteAmount,
    pub max_asset_exposure_krw: QuoteAmount,
    pub max_daily_loss_krw: QuoteAmount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_loss_limit_krw: Option<QuoteAmount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hard_stop_loss_bps: Option<u32>,
    /// Optional trailing stop distance in basis points (`1..=5_000`) below the
    /// highest price observed since episode entry. Ratchets upward only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing_stop_bps: Option<u32>,
    /// Optional profit threshold in basis points (`1..=5_000`) above entry
    /// reference price that arms a breakeven stop floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakeven_trigger_bps: Option<u32>,
    /// Optional offset in basis points (`0..breakeven_trigger_bps`) above entry
    /// reference price for the armed breakeven floor (defaults to `0` when
    /// omitted and `breakeven_trigger_bps` is set). Requires `breakeven_trigger_bps`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakeven_offset_bps: Option<u32>,
    /// Decision bars after a hard-stop exit during which no entry is made, at
    /// most 1440; absent or 0: no cooldown. Requires `hard_stop_loss_bps`. A
    /// session counts from the bar after its stop decision, one bar longer
    /// than a backtest with the same count, and bars missed while paused or
    /// during a feed outage do not count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reentry_cooldown_bars: Option<u32>,
    pub max_open_orders: u32,
    pub max_orders_per_interval: u32,
    pub max_balance_age_seconds: u32,
    pub max_feed_age_seconds: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_spread_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_estimated_slippage_bps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_orderbook_age_seconds: Option<u32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub block_warning_market_entries: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde's skip_serializing_if predicate requires a borrowed argument"
)]
const fn is_false(value: &bool) -> bool {
    !*value
}

impl AutomationRiskPolicy {
    /// Whether any position protection stop (hard, trailing, or breakeven) is configured.
    #[must_use]
    pub const fn has_position_protection(&self) -> bool {
        self.hard_stop_loss_bps.is_some()
            || self.trailing_stop_bps.is_some()
            || self.breakeven_trigger_bps.is_some()
    }

    /// Extract the optional orderbook liquidity guard configured on this risk policy.
    #[must_use]
    pub const fn orderbook_liquidity_guard(&self) -> crate::OrderbookLiquidityGuard {
        crate::OrderbookLiquidityGuard {
            max_spread_bps: self.max_spread_bps,
            max_estimated_slippage_bps: self.max_estimated_slippage_bps,
            max_orderbook_age_seconds: self.max_orderbook_age_seconds,
        }
    }

    /// Reject zero, negative, or impractically large limits at the public boundary.
    /// # Errors
    /// Returns a typed configuration error for limits the runtime cannot enforce.
    pub fn validate(&self) -> Result<(), LabError> {
        crate::validate_reentry_cooldown(self.reentry_cooldown_bars, self.hard_stop_loss_bps)?;
        self.orderbook_liquidity_guard().validate()?;
        if self
            .trailing_stop_bps
            .is_some_and(|bps| !(1..=5_000).contains(&bps))
        {
            return Err(LabError::InvalidConfig(
                "trailing_stop_bps must be within 1..=5000".into(),
            ));
        }
        if self
            .breakeven_trigger_bps
            .is_some_and(|bps| !(1..=5_000).contains(&bps))
        {
            return Err(LabError::InvalidConfig(
                "breakeven_trigger_bps must be within 1..=5000".into(),
            ));
        }
        if let Some(offset) = self.breakeven_offset_bps {
            let Some(trigger) = self.breakeven_trigger_bps else {
                return Err(LabError::InvalidConfig(
                    "breakeven_offset_bps requires breakeven_trigger_bps".into(),
                ));
            };
            if offset >= trigger {
                return Err(LabError::InvalidConfig(
                    "breakeven_offset_bps must be strictly less than breakeven_trigger_bps".into(),
                ));
            }
        }
        let monetary = [
            self.max_order_notional_krw.get(),
            self.max_daily_notional_krw.get(),
            self.max_asset_exposure_krw.get(),
            self.max_daily_loss_krw.get(),
        ];
        if monetary
            .iter()
            .any(|value| *value <= rust_decimal::Decimal::ZERO)
            || self
                .activation_loss_limit_krw
                .is_some_and(|value| value.get() <= rust_decimal::Decimal::ZERO)
            || self
                .hard_stop_loss_bps
                .is_some_and(|bps| !(1..=10_000).contains(&bps))
            || self.max_order_notional_krw > self.max_daily_notional_krw
            || self.max_open_orders == 0
            || self.max_open_orders > 100
            || self.max_orders_per_interval == 0
            || self.max_orders_per_interval > 10
            || self.max_balance_age_seconds == 0
            || self.max_balance_age_seconds > 3_600
            || self.max_feed_age_seconds == 0
            || self.max_feed_age_seconds > 86_400
        {
            return Err(LabError::InvalidConfig(
                "automation risk limits are outside their supported positive bounds".into(),
            ));
        }
        Ok(())
    }

    /// Validate mode-specific risk choices without changing UTC-day defaults.
    /// # Errors
    /// Rejects an activation-observed reference limit on MOCK sessions.
    pub fn validate_for_mode(&self, mode: AutomationSessionMode) -> Result<(), LabError> {
        self.validate()?;
        if self.activation_loss_limit_krw.is_some() && mode == AutomationSessionMode::Mock {
            return Err(LabError::InvalidConfig(
                "activation_loss_limit_krw is supported only for LIVE sessions".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationSessionQuery {
    List {
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    Get {
        session_id: AutomationSessionId,
    },
    Request {
        request_id: RequestId,
    },
    Events {
        session_id: AutomationSessionId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
        /// Return the last `limit` events (oldest first) instead of the first page.
        #[serde(default)]
        tail: bool,
    },
    Ledger {
        session_id: AutomationSessionId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    Baseline {
        session_id: AutomationSessionId,
        #[serde(default)]
        day_utc: Option<String>,
    },
    Decisions {
        session_id: AutomationSessionId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    Decision {
        session_id: AutomationSessionId,
        intent_id: AutomationIntentId,
    },
    Performance {
        session_id: AutomationSessionId,
    },
    /// Individual `0 -> >0 -> 0` strategy trade episodes, causal MFE/MAE, and strategy statistics.
    TradeEpisodes {
        session_id: AutomationSessionId,
    },
    /// Bounded period ledger and decision review pinned to a monotonic ledger version.
    ///
    /// Supports long-running sessions exceeding whole-session review caps by streaming
    /// carried-forward checkpoints and paginating decisions/fills within `[start, end)`.
    PeriodReview {
        session_id: AutomationSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kst_date: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        period_start_utc: Option<UtcTimestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        period_end_utc: Option<UtcTimestamp>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ledger_version: Option<crate::AutomationReviewLedgerVersion>,
        #[serde(default)]
        offset: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
    },
    Dashboard {
        session_id: AutomationSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kst_date: Option<String>,
    },
    /// Account-level composite KST `[00:00, next 00:00)` daily settlement across all sessions
    /// of `(account_identity, mode)` with independent 4-way equity decomposition and receipt verification.
    DailySettlement {
        account_identity: String,
        mode: AutomationSessionMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kst_date: Option<String>,
    },
    ExportManifest {
        session_id: AutomationSessionId,
    },
    ExportRead {
        session_id: AutomationSessionId,
        file: crate::AutomationReviewFile,
        offset: u64,
        expected_sha256: ContentHash,
        expected_snapshot_digest: ContentHash,
    },
    /// Observe-first field-by-field comparison of a session against its bound
    /// approval or an explicit candidate `approval_id`, without mutating state.
    ApprovalCheck {
        session_id: AutomationSessionId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<crate::AutomationApprovalId>,
    },
    /// Inspect one registered strategy adoption approval by id.
    ApprovalGet {
        approval_id: crate::AutomationApprovalId,
    },
    /// List registered strategy adoption approvals with optional account/mode filters.
    Approvals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_identity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<AutomationSessionMode>,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    /// Read the durable adoption enforcement policy (`OBSERVE_LEGACY` vs `ENFORCE_LIVE_APPROVAL`)
    /// for one `(account_identity, mode)`.
    AdoptionPolicy {
        account_identity: String,
        mode: AutomationSessionMode,
    },
    /// Read append-only adoption gate audit records (refusals, bindings, policy updates, expiry blocks).
    AdoptionAudit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_identity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<AutomationSessionId>,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    /// List rejected `register_approval` requests awaiting owner confirmation
    /// in the native desktop app (`DESKTOP_APPROVAL_REQUIRED`), newest first.
    RejectedAdoptionRequests {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_identity: Option<String>,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    /// Reconcile the account-wide shared capital cap, active strategy allocations,
    /// manual holdings, external flows, unresolved orders, and held funds in one read.
    AccountCapitalCap {
        account_identity: String,
        mode: AutomationSessionMode,
    },
    /// Inspect one session's strategy capital allocation and 5-way segregation status.
    /// Legacy sessions without an allocation record return `capital_allocation: None`
    /// with `unattributed_legacy_session: true` (never guessed/backfilled).
    SessionCapital {
        session_id: AutomationSessionId,
    },
    /// List durable strategy capital allocations with optional account/mode filters.
    CapitalAllocations {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_identity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<AutomationSessionMode>,
        #[serde(default)]
        include_recalled: bool,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
    /// List append-only capital allocation and recall ledger events (newest first).
    CapitalEvents {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_identity: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allocation_id: Option<crate::AutomationCapitalAllocationId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<AutomationSessionId>,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::default_page_limit")]
        limit: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionRequestReadback {
    pub request_id: RequestId,
    pub state: AutomationRequestReadbackState,
    pub response: Option<AutomationSessionCommandResponse>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationRequestReadbackState {
    Pending,
    Applied,
    Rejected,
    NotRecorded,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionReceipt {
    pub request_id: RequestId,
    pub action: AutomationAction,
    pub outcome: AutomationCommandOutcome,
    pub sequence: u64,
    pub observed_at_utc: UtcTimestamp,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionView {
    pub session_id: AutomationSessionId,
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub state: AutomationSessionState,
    pub sequence: u64,
    pub policy_ref: PolicyRevisionRef,
    pub market: MarketId,
    pub decision_interval: CandleInterval,
    pub risk: AutomationRiskPolicy,
    pub created_at_utc: UtcTimestamp,
    pub updated_at_utc: UtcTimestamp,
    pub last_finalized_candle_at: Option<UtcTimestamp>,
    pub last_balance_observed_at: Option<UtcTimestamp>,
    pub unresolved_order_count: u32,
    pub fill_count: u64,
    pub recovery_reason: Option<String>,
    pub account_risk: Option<AutomationAccountRiskProjection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection: Option<PositionProtectionState>,
    /// LIVE only: the session's own net fills minus its releases (0 when it
    /// holds none), the exact `expected_quantity` a position release checks.
    /// Present whether or not the review can value the position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub releasable_quantity: Option<AssetQuantity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_from: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_until: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<crate::AutomationApprovalId>,
}

/// Complete pricing and stop-loss protection lifecycle state for an open position.
///
/// Disentangles actual execution fills, strategy reference benchmarks, evaluated
/// stop-loss trigger levels, and estimated liquidation proceeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PositionProtectionState {
    /// Volume-weighted average execution price per unit of active fills (excluding fees).
    pub average_fill_price: Option<PriceKrw>,

    /// Strategy price reference used for stop-loss evaluation.
    /// MUST be positive (`> 0`) for protection to activate.
    pub strategy_reference_price: Option<PriceKrw>,

    /// Evaluated price threshold at or below which stop-loss liquidation triggers:
    /// `strategy_reference_price * (1 - hard_stop_loss_bps / 10,000)`.
    pub stop_loss_trigger_price: Option<PriceKrw>,

    /// Available market mark adjusted by the saved taker sell fee.
    pub estimated_liquidation_price: Option<PriceKrw>,

    /// True ONLY IF `actual_qty > 0`, `hard_stop_loss_bps > 0`,
    /// `strategy_reference_price` is initialized to a valid positive value,
    /// and the server judges the stop for the session: it is RUNNING, or it is
    /// a LIVE session PAUSED with no recovery reason, or PAUSED or
    /// `NEEDS_RECONCILIATION` under `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`.
    /// It never means the session may enter: entry eligibility is read from the
    /// session state and its admission readiness.
    pub protection_active: bool,
}

impl PositionProtectionState {
    /// Invariant: Zero or uninitialized reference price MUST reject `protection_active`
    /// from being true or displayed as protected.
    #[must_use]
    pub fn inactive(
        average_fill_price: Option<PriceKrw>,
        estimated_liquidation_price: Option<PriceKrw>,
    ) -> Self {
        Self {
            average_fill_price,
            strategy_reference_price: None,
            stop_loss_trigger_price: None,
            estimated_liquidation_price,
            protection_active: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationFreshness {
    Fresh,
    Delayed,
    Stale,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationDataSource {
    UpbitLiveRead,
    UpbitPublicFeed,
    DurableMockVenue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationBalanceProjection {
    pub source: AutomationDataSource,
    pub observed_at_utc: Option<UtcTimestamp>,
    pub received_at_utc: Option<UtcTimestamp>,
    pub freshness: AutomationFreshness,
    pub quote_currency: String,
    pub quote_total: Option<QuoteAmount>,
    pub quote_free: Option<QuoteAmount>,
    pub quote_exchange_locked: Option<QuoteAmount>,
    pub quote_local_reserved: Option<QuoteAmount>,
    pub base_currency: String,
    pub base_total: Option<AssetQuantity>,
    pub base_free: Option<AssetQuantity>,
    pub base_exchange_locked: Option<AssetQuantity>,
    pub base_local_reserved: Option<AssetQuantity>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationRiskUsageProjection {
    pub daily_notional_used_krw: Option<QuoteAmount>,
    pub daily_notional_limit_krw: QuoteAmount,
    pub daily_loss_used_krw: Option<QuoteAmount>,
    pub daily_loss_limit_krw: QuoteAmount,
    pub asset_exposure_krw: Option<QuoteAmount>,
    pub asset_exposure_limit_krw: QuoteAmount,
    pub open_order_count: u32,
    pub open_order_limit: u32,
    pub orders_in_interval: Option<u32>,
    pub orders_per_interval_limit: u32,
    pub emergency_latched: bool,
    pub live_grant_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationLossReferenceBasis {
    UtcDayBaseline,
    LiveActivationObserved,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationEffectiveLossProjection {
    pub basis: AutomationLossReferenceBasis,
    pub limit_krw: Option<QuoteAmount>,
    pub used_krw: Option<QuoteAmount>,
    pub admission_blocked: bool,
    #[serde(default)]
    pub block_reasons: Vec<String>,
}

impl Default for AutomationEffectiveLossProjection {
    fn default() -> Self {
        Self {
            basis: AutomationLossReferenceBasis::Unavailable,
            limit_krw: None,
            used_krw: None,
            admission_blocked: true,
            block_reasons: vec!["LOSS_REFERENCE_UNAVAILABLE".into()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationActivationReferenceSource {
    CurrentLocalObserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationActivationValuationState {
    PendingMarks,
    Verified,
}

/// Immutable account-scoped equity anchor captured from an eligible current
/// private account observation and finalized-candle valuation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationLiveActivationReferenceView {
    pub account_identity: String,
    pub mode: AutomationSessionMode,
    pub source: AutomationActivationReferenceSource,
    pub reference_observed_at_utc: UtcTimestamp,
    pub reference_received_at_utc: UtcTimestamp,
    pub valuation_recorded_at_utc: UtcTimestamp,
    pub snapshot_sequence: u64,
    pub control_sequence: u64,
    pub reference_max_feed_age_seconds: u32,
    pub balances_digest: ContentHash,
    pub valuation_state: AutomationActivationValuationState,
    pub valuation_digest: ContentHash,
    pub reference_equity_krw: Option<QuoteAmount>,
}

/// One currency's exact external difference: observed minus expected total
/// (balance plus locked), in that currency's own units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountAssetDelta {
    pub currency: String,
    pub delta: SignedAmount,
}

/// One acknowledged non-KRW flow: the quantity the user's own holding of the
/// asset changed by and its KRW value at the finalized mark the
/// acknowledgement used, which moves the activation loss reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAcknowledgedAssetFlow {
    pub currency: String,
    pub quantity: SignedAmount,
    pub mark_price_krw: PriceKrw,
    pub value_krw: SignedAmount,
}

/// Release a STOPPED LIVE session's whole remaining position claim, for coins
/// the owner sold or moved outside the app. Operator-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPositionReleaseRequest {
    pub request_id: RequestId,
    pub session_id: AutomationSessionId,
    /// The session's remaining position the operator saw; refused if it moved.
    pub expected_quantity: AssetQuantity,
    /// The operator's stated reason, recorded on the release.
    pub reason: String,
}

/// A recorded release. Nothing was sold by the app and no fill or price is
/// recorded: the session's position is its net fills minus `quantity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPositionRelease {
    pub request_id: RequestId,
    pub session_id: AutomationSessionId,
    pub market: MarketId,
    pub quantity: AssetQuantity,
    pub reason: String,
    /// The approval the release ran under (`OPERATOR_APPROVAL`).
    pub approval_evidence: String,
    pub released_at_utc: UtcTimestamp,
    /// What the release means for the coins, in one fixed sentence.
    pub note: String,
    /// The request id was already applied; this is its original record.
    pub replayed: bool,
}

/// The fixed note on every position release, on its receipt and its event.
pub const POSITION_RELEASE_NOTE: &str = "Released by the operator: not sold by the app and no \
     fill recorded. The app no longer manages this quantity and will never sell it; any of it \
     still on the exchange is the owner's to handle.";

/// Desktop owner request: read the LIVE account of a session from Upbit now,
/// in any session state. It reads only; no order or cancellation follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountReadRefreshRequest {
    pub session_id: AutomationSessionId,
}

/// Where a refreshed account read came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationAccountReadSource {
    /// A balance read from the exchange; a call inside the refresh interval
    /// returns the latest stored venue read instead of reading again.
    Venue,
}

/// The account's latest stored balance observation after a refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountReadRefresh {
    pub observed_at_utc: UtcTimestamp,
    pub source: AutomationAccountReadSource,
}

/// LIVE account flows the operator has acknowledged, and the reference
/// equity the activation loss guard compares against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationExternalAccountFlowProjection {
    /// Sum of acknowledged flows in KRW (deposits positive, withdrawals
    /// negative): cash at par, coins at their acknowledgement mark.
    pub acknowledged_flow_krw: SignedAmount,
    /// Sum of acknowledged deposits (positive flows).
    pub acknowledged_deposits_krw: QuoteAmount,
    /// Magnitude of acknowledged withdrawals (negative flows).
    pub acknowledged_withdrawals_krw: QuoteAmount,
    pub acknowledgement_count: u32,
    /// `reference_equity_krw + acknowledged_flow_krw`; absent until the
    /// activation reference valuation is VERIFIED.
    pub adjusted_reference_equity_krw: Option<SignedAmount>,
    /// Present only while the latest account read does not reconcile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unexplained: Option<AutomationUnexplainedAccountFlow>,
    /// The latest KRW-only deposit the server acknowledged on its own
    /// (`SYSTEM_AUTO_KRW_INFLOW`, no session paused); absent when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_auto_acknowledgement: Option<AutomationAutoAcknowledgedDeposit>,
}

/// A KRW-only deposit the server acknowledged automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAutoAcknowledgedDeposit {
    pub amount_krw: QuoteAmount,
    /// When the venue read that showed the deposit was observed.
    pub observed_at_utc: UtcTimestamp,
}

/// The latest account read's difference from the activation reference plus
/// durable fills, fees and acknowledged flows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationUnexplainedAccountFlow {
    pub snapshot_sequence: u64,
    pub observed_at_utc: UtcTimestamp,
    /// Every currency whose total (balance + locked) differs, sorted.
    pub differing_currencies: Vec<String>,
    /// Observed minus expected KRW total, 0 when only coins differ; send it
    /// as `expected_delta_krw`.
    pub delta_krw: Option<SignedAmount>,
    /// Every differing non-KRW currency with its difference; send them as
    /// `expected_asset_deltas`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_deltas: Vec<AutomationAccountAssetDelta>,
    pub acknowledgeable: bool,
    #[serde(default)]
    pub blocked_reasons: Vec<String>,
    /// Every LIVE session on the account an acknowledgement would settle, read
    /// before submitting so a dialog can warn about positions whose session
    /// will be paused (a paused LIVE session keeps only its hard stop).
    /// Absent means not evaluated; an empty list means no session would be
    /// affected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affected_sessions: Option<Vec<AutomationAccountFlowSessionPreview>>,
}

/// One LIVE session an external account-flow acknowledgement would settle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountFlowSessionPreview {
    pub session_id: AutomationSessionId,
    pub state: AutomationSessionState,
    /// The account read at `snapshot_sequence` holds the session market's base
    /// asset (balance plus locked above zero). Account-level, as on the
    /// acknowledgement receipt.
    pub holds_position: bool,
}

/// Receipt of one durable external account-flow acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountFlowAcknowledgementView {
    pub request_id: RequestId,
    pub account_identity: String,
    pub session_id: AutomationSessionId,
    pub currency: String,
    pub amount_krw: SignedAmount,
    pub snapshot_sequence: u64,
    pub control_sequence: u64,
    pub acknowledged_at_utc: UtcTimestamp,
    /// The acknowledged non-KRW flows; `amount_krw` is the KRW cash flow only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_flows: Vec<AutomationAcknowledgedAssetFlow>,
    /// Every LIVE session on the account the acknowledgement settled. A paused
    /// session makes no strategy decision until it is resumed; its hard stop
    /// still runs while PAUSED with no reason or under the account-flow fence,
    /// not under any other recovery reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_sessions: Vec<AutomationAccountFlowAffectedSession>,
}

/// One LIVE session settled by an external account-flow acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountFlowAffectedSession {
    pub session_id: AutomationSessionId,
    pub previous_state: AutomationSessionState,
    pub state: AutomationSessionState,
    /// The acknowledged account read holds the session market's base asset
    /// (balance plus locked above zero). This is account-level: sessions that
    /// share a market on the account report the same value.
    pub holds_position: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationFeedProjection {
    pub source: AutomationDataSource,
    pub observation_close_at_utc: Option<UtcTimestamp>,
    pub received_at_utc: Option<UtcTimestamp>,
    pub freshness: AutomationFreshness,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[allow(clippy::struct_excessive_bools)] // Capabilities are independent wire permissions consumed individually by the native client.
pub struct AutomationCapabilities {
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_stop: bool,
    pub can_cancel_order: bool,
    pub can_submit_orders: bool,
    pub live_effects_enabled: bool,
    pub explicit_approval_required: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationMockAssumptions {
    pub initial_quote_balance_krw: QuoteAmount,
    pub initial_base_balance: AssetQuantity,
    pub fee_rate: String,
    pub fill_model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationAccountRiskProjection {
    pub balance: AutomationBalanceProjection,
    pub risk: AutomationRiskUsageProjection,
    #[serde(default)]
    pub effective_loss: AutomationEffectiveLossProjection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_reference: Option<AutomationLiveActivationReferenceView>,
    /// Acknowledged external cash flows applied to the activation reference and,
    /// while the latest account read does not reconcile, its unexplained part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_account_flow: Option<AutomationExternalAccountFlowProjection>,
    pub feed: AutomationFeedProjection,
    pub capabilities: AutomationCapabilities,
    pub mock_assumptions: Option<AutomationMockAssumptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_mock_baseline: Option<AutomationLegacyMockBaselineView>,
    #[serde(default)]
    pub day_baseline: Option<AutomationAccountDayBaselineView>,
    #[serde(default)]
    pub admission_block_reasons: Vec<String>,
    /// Present only when this session has an explicit durable capital allocation record.
    /// Legacy/unallocated sessions report `None` and are never backfilled by guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capital_allocation: Option<Box<crate::AutomationCapitalAllocationProjection>>,
}

/// Comprehensive status report produced when stopping an automation session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionStopReport {
    /// Count of venue-open orders cancelled during the stop transition.
    pub cancelled_order_count: u32,

    /// Detailed views of any orders that remain open or partially filled.
    pub remaining_open_orders: Vec<AutomationOrderView>,

    /// Client identifiers of orders whose state on the exchange could not be confirmed.
    pub unconfirmed_orders: Vec<AutomationOrderIdentifier>,

    /// Remaining base asset quantity acquired and still owned by this strategy session.
    pub remaining_strategy_position: Option<AssetQuantity>,

    /// Base asset quantity belonging to the user (`UserHeld`), left completely untouched.
    pub user_held_position: Option<AssetQuantity>,

    /// Summary explanation of stop outcome.
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionCommandResponse {
    pub session: AutomationSessionView,
    pub receipt: AutomationSessionReceipt,
    pub order: Option<AutomationOrderView>,
    #[serde(default)]
    pub baseline: Option<AutomationAccountDayBaselineView>,
    /// Detailed stop execution report populated when stopping a session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_report: Option<AutomationSessionStopReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_flow_acknowledgement: Option<AutomationAccountFlowAcknowledgementView>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationSessionPage {
    pub items: Vec<AutomationSessionView>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u32>,
    /// Deprecated: the same value as `next_cursor`.
    pub next_offset: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationEventKind {
    Started,
    Paused,
    Resumed,
    Stopped,
    CandleObserved,
    DecisionDeferred,
    SignalObserved,
    IntentRejected,
    OrderAdmitted,
    OrderSendClaimed,
    OrderAcknowledged,
    OrderCancelRequested,
    OrderReconciled,
    FillRecorded,
    NeedsReconciliation,
    RecoveryBlocked,
    BaselineRecorded,
    BaselineBlocked,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationEvent {
    pub session_id: AutomationSessionId,
    pub sequence: u64,
    pub kind: AutomationEventKind,
    pub at_utc: UtcTimestamp,
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationEventPage {
    pub items: Vec<AutomationEvent>,
    pub returned_count: u64,
    /// Always null: an event stream is not counted.
    pub total_count: Option<u64>,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u64>,
    /// Deprecated: the same value as `next_cursor`.
    pub next_sequence: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AutomationOrderState {
    Reserved,
    SubmittedUnknown,
    Open,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
    NeedsReconciliation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationOrderView {
    pub client_identifier: AutomationOrderIdentifier,
    pub intent_id: AutomationIntentId,
    pub market: MarketId,
    pub side: AutomationSide,
    pub state: AutomationOrderState,
    pub venue_order_uuid: Option<String>,
    pub requested_notional_krw: QuoteAmount,
    pub reserved_fee_krw: QuoteAmount,
    pub executed_volume: AssetQuantity,
    pub paid_fee_krw: QuoteAmount,
    pub locked_quote_krw: Option<QuoteAmount>,
    pub locked_base: Option<AssetQuantity>,
    pub trade_count: u64,
    pub created_at_utc: UtcTimestamp,
    pub updated_at_utc: UtcTimestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationFillView {
    pub trade_uuid: String,
    pub client_identifier: AutomationOrderIdentifier,
    pub market: MarketId,
    pub side: AutomationSide,
    pub price_krw: PriceKrw,
    pub volume: AssetQuantity,
    pub funds_krw: QuoteAmount,
    pub observed_at_utc: UtcTimestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationLedgerPage {
    pub orders: Vec<AutomationOrderView>,
    pub fills: Vec<AutomationFillView>,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u64>,
    /// Deprecated: the same value as `next_cursor`.
    pub next_sequence: Option<u64>,
}

/// Parse a canonical `YYYY-MM-DD` UTC day string into its `00:00:00Z` timestamp.
///
/// # Errors
/// Rejects malformed or non-zero-padded dates.
pub fn parse_day_start_utc(day_utc: &str) -> Result<UtcTimestamp, LabError> {
    let parsed_date = chrono::NaiveDate::parse_from_str(day_utc, "%Y-%m-%d").map_err(|error| {
        LabError::InvalidConfig(format!(
            "baseline day_utc '{day_utc}' must be YYYY-MM-DD: {error}"
        ))
    })?;
    if parsed_date.format("%Y-%m-%d").to_string() != day_utc {
        return Err(LabError::InvalidConfig(
            "baseline day_utc must use canonical zero-padded YYYY-MM-DD".into(),
        ));
    }
    let naive_dt = parsed_date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| LabError::InvalidConfig(format!("invalid day start for '{day_utc}'")))?;
    Ok(UtcTimestamp(
        chrono::DateTime::<chrono::Utc>::from_naive_utc_and_offset(naive_dt, chrono::Utc),
    ))
}

#[cfg(test)]
mod order_identifier_tests {
    use super::{AutomationIntentId, AutomationOrderIdentifier};
    use crate::LabError;

    /// The exchange sees this identifier; its prefix and length are wire bytes.
    #[test]
    fn order_identifier_from_intent_is_pinned() -> Result<(), LabError> {
        let intent = AutomationIntentId::new("intent-pin")?;
        let identifier = AutomationOrderIdentifier::from_intent(&intent);
        assert_eq!(
            identifier.as_str(),
            "auto-69d5705c18ffbbadfdf117e695a8ed044716881c900d450a0464f581454"
        );
        Ok(())
    }
}

#[cfg(test)]
mod outflow_tests {
    use super::AutomationSessionWrite;

    /// A KRW deposit paired with a coin that left the account still lowers
    /// the loss reference, so it counts as an outflow.
    #[test]
    fn a_coin_leaving_the_account_is_an_outflow_even_with_a_deposit()
    -> Result<(), serde_json::Error> {
        let write = |krw: &str, assets: serde_json::Value| {
            serde_json::from_value::<AutomationSessionWrite>(serde_json::json!({
                "action": "acknowledge_account_flow", "request_id": "ack",
                "session_id": "session", "expected_sequence": 1,
                "expected_delta_krw": krw, "confirmation": "ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW",
                "expected_asset_deltas": assets,
            }))
        };
        assert!(!write("50000", serde_json::json!([]))?.acknowledges_an_outflow());
        assert!(
            !write("0", serde_json::json!([{"currency": "BTC", "delta": "1"}]))?
                .acknowledges_an_outflow()
        );
        assert!(write("-1", serde_json::json!([]))?.acknowledges_an_outflow());
        assert!(
            write(
                "50000",
                serde_json::json!([{"currency": "BTC", "delta": "-1"}])
            )?
            .acknowledges_an_outflow()
        );
        Ok(())
    }
}

#[cfg(test)]
mod risk_policy_boundary_tests {
    use super::{AutomationRiskPolicy, AutomationSessionMode};
    use crate::LabError;

    fn valid_risk() -> serde_json::Value {
        serde_json::json!({
            "max_order_notional_krw":"10000.01", "max_daily_notional_krw":"100000.02",
            "max_asset_exposure_krw":"20000.03", "max_daily_loss_krw":"5000.04",
            "max_open_orders":2, "max_orders_per_interval":3,
            "max_balance_age_seconds":60, "max_feed_age_seconds":120
        })
    }

    #[test]
    fn rejects_invalid_monetary_and_count_bounds() -> Result<(), LabError> {
        let valid: AutomationRiskPolicy = serde_json::from_value(valid_risk())?;
        valid.validate()?;
        let invalid = [
            ("max_order_notional_krw", serde_json::json!("0")),
            ("max_daily_notional_krw", serde_json::json!("0")),
            ("max_asset_exposure_krw", serde_json::json!("0")),
            ("max_daily_loss_krw", serde_json::json!("0")),
            ("activation_loss_limit_krw", serde_json::json!("0")),
            ("max_daily_notional_krw", serde_json::json!("1")),
            ("max_order_notional_krw", serde_json::json!("-1")),
            ("max_open_orders", serde_json::json!(0)),
            ("max_open_orders", serde_json::json!(101)),
            ("max_orders_per_interval", serde_json::json!(0)),
            ("max_orders_per_interval", serde_json::json!(11)),
            ("max_balance_age_seconds", serde_json::json!(0)),
            ("max_balance_age_seconds", serde_json::json!(3601)),
            ("max_feed_age_seconds", serde_json::json!(0)),
            ("max_feed_age_seconds", serde_json::json!(86401)),
            ("max_spread_bps", serde_json::json!(0)),
            ("max_spread_bps", serde_json::json!(10_001)),
            ("max_estimated_slippage_bps", serde_json::json!(0)),
            ("max_estimated_slippage_bps", serde_json::json!(10_001)),
            ("max_orderbook_age_seconds", serde_json::json!(0)),
            ("max_orderbook_age_seconds", serde_json::json!(301)),
            ("trailing_stop_bps", serde_json::json!(0)),
            ("trailing_stop_bps", serde_json::json!(5001)),
            ("breakeven_trigger_bps", serde_json::json!(0)),
            ("breakeven_trigger_bps", serde_json::json!(5001)),
            ("breakeven_offset_bps", serde_json::json!(10)),
        ];
        for (field, value) in invalid {
            let mut input = valid_risk();
            input[field] = value;
            let rejected = serde_json::from_value::<AutomationRiskPolicy>(input)
                .map_or(true, |policy| policy.validate().is_err());
            assert!(rejected, "invalid {field} was accepted");
        }
        Ok(())
    }

    #[test]
    fn activation_limit_is_live_only() -> Result<(), LabError> {
        let mut input = valid_risk();
        input["activation_loss_limit_krw"] = serde_json::json!("1234.56");
        let policy: AutomationRiskPolicy = serde_json::from_value(input.clone())?;
        policy.validate_for_mode(AutomationSessionMode::Live)?;
        assert!(
            policy
                .validate_for_mode(AutomationSessionMode::Mock)
                .is_err()
        );
        assert_eq!(serde_json::to_value(&policy)?, input);
        Ok(())
    }

    #[test]
    fn legacy_risk_json_rolls_forward_and_orderbook_guard_bounds_roundtrip() -> Result<(), LabError>
    {
        // Legacy risk JSON omitting all three orderbook guard keys must deserialize cleanly
        // and re-serialize without introducing new keys.
        let legacy = valid_risk();
        let policy: AutomationRiskPolicy = serde_json::from_value(legacy.clone())?;
        assert_eq!(policy.max_spread_bps, None);
        assert_eq!(policy.max_estimated_slippage_bps, None);
        assert_eq!(policy.max_orderbook_age_seconds, None);
        assert!(!policy.block_warning_market_entries);
        assert!(!policy.orderbook_liquidity_guard().is_active());
        assert_eq!(serde_json::to_value(&policy)?, legacy);

        // Configured orderbook guard bounds validate at inclusive extremes and extract cleanly.
        let mut with_guard = valid_risk();
        with_guard["max_spread_bps"] = serde_json::json!(25);
        with_guard["max_estimated_slippage_bps"] = serde_json::json!(10_000);
        with_guard["max_orderbook_age_seconds"] = serde_json::json!(300);
        with_guard["block_warning_market_entries"] = serde_json::json!(true);
        let guarded: AutomationRiskPolicy = serde_json::from_value(with_guard.clone())?;
        guarded.validate()?;
        let guard = guarded.orderbook_liquidity_guard();
        assert!(guard.is_active());
        assert!(guarded.block_warning_market_entries);
        assert_eq!(guard.max_spread_bps, Some(25));
        assert_eq!(guard.max_estimated_slippage_bps, Some(10_000));
        assert_eq!(guard.max_orderbook_age_seconds, Some(300));
        assert_eq!(serde_json::to_value(&guarded)?, with_guard);
        Ok(())
    }

    #[test]
    fn trailing_breakeven_and_tactical_order_validation_is_fail_closed() -> Result<(), LabError> {
        let mut with_protection = valid_risk();
        with_protection["trailing_stop_bps"] = serde_json::json!(250);
        with_protection["breakeven_trigger_bps"] = serde_json::json!(150);
        with_protection["breakeven_offset_bps"] = serde_json::json!(20);
        let parsed: AutomationRiskPolicy = serde_json::from_value(with_protection.clone())?;
        parsed.validate()?;
        assert!(parsed.has_position_protection());
        assert_eq!(serde_json::to_value(&parsed)?, with_protection);

        let mut bad_offset = with_protection;
        bad_offset["breakeven_offset_bps"] = serde_json::json!(150);
        let bad_parsed: AutomationRiskPolicy = serde_json::from_value(bad_offset)?;
        assert!(bad_parsed.validate().is_err());

        let valid_bid = super::AutomationSessionWrite::TacticalOrder {
            request_id: crate::RequestId::new("tac-bid-1")?,
            session_id: super::AutomationSessionId::new("automation-tac-1")?,
            expected_sequence: 1,
            side: super::AutomationSide::Bid,
            quote_amount_krw: Some(crate::QuoteAmount::new(rust_decimal::Decimal::from(
                50_000,
            ))?),
            volume: None,
            sell_fraction: None,
            rationale: "Momentum breakout entry".into(),
        };
        valid_bid.validate_tactical_order()?;

        let valid_ask = super::AutomationSessionWrite::TacticalOrder {
            request_id: crate::RequestId::new("tac-ask-1")?,
            session_id: super::AutomationSessionId::new("automation-tac-1")?,
            expected_sequence: 2,
            side: super::AutomationSide::Ask,
            quote_amount_krw: None,
            volume: None,
            sell_fraction: Some(crate::Weight::new(rust_decimal::Decimal::new(5, 1))?),
            rationale: "Trim half at resistance".into(),
        };
        valid_ask.validate_tactical_order()?;

        let invalid_both = super::AutomationSessionWrite::TacticalOrder {
            request_id: crate::RequestId::new("tac-ask-bad")?,
            session_id: super::AutomationSessionId::new("automation-tac-1")?,
            expected_sequence: 2,
            side: super::AutomationSide::Ask,
            quote_amount_krw: None,
            volume: Some(crate::AssetQuantity::new(rust_decimal::Decimal::ONE)?),
            sell_fraction: Some(crate::Weight::new(rust_decimal::Decimal::new(5, 1))?),
            rationale: "Cannot specify both".into(),
        };
        assert!(invalid_both.validate_tactical_order().is_err());
        Ok(())
    }
}

#[cfg(test)]
mod active_window_tests {
    use super::inside_active_window;
    use crate::UtcTimestamp;

    /// The window is half-open: a close at `from` is inside, a close at `until` is not.
    #[test]
    fn active_window_includes_from_and_excludes_until() -> Result<(), crate::LabError> {
        let from = UtcTimestamp::parse_rfc3339("2025-01-02T00:00:00Z")?;
        let until = UtcTimestamp::parse_rfc3339("2025-01-02T01:00:00Z")?;
        assert!(inside_active_window(Some(from), Some(until), from));
        assert!(!inside_active_window(Some(from), Some(until), until));
        Ok(())
    }
}
