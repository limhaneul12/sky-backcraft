//! Public market data: the Upbit public REST client and candle decoding, pure
//! dataset assembly from collected pages, and the feed telemetry shared by the
//! public and private feeds.
//!
//! Nothing here persists. The runtime publishes every raw response through
//! the database owner before it is parsed.

pub mod collection;
pub mod market_data;
pub mod telemetry;
pub mod upbit_candles;
