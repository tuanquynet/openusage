//! The read-only usage API served on `127.0.0.1:6736`, ported from
//! `Services/LocalAPIAccessPolicy.swift`, `Services/LocalUsageAPI.swift`,
//! `Services/LocalLimitsAPI.swift`, and `Services/LocalUsageServer.swift`.
//!
//! The split is the same one the Swift build settled on, and it is the reason the interesting parts
//! are testable without opening a socket: [`policy`] decides *who* may read, [`http`] parses the
//! request head, [`api`] routes and serializes, and [`server`] is nothing but transport.

pub mod api;
pub mod http;
pub mod limits;
pub mod policy;
pub mod server;

pub use api::{respond, ApiState, Response};
pub use policy::{Decision, LocalApiAccessPolicy};
pub use server::LocalUsageServer;

/// The port the API listens on. Fixed, documented in `docs/local-http-api.md`.
pub const PORT: u16 = 6736;
