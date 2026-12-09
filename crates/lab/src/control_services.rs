//! Runtime services that persist and coordinate exchange control state.
//!
//! The control state types, their persisted shapes and the transition decision
//! belong to the exchange integration (`upbit`); these services are the only
//! code that applies a control request through the database owner.

mod live_order;
mod trading;

pub use live_order::LiveOrderControlService;
pub use trading::TradingControlService;
