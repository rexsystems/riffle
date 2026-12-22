//! Linux: virtual devices through uinput, which work on Wayland, X11 and in
//! games alike. Without access to uinput, X11's XTEST does keyboard and mouse.

use super::{Backend, Display, InputSupport, MouseButton, Notches, PadState, geometry, to_pixel, to_unit};
use crate::rumble::{Effect, Motors, Rumble};
use anyhow::{Context, Result, ensure};
use evdev::{
    AbsInfo, AbsoluteAxisCode as Abs, AttributeSet, BusType, EventSummary, EventType, FFEffectCode, FFEffectData, FFEffectKind,
    InputEvent as Ev, InputId, KeyCode, RelativeAxisCode as Rel, UInputCode, UinputAbsSetup, uinput::VirtualDevice,
};
use riffle_proto::{input::pad, keys};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{xproto, xtest::ConnectionExt as _},
    rust_connection::RustConnection,
};

pub fn open(display: u32, motors: Arc<Motors>) -> Box<dyn Backend> {
    match Uinput::open(display, motors) {
        Ok(u) => return Box::new(u),
        Err(e) => log::warn!("no virtual input devices: {e:#}"),
    }
    match Xtest::open(display) {
        Ok(x) => Box::new(x),
        Err(e) => {
            log::warn!("no XTEST either: {e:#}");
            Box::new(Nothing)
        }
    }
}

