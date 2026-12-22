//! The side of Riffle that runs on the gaming PC.

pub mod autostart;
pub mod config;
mod inject;
pub mod local;
mod rumble;
mod server;
mod session;
mod system;

pub use server::{Host, Options};
