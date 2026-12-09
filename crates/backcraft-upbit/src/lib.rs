//! Upbit exchange integration without storage: credentials and request
//! signing, the private REST client and the venue adapter over it, the
//! private realtime feed, order previews and reconciliation, the risk guard,
//! the live-order send gate, and the pure trading-control state machine.
//!
//! The send gate and the risk guard are split into shared handles and
//! controllers; only the controllers, which their constructors return once,
//! can open the gate or change the order-admission latch.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod upbit;
