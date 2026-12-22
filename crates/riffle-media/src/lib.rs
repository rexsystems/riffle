//! Screen and sound capture, encoding and decoding.

// The integer type of FFmpeg's constants depends on its version and the OS.
#![allow(clippy::unnecessary_cast)]

pub mod audio;
pub mod capture;
pub mod decode;
pub mod displays;
pub mod encode;
mod ff;
#[cfg(target_os = "linux")]
mod portal;
mod scale;

pub use decode::Decoder;
pub use encode::Pipeline;
pub use ff::Frame;
pub use ffmpeg_sys_next::{AVColorRange, AVColorSpace, AVPixelFormat};
pub use scale::to_rgba;

/// Version of the FFmpeg this was built with, for the about page and bug reports.
pub fn ffmpeg_version() -> String {
    // SAFETY: returns a static C string.
    unsafe { std::ffi::CStr::from_ptr(ffmpeg_sys_next::av_version_info()) }.to_string_lossy().into_owned()
}
