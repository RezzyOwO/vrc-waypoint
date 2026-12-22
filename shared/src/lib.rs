//! Types and rules shared by the desktop app and the Waypoint server.
//!
//! Pure data and validation, no I/O, so it builds for `wasm32` (the server) and Windows
//! (the app) and both sides check exactly the same thing.
#![forbid(unsafe_code)]

pub mod instance;
pub mod rules;
pub mod status;
pub mod wire;
