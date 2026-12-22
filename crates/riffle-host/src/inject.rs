//! Plays the client's keyboard, mouse and controllers on this computer.

use riffle_media::displays::Display;
use riffle_proto::{
    input::{InputEvent, MAX_PADS, MouseButton, PadState},
    msg::InputSupport,
};
use std::collections::{BTreeSet, HashSet};

/// The part that differs between operating systems.
trait Backend: Send {
    fn support(&self) -> InputSupport;
    fn motion(&mut self, dx: i32, dy: i32);
    /// Position on the streamed screen, 0..=65535.
    fn position(&mut self, x: u16, y: u16);
    fn button(&mut self, b: MouseButton, down: bool);
    fn wheel(&mut self, dx: i32, dy: i32);
    fn key(&mut self, hid: u16, down: bool);
    fn pad(&mut self, index: u8, state: PadState);
    fn pad_gone(&mut self, index: u8);
}

pub struct Injector {
    backend: Box<dyn Backend>,
    keys: BTreeSet<u16>,
    buttons: HashSet<u8>,
    pads: HashSet<u8>,
}

impl Injector {
    pub fn new(display: u32) -> Self {
        Self::with(imp::open(display))
    }

    fn with(backend: Box<dyn Backend>) -> Self {
        Self { backend, keys: BTreeSet::new(), buttons: HashSet::new(), pads: HashSet::new() }
    }

    pub fn support(&self) -> InputSupport {
        self.backend.support()
    }

    pub fn apply(&mut self, e: InputEvent) {
        match e {
            InputEvent::Move { dx, dy } => self.backend.motion(dx, dy),
            InputEvent::MoveTo { x, y } => self.backend.position(x, y),
            InputEvent::Wheel { dx, dy } => self.backend.wheel(dx, dy),
            InputEvent::Button { button, down } => {
                let changed = if down { self.buttons.insert(button as u8) } else { self.buttons.remove(&(button as u8)) };
                if changed {
                    self.backend.button(button, down);
                }
            }
            InputEvent::Key { hid, down } => {
                let changed = if down { self.keys.insert(hid) } else { self.keys.remove(&hid) };
                // Repeats are this computer's business, not the client's.
                if changed {
                    self.backend.key(hid, down);
                }
            }
            InputEvent::Pad { index, state } if index < MAX_PADS => {
                self.pads.insert(index);
                self.backend.pad(index, state);
            }
            InputEvent::PadGone { index } => {
                if self.pads.remove(&index) {
                    self.backend.pad_gone(index);
                }
            }
            InputEvent::Pad { .. } => {}
            InputEvent::ReleaseAll => self.release(),
        }
    }

