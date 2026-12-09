//! Runtime services that persist and coordinate exchange control state.
//!
//! The control state types, their persisted shapes and the transition decision
//! belong to the exchange integration (`upbit`); these services are the only
//! code that applies a control request through the database owner.

mod live_order;
#[cfg(test)]
mod live_order_drain_tests;
mod trading;
#[cfg(test)]
mod trading_journey_tests;

pub use live_order::LiveOrderControlService;
pub use trading::TradingControlService;
