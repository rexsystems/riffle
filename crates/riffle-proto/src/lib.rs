//! Riffle's wire protocol. Everything here is plain Rust with no OS or codec
//! dependencies, so it can be tested without a screen or a GPU.
//!
//! One port number is used for everything: TCP carries the control channel,
//! UDP carries discovery, video, audio and input.

pub mod discovery;
pub mod identity;
pub mod input;
pub mod keys;
pub mod msg;
pub mod packet;
pub mod secure;
pub mod video;
pub mod wol;

/// TCP and UDP port the host listens on.
pub const DEFAULT_PORT: u16 = 48710;

/// Bumped whenever the two sides could no longer understand each other.
pub const PROTOCOL_VERSION: u8 = 1;