pub fn missing() -> Option<crate::local::Missing> {
    let ok = std::fs::OpenOptions::new().write(true).open("/dev/uinput").is_ok();
    (!ok).then_some(crate::local::Missing::Uinput)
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

struct Uinput {
    keyboard: VirtualDevice,
    mouse: VirtualDevice,
    pointer: VirtualDevice,
    pads: HashMap<u8, Arc<Mutex<VirtualDevice>>>,
    motors: Arc<Motors>,
    screens: Option<(Display, Display)>,
    wheel: (Notches, Notches),
}

fn id(product: u16) -> InputId {
    // Vendor 0x1209 is pid.codes, for open source hardware.
    InputId::new(BusType::BUS_USB, 0x1209, product, 1)
}

const BUTTONS: [KeyCode; 5] = [KeyCode::BTN_LEFT, KeyCode::BTN_MIDDLE, KeyCode::BTN_RIGHT, KeyCode::BTN_SIDE, KeyCode::BTN_EXTRA];

impl Uinput {
    fn open(display: u32, motors: Arc<Motors>) -> Result<Self> {
        let hint = "no access to /dev/uinput; run `riffle setup-input`";
        let all: AttributeSet<KeyCode> = keys::KEYS.iter().map(|k| KeyCode::new(k.evdev)).collect();
        let keyboard = VirtualDevice::builder().context(hint)?.name("Riffle keyboard").input_id(id(0xF1F0)).with_keys(&all)?.build()?;
        let buttons: AttributeSet<KeyCode> = BUTTONS.into_iter().collect();
        let axes: AttributeSet<Rel> =
            [Rel::REL_X, Rel::REL_Y, Rel::REL_WHEEL, Rel::REL_HWHEEL, Rel::REL_WHEEL_HI_RES, Rel::REL_HWHEEL_HI_RES].into_iter().collect();
        let mouse =
            VirtualDevice::builder()?.name("Riffle mouse").input_id(id(0xF1F1)).with_keys(&buttons)?.with_relative_axes(&axes)?.build()?;
        let axis = |a| UinputAbsSetup::new(a, AbsInfo::new(0, 0, 65_535, 0, 0, 0));
        let pointer = VirtualDevice::builder()?
            .name("Riffle pointer")
            .input_id(id(0xF1F2))
            .with_keys(&buttons)?
            .with_absolute_axis(&axis(Abs::ABS_X))?
            .with_absolute_axis(&axis(Abs::ABS_Y))?
            .build()?;
        Ok(Self { keyboard, mouse, pointer, pads: HashMap::new(), motors, screens: geometry(display), wheel: Default::default() })
    }

    /// Looks like a wired Xbox 360 controller, which every game knows.
    fn new_pad() -> Result<VirtualDevice> {
        let buttons: AttributeSet<KeyCode> = PAD_BUTTONS.iter().map(|(_, k)| *k).collect();
        let stick = |a| UinputAbsSetup::new(a, AbsInfo::new(0, -32_768, 32_767, 16, 128, 0));
        let trigger = |a| UinputAbsSetup::new(a, AbsInfo::new(0, 0, 255, 0, 0, 0));
        let hat = |a| UinputAbsSetup::new(a, AbsInfo::new(0, -1, 1, 0, 0, 0));
        let effects: AttributeSet<FFEffectCode> = [
            FFEffectCode::FF_RUMBLE,
            FFEffectCode::FF_PERIODIC,
            FFEffectCode::FF_SQUARE,
            FFEffectCode::FF_TRIANGLE,
            FFEffectCode::FF_SINE,
            FFEffectCode::FF_GAIN,
        ]
        .into_iter()
        .collect();
        let device = VirtualDevice::builder()?
            .name("Microsoft X-Box 360 pad")
            .input_id(InputId::new(BusType::BUS_USB, 0x045E, 0x028E, 0x0110))
            .with_keys(&buttons)?
            .with_absolute_axis(&stick(Abs::ABS_X))?
            .with_absolute_axis(&stick(Abs::ABS_Y))?
            .with_absolute_axis(&trigger(Abs::ABS_Z))?
            .with_absolute_axis(&stick(Abs::ABS_RX))?
            .with_absolute_axis(&stick(Abs::ABS_RY))?
            .with_absolute_axis(&trigger(Abs::ABS_RZ))?
            .with_absolute_axis(&hat(Abs::ABS_HAT0X))?
            .with_absolute_axis(&hat(Abs::ABS_HAT0Y))?
            .with_ff(&effects)?
            .with_ff_effects_max(16)
            .build()?;
        rustix::fs::fcntl_setfl(&device, rustix::fs::OFlags::NONBLOCK)?;
        Ok(device)
    }
}

const PAD_BUTTONS: [(u16, KeyCode); 11] = [
    (pad::A, KeyCode::BTN_SOUTH),
    (pad::B, KeyCode::BTN_EAST),
    // The kernel's names for these two are swapped on Xbox controllers.
    (pad::X, KeyCode::BTN_NORTH),
    (pad::Y, KeyCode::BTN_WEST),
    (pad::LB, KeyCode::BTN_TL),
    (pad::RB, KeyCode::BTN_TR),
    (pad::BACK, KeyCode::BTN_SELECT),
    (pad::START, KeyCode::BTN_START),
    (pad::GUIDE, KeyCode::BTN_MODE),
    (pad::LSTICK, KeyCode::BTN_THUMBL),
    (pad::RSTICK, KeyCode::BTN_THUMBR),
];

fn emit(d: &mut VirtualDevice, events: &[Ev]) {
    if let Err(e) = d.emit(events) {
        log::debug!("virtual input: {e}");
    }
}

impl Backend for Uinput {
    fn support(&self) -> InputSupport {
        InputSupport { keyboard_mouse: true, controllers: true }
    }

    fn motion(&mut self, dx: i32, dy: i32) {
        let rel = |c: Rel, v| Ev::new(EventType::RELATIVE.0, c.0, v);
        emit(&mut self.mouse, &[rel(Rel::REL_X, dx), rel(Rel::REL_Y, dy)]);
    }

    fn position(&mut self, x: u16, y: u16) {
        let (ux, uy) = match &self.screens {
            Some((one, whole)) => {
                let (px, py) = to_pixel(one, x, y);
                (to_unit(px, whole.x, whole.width), to_unit(py, whole.y, whole.height))
            }
            None => (x.into(), y.into()),
        };
        let abs = |c: Abs, v| Ev::new(EventType::ABSOLUTE.0, c.0, v);
        emit(&mut self.pointer, &[abs(Abs::ABS_X, ux), abs(Abs::ABS_Y, uy)]);
    }

    fn button(&mut self, b: MouseButton, down: bool) {
        emit(&mut self.mouse, &[Ev::new(EventType::KEY.0, BUTTONS[b as usize].code(), down as i32)]);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        let rel = |c: Rel, v| Ev::new(EventType::RELATIVE.0, c.0, v);
        let (nx, ny) = (self.wheel.0.take(dx), self.wheel.1.take(dy));
        let all = [rel(Rel::REL_WHEEL_HI_RES, dy), rel(Rel::REL_HWHEEL_HI_RES, dx), rel(Rel::REL_WHEEL, ny), rel(Rel::REL_HWHEEL, nx)];
        emit(&mut self.mouse, &all.into_iter().filter(|e| e.value() != 0).collect::<Vec<_>>());
    }

    fn key(&mut self, hid: u16, down: bool) {
        if let Some(k) = keys::by_hid(hid) {
            emit(&mut self.keyboard, &[Ev::new(EventType::KEY.0, k.evdev, down as i32)]);
        }
    }

    fn pad(&mut self, index: u8, s: PadState) {
        let device = match self.pads.entry(index) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => match Self::new_pad() {
                Ok(d) => {
                    let d = Arc::new(Mutex::new(d));
                    let (weak, motors) = (Arc::downgrade(&d), self.motors.clone());
                    // Without the thread, games would wait for an answer to
                    // every rumble they set up.
                    if let Err(e) = thread::Builder::new().name("rumble-in".into()).spawn(move || listen(&weak, index, &motors)) {
                        return log::warn!("no virtual controller: {e}");
                    }
                    v.insert(d)
                }
                Err(e) => return log::warn!("no virtual controller: {e:#}"),
            },
        };
        let held = |bit| (s.buttons & bit != 0) as i32;
        let mut all: Vec<Ev> = PAD_BUTTONS.iter().map(|(bit, k)| Ev::new(EventType::KEY.0, k.code(), held(*bit))).collect();
        let mut abs = |c: Abs, v: i32| all.push(Ev::new(EventType::ABSOLUTE.0, c.0, v));
        // evdev counts down as positive; -32768 has no positive counterpart.
        let flip = |v: i16| -(v.max(-32_767) as i32);
        abs(Abs::ABS_X, s.lx.into());
        abs(Abs::ABS_Y, flip(s.ly));
        abs(Abs::ABS_RX, s.rx.into());
        abs(Abs::ABS_RY, flip(s.ry));
        abs(Abs::ABS_Z, s.lt.into());
        abs(Abs::ABS_RZ, s.rt.into());
        abs(Abs::ABS_HAT0X, held(pad::RIGHT) - held(pad::LEFT));
        abs(Abs::ABS_HAT0Y, held(pad::DOWN) - held(pad::UP));
        // The kernel drops values that haven't changed.
        emit(&mut device.lock().unwrap_or_else(|e| e.into_inner()), &all);
    }

    fn pad_gone(&mut self, index: u8) {
        self.pads.remove(&index);
    }
}

