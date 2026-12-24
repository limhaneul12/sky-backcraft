//! The interface: the MCP server and its tools, local loopback bearer auth,
//! the desktop API projections, the realtime event stream, the listener
//! transport and the process's log output.
//!
//! It reads through the storage owner's handle and calls the runtime for
//! durable mutations; the binary composes it with its listeners.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

use backcraft_contracts as contracts;

pub mod local_auth;
pub mod mcp;
pub mod mcp_connections;
pub mod observability;
pub mod realtime_events;
mod server_build;
pub mod transport;

pub use server_build::{ServerBuild, install_server_build};

/// User agent of the Upbit public clients the interface's tests build.
#[cfg(test)]
const TEST_UPBIT_USER_AGENT: &str = "spot-lab/0.1.0";
