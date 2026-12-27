//! Glue between oi-kit's machine and this crate's host world.
//!
//! Pattern taken from futurepaul/durable-oi (Apache-2.0), simplified:
//! an in-memory store instead of SQLite, one session, no journaling, no
//! steering. Every effect that lands is turned into an event for the host's
//! `onEvent` callback (DECISIONS.md D-003).

// The scripted fake is host-only (tests); the HTTP provider is wasm-only
// (fetch exists only there). Each target compiles exactly one.
#[cfg(not(target_arch = "wasm32"))]
pub mod fake;
#[cfg(any(target_arch = "wasm32", test))]
pub mod auth;
#[cfg(any(target_arch = "wasm32", test))]
pub mod fetch_error;
#[cfg(target_arch = "wasm32")]
pub mod openai_provider;
#[cfg(not(target_arch = "wasm32"))]
pub mod provider;
pub mod shell;
pub mod skills;
pub mod store;
pub mod vfs;