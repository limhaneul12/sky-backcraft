//! Paper trading: per-market sessions that drive the engine over confirmed
//! public candles, their continuation checkpoints, shadow comparison and
//! session verification.
//!
//! Everything here is computation over observations the caller supplies.
//! Feeds, persistence and scheduling belong to the runtime and storage.

pub mod paper;
