//! VRC Waypoint core: instance strings, Steam launch options, launching, signed updates,
//! and the clients for VRChat's API and the Waypoint server.
#![forbid(unsafe_code)]

pub mod cleanup;
pub mod config;
pub mod crash;
pub use vrcwaypoint_shared::instance;
pub mod launch;
pub mod live;
pub mod play;
pub mod steam;
pub mod steam_live;
pub mod sys;
pub mod update;
pub mod vdf;
pub mod vrcapi;
pub mod waypoint;
pub mod whereabouts;
