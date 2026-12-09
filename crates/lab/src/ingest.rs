//! Runtime ingestion of exchange data: requests made through the pure Upbit
//! client whose raw responses are published through the database owner before
//! they are parsed, and the resumable collection runs built on them.

mod candle_pages;
mod collection;

pub use candle_pages::fetch_completed_candles;
pub(crate) use candle_pages::{poll_paper_observation_page, poll_paper_observations};
pub use collection::{collect, prepare_collection};