/// Answers a game's rumble requests until the controller is unplugged.
fn listen(device: &Weak<Mutex<VirtualDevice>>, index: u8, motors: &Motors) {
    let mut rumble = Rumble::default();
    while let Some(d) = device.upgrade() {
        {
            let mut d = d.lock().unwrap_or_else(|e| e.into_inner());
            // An error just means that nothing happened.
            let events: Vec<Ev> = d.fetch_events().map(Iterator::collect).unwrap_or_default();
            for e in events {
                match e.destructure() {
                    EventSummary::UInput(e, UInputCode::UI_FF_UPLOAD, _) => {
                        if let Ok(mut u) = d.process_ff_upload(e) {
                            rumble.upload(u.effect_id(), effect(&u.effect()));
                            u.set_retval(0);
                        }
                    }
                    EventSummary::UInput(e, UInputCode::UI_FF_ERASE, _) => {
                        if let Ok(mut u) = d.process_ff_erase(e) {
                            rumble.erase(u.effect_id() as i16);
                            u.set_retval(0);
                        }
                    }
                    EventSummary::ForceFeedback(_, FFEffectCode::FF_GAIN, gain) => rumble.set_gain(gain),
                    EventSummary::ForceFeedback(_, id, times) => rumble.play(id.0 as i16, times, Instant::now()),
                    _ => {}
                }
            }
        }
        drop(d);
        let (strong, weak) = rumble.now(Instant::now());
        motors.set(index, strong, weak);
        thread::sleep(Duration::from_millis(4));
    }
    motors.set(index, 0, 0);
}

fn effect(e: &FFEffectData) -> Effect {
    let (strong, weak) = match e.kind {
        FFEffectKind::Rumble { strong_magnitude, weak_magnitude } => (strong_magnitude, weak_magnitude),
        // The kernel turns waves into plain rumble the same way.
        FFEffectKind::Periodic { magnitude, .. } => {
            let m = magnitude.unsigned_abs().saturating_mul(2);
            (m, m)
        }
        _ => (0, 0),
    };
    Effect { strong, weak, length: Duration::from_millis(e.replay.length.into()) }
}

struct Xtest {
    x: RustConnection,
    root: u32,
    screen: Display,
    wheel: (Notches, Notches),
}

