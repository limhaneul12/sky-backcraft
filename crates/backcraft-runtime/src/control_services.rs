//! Runtime services that persist and coordinate exchange control state, and
//! the one entry point for durable deletion.
//!
//! The control state types, their persisted shapes and the transition decision
//! belong to the exchange integration (`upbit`); these services are the only
//! code that applies a control request through the database owner.

mod deletion;
mod exchange;
mod live_order;
#[cfg(test)]
mod live_order_drain_tests;
mod operator_approval;
mod trading;
#[cfg(test)]
mod trading_journey_tests;

pub(crate) use deletion::hard_delete_batch;
pub use deletion::{DeletionService, PolicyDeleteWriteOutcome};
pub use exchange::ExchangeControlServices;
pub use live_order::LiveOrderControlService;
pub use operator_approval::{ApprovalEvidence, OperatorApproval, OperatorApprovalIssuer};
pub use trading::TradingControlService;