    /// Lets go of everything that is held, without unplugging controllers.
    fn release(&mut self) {
        // In order: modifiers have the highest numbers and are let go last.
        for k in std::mem::take(&mut self.keys) {
            self.backend.key(k, false);
        }
        for b in std::mem::take(&mut self.buttons) {
            let all = [MouseButton::Left, MouseButton::Middle, MouseButton::Right, MouseButton::Back, MouseButton::Forward];
            if let Some(b) = all.into_iter().find(|x| *x as u8 == b) {
                self.backend.button(b, false);
            }
        }
        for p in &self.pads {
            self.backend.pad(*p, PadState::default());
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release();
        for p in std::mem::take(&mut self.pads) {
            self.backend.pad_gone(p);
        }
    }
}

/// What the user has to do before all input works.
pub fn missing() -> Option<crate::local::Missing> {
    imp::missing()
}

/// Rectangle around all screens, and the streamed one inside it.
fn geometry(display: u32) -> Option<(Display, Display)> {
    let all = riffle_media::displays::list();
    let one = all.get(display as usize)?.clone();
    let (x, y) = (all.iter().map(|d| d.x).min()?, all.iter().map(|d| d.y).min()?);
    let right = all.iter().map(|d| d.x + d.width as i32).max()?;
    let bottom = all.iter().map(|d| d.y + d.height as i32).max()?;
    let whole = Display { name: String::new(), x, y, width: (right - x) as u32, height: (bottom - y) as u32 };
    Some((one, whole))
}

/// Pixel on the desktop for a position on the streamed screen.
fn to_pixel(d: &Display, x: u16, y: u16) -> (i32, i32) {
    let at = |v: u16, size: u32| (v as i64 * (size.max(1) - 1) as i64 + 32_767) / 65_535;
    (d.x + at(x, d.width) as i32, d.y + at(y, d.height) as i32)
}

/// Pixel to the 0..=65535 range that absolute pointers use.
fn to_unit(pixel: i32, start: i32, size: u32) -> i32 {
    let span = (size.max(2) - 1) as i64;
    (((pixel - start) as i64).clamp(0, span) * 65_535 / span) as i32
}

/// Turns wheel units into whole notches and remembers the rest.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Default)]
struct Notches(i32);

#[cfg_attr(windows, allow(dead_code))]
impl Notches {
    fn take(&mut self, units: i32) -> i32 {
        self.0 = self.0.saturating_add(units).clamp(-12_000, 12_000);
        let whole = self.0 / 120;
        self.0 -= whole * 120;
        whole
    }
}

/// Used when the system gives us no way in: the stream still runs.
struct Nothing;

impl Backend for Nothing {
    fn support(&self) -> InputSupport {
        InputSupport::default()
    }
    fn motion(&mut self, _: i32, _: i32) {}
    fn position(&mut self, _: u16, _: u16) {}
    fn button(&mut self, _: MouseButton, _: bool) {}
    fn wheel(&mut self, _: i32, _: i32) {}
    fn key(&mut self, _: u16, _: bool) {}
    fn pad(&mut self, _: u8, _: PadState) {}
    fn pad_gone(&mut self, _: u8) {}
}

#[cfg(target_os = "linux")]
#[path = "inject_linux.rs"]
mod imp;
#[cfg(windows)]
#[path = "inject_windows.rs"]
mod imp;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<String>>>);

    impl Log {
        fn add(&self, s: String) {
            self.0.lock().unwrap().push(s);
        }
    }

    impl Backend for Log {
        fn support(&self) -> InputSupport {
            InputSupport { keyboard_mouse: true, controllers: true }
        }
        fn motion(&mut self, dx: i32, dy: i32) {
            self.add(format!("move {dx} {dy}"));
        }
        fn position(&mut self, _: u16, _: u16) {}
        fn button(&mut self, b: MouseButton, down: bool) {
            self.add(format!("{b:?} {down}"));
        }
        fn wheel(&mut self, _: i32, _: i32) {}
        fn key(&mut self, hid: u16, down: bool) {
            self.add(format!("key {hid} {down}"));
        }
        fn pad(&mut self, i: u8, s: PadState) {
            self.add(format!("pad {i} {}", s.buttons));
        }
        fn pad_gone(&mut self, i: u8) {
            self.add(format!("unplug {i}"));
        }
    }

    #[test]
    fn nothing_stays_pressed_after_the_client_leaves() {
        let log = Log::default();
        let mut i = Injector::with(Box::new(log.clone()));
        i.apply(InputEvent::Key { hid: 4, down: true });
        i.apply(InputEvent::Key { hid: 4, down: true });
        i.apply(InputEvent::Key { hid: 5, down: false });
        i.apply(InputEvent::Button { button: MouseButton::Right, down: true });
        i.apply(InputEvent::Pad { index: 0, state: PadState { buttons: 16, ..Default::default() } });
        i.apply(InputEvent::Pad { index: 200, state: PadState::default() });
        drop(i);
        assert_eq!(*log.0.lock().unwrap(), ["key 4 true", "Right true", "pad 0 16", "key 4 false", "Right false", "pad 0 0", "unplug 0"]);
    }

    #[test]
    fn positions() {
        let d = Display { name: String::new(), x: 1920, y: -100, width: 1280, height: 720 };
        assert_eq!(to_pixel(&d, 0, 0), (1920, -100));
        assert_eq!(to_pixel(&d, 65_535, 65_535), (3199, 619));
        assert_eq!((to_unit(1920, 1920, 1280), to_unit(3199, 1920, 1280), to_unit(9999, 1920, 1280)), (0, 65_535, 65_535));
    }

    #[test]
    fn fine_scrolling_adds_up() {
        let mut n = Notches::default();
        assert_eq!([50, 50, 50, -30, -240].map(|u| n.take(u)), [0, 0, 1, 0, -2]);
    }
}
