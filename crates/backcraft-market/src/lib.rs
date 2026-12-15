//! Public market data: the Upbit public REST client and candle decoding, pure
//! dataset assembly from collected pages, and the feed telemetry shared by the
//! public and private feeds.
//!
//! Nothing here persists. The runtime publishes every raw response through
//! the database owner before it is parsed.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod collection;
pub mod market_data;
pub mod telemetry;
pub mod upbit_candles;
pub mod upbit_catalog;
pub mod upbit_microstructure;
