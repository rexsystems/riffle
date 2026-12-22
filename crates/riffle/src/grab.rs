//! Takes keys such as Alt+Tab and Super away from this computer's own desktop
//! while playing, so that they reach the other one.
//!
//! Every system has its own way: a keyboard hook on Windows, a keyboard grab on
//! X11, and on Wayland a polite request that the desktop may refuse.

use winit::window::Window;

/// Called with keys that never reach the window, by HID number.
#[cfg_attr(not(windows), allow(dead_code))]
pub type OnKey = Box<dyn Fn(u16, bool) + Send + Sync>;

pub struct Grab(Option<imp::Grab>);

impl Grab {
    pub fn new(window: &Window, on_key: OnKey) -> Self {
        Self(imp::Grab::new(window, on_key).map_err(|e| log::warn!("Alt+Tab and the like stay on this computer: {e:#}")).ok())
    }

    pub fn set(&mut self, on: bool) {
        if let Some(g) = &mut self.0 {
            g.set(on);
        }
    }
}

#[cfg(target_os = "linux")]
#[path = "grab_linux.rs"]
mod imp;
#[cfg(windows)]
#[path = "grab_windows.rs"]
mod imp;
