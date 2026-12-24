//! # streamshift-core
//!
//! Pure, I/O-free logic for the Mora live-delay relay. Everything here is
//! std-only and deterministic so it can be exhaustively unit-tested offline, with
//! no network, no Twitch, and no OBS. The transport (RTMP sockets, TLS) and the
//! Tauri app live in other crates and depend on this one.
//!
//! Modules:
//! - [`config`]   - the single config schema + ring-capacity sizing.
//! - [`flv`]      - FLV tag header parsing and Enhanced-RTMP
//!   detection.
//! - [`buffer`]   - the always-recording ring buffer + keyframe index + reader-coupled
//!   eviction and underrun handling.
//! - [`timestamp`]- per-track DTS rewrite, CTS preservation, A/V snap with AAC
//!   residual.
//! - [`delay`]    - release gate + 1× pacing + bounded clock corrector.

pub mod buffer;
pub mod config;
pub mod delay;
pub mod engine;
pub mod flv;
pub mod timestamp;
