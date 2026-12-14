//! Glue between oi-kit's machine and this crate's host world.
//!
//! Pattern taken from futurepaul/durable-oi (Apache-2.0), simplified:
//! an in-memory store instead of SQLite, one session, no journaling, no
//! steering. Every effect that lands is turned into an event for the host's
//! `onEvent` callback (DECISIONS.md D-003).

pub mod fake;
pub mod provider;
pub mod store;