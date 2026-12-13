//! Results, reviews and portable exports of frozen runs, their
//! engine-independent accounting verification, and export replay.
//!
//! Replay re-runs the engine over a verified export and is kept apart from the
//! accounting verifier. Neither reads the build environment: the binary passes
//! its [`reporting::BuildIdentity`] to the operations that publish or compare it.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod parity;
pub mod replay;
pub mod reporting;

// The accounting verifier (`reporting::verify`) moved here byte-identical
// while an owner decision on it is open; it still names contracts through
// the binary crate's former `crate::contracts` path.
use backcraft_contracts as contracts;