impl Xtest {
    fn open(display: u32) -> Result<Self> {
        let (x, n) = x11rb::connect(None)?;
        ensure!(x.extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)?.is_some(), "the X server has no XTEST");
        let s = &x.setup().roots[n];
        let whole = Display { name: String::new(), x: 0, y: 0, width: s.width_in_pixels.into(), height: s.height_in_pixels.into() };
        let root = s.root;
        Ok(Self { x, root, screen: geometry(display).map_or(whole, |g| g.0), wheel: Default::default() })
    }

    fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) {
        let sent = self.x.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).and_then(|_| self.x.flush());
        if let Err(e) = sent {
            log::debug!("XTEST: {e}");
        }
    }

    fn click(&self, button: u8, times: i32) {
        for _ in 0..times.min(20) {
            self.fake(xproto::BUTTON_PRESS_EVENT, button, 0, 0);
            self.fake(xproto::BUTTON_RELEASE_EVENT, button, 0, 0);
        }
    }
}

impl Backend for Xtest {
    fn support(&self) -> InputSupport {
        InputSupport { keyboard_mouse: true, controllers: false }
    }

    fn motion(&mut self, dx: i32, dy: i32) {
        let small = |v: i32| v.clamp(-32_768, 32_767) as i16;
        // Detail 1 means relative.
        self.fake(xproto::MOTION_NOTIFY_EVENT, 1, small(dx), small(dy));
    }

    fn position(&mut self, x: u16, y: u16) {
        let (px, py) = to_pixel(&self.screen, x, y);
        self.fake(xproto::MOTION_NOTIFY_EVENT, 0, px as i16, py as i16);
    }

    fn button(&mut self, b: MouseButton, down: bool) {
        let n = [1, 2, 3, 8, 9][b as usize];
        self.fake(if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT }, n, 0, 0);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        let (nx, ny) = (self.wheel.0.take(dx), self.wheel.1.take(dy));
        self.click(if ny > 0 { 4 } else { 5 }, ny.abs());
        self.click(if nx > 0 { 7 } else { 6 }, nx.abs());
    }

    fn key(&mut self, hid: u16, down: bool) {
        // X key codes are evdev codes plus 8.
        if let Some(code) = keys::by_hid(hid).and_then(|k| u8::try_from(k.evdev + 8).ok()) {
            self.fake(if down { xproto::KEY_PRESS_EVENT } else { xproto::KEY_RELEASE_EVENT }, code, 0, 0);
        }
    }

    fn pad(&mut self, _: u8, _: PadState) {}
    fn pad_gone(&mut self, _: u8) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use evdev::{FFReplay, FFTrigger};

    /// Uses the controller the way a game does, through the kernel.
    #[test]
    #[ignore = "needs /dev/uinput and access to /dev/input"]
    fn a_game_sees_and_shakes_the_controller() {
        let motors = Arc::new(Motors::default());
        let mut host = Uinput::open(0, motors.clone()).unwrap();
        let state = PadState { buttons: pad::A | pad::UP, lx: -32_768, ly: 32_767, rt: 200, ..Default::default() };
        host.pad(1, PadState::default());
        let wait = |what: &str, mut ok: Box<dyn FnMut() -> bool>| {
            let start = Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(5), "{what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let find = || evdev::enumerate().map(|(_, d)| d).find(|d| d.name() == Some("Microsoft X-Box 360 pad"));
        wait("no controller appeared", Box::new(move || find().is_some()));
        let mut game = find().unwrap();
        host.pad(1, state);
        thread::sleep(Duration::from_millis(50));
        let keys = game.get_key_state().unwrap();
        assert!(keys.contains(KeyCode::BTN_SOUTH) && !keys.contains(KeyCode::BTN_EAST));
        let axes = game.get_abs_state().unwrap();
        let axis = |a: Abs| axes[a.0 as usize].value;
        assert_eq!((axis(Abs::ABS_X), axis(Abs::ABS_Y), axis(Abs::ABS_RZ), axis(Abs::ABS_HAT0Y)), (-32_768, -32_767, 200, -1));

        let mut effect = game
            .upload_ff_effect(FFEffectData {
                direction: 0,
                trigger: FFTrigger { button: 0, interval: 0 },
                replay: FFReplay { length: 300, delay: 0 },
                kind: FFEffectKind::Rumble { strong_magnitude: 0xFFFF, weak_magnitude: 0x4000 },
            })
            .unwrap();
        effect.play(1).unwrap();
        let m = motors.clone();
        wait("the rumble never arrived", Box::new(move || m.get(1) == (255, 64)));
        let m = motors.clone();
        wait("the rumble never ended", Box::new(move || m.get(1) == (0, 0)));
        drop(effect);
        host.pad_gone(1);
        wait("the controller stayed", Box::new(move || find().is_none()));
    }
}
