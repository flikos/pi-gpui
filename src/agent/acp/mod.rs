//! The Agent Client Protocol over stdio: NDJSON JSON-RPC 2.0, the
//! `initialize` handshake and Test connection.

pub mod backend;
pub mod client;
#[cfg(test)]
pub mod fake;
pub mod sessions;
pub mod transport;

pub use client::{ConnectionProfile, TEST_TIMEOUT, TestError, TestReport, test_connection};
