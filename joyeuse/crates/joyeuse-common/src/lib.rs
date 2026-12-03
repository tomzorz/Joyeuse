//! Shared types for the Joyeuse firmware and web dashboard.
//!
//! Defines the WebSocket protocol (ClientMsg/ServerMsg), configuration
//! file schema, and subsystem status tracking. Used by both the firmware
//! binary (joyeuse-firmware) and the WASM dashboard (joyeuse-wasm).

pub mod avdtp;
pub mod avrcp;
pub mod config;
pub mod dsp;
pub mod protocol;
pub mod sdp;
pub mod status;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
