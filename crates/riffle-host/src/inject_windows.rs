//! Windows: SendInput for keyboard and mouse, ViGEmBus for controllers.

use super::{Backend, Display, InputSupport, MouseButton, PadState, geometry, to_pixel, to_unit};
use crate::rumble::Motors;
use riffle_proto::keys;
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};
use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub fn open(display: u32, motors: Arc<Motors>) -> Box<dyn Backend> {
    // Coordinates only make sense in real pixels, whatever the display scale is.
    // SAFETY: no pointers involved.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetProcessDPIAware();
    }
    let vigem = Client::connect().is_ok();
    if !vigem {
        log::info!("ViGEmBus isn't installed: no controllers");
    }
    Box::new(SendInputs { vigem, pads: HashMap::new(), motors, screens: geometry(display) })
}

pub fn missing() -> Option<crate::local::Missing> {
    Client::connect().is_err().then_some(crate::local::Missing::ControllerDriver)
}

struct SendInputs {
    vigem: bool,
    /// `None` after a failure, with the time of the last try.
    pads: HashMap<u8, Result<Xbox360Wired<Client>, Instant>>,
    motors: Arc<Motors>,
    screens: Option<(Display, Display)>,
}

fn send(input: INPUT) {
    // SAFETY: one fully initialised INPUT of the size we pass.
    let sent = unsafe { SendInput(&[input], size_of::<INPUT>() as i32) };
    if sent == 0 {
        // Happens on the lock screen and in front of programs run as admin.
        log::debug!("Windows refused input");
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) {
    let mi = MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 };
    send(INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi } });
}

impl Backend for SendInputs {
    fn support(&self) -> InputSupport {
        InputSupport { keyboard_mouse: true, controllers: self.vigem }
    }

    fn motion(&mut self, dx: i32, dy: i32) {
        mouse(dx, dy, 0, MOUSEEVENTF_MOVE);
    }

    fn position(&mut self, x: u16, y: u16) {
        if let Some((one, whole)) = &self.screens {
            let (px, py) = to_pixel(one, x, y);
            let (ux, uy) = (to_unit(px, whole.x, whole.width), to_unit(py, whole.y, whole.height));
            mouse(ux, uy, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
        } else {
            mouse(x.into(), y.into(), 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE);
        }
    }

    fn button(&mut self, b: MouseButton, down: bool) {
        // 1 and 2 are XBUTTON1 and XBUTTON2.
        let (flag, data) = match (b, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, 1),
            (MouseButton::Back, false) => (MOUSEEVENTF_XUP, 1),
            (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
            (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, 2),
        };
        mouse(0, 0, data, flag);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        if dy != 0 {
            mouse(0, 0, dy, MOUSEEVENTF_WHEEL);
        }
        if dx != 0 {
            mouse(0, 0, dx, MOUSEEVENTF_HWHEEL);
        }
    }

    fn key(&mut self, hid: u16, down: bool) {
        let Some(k) = keys::by_hid(hid) else { return };
        // Games read scan codes. Pause is the one key without a normal one.
        let mut ki = KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: k.scan & 0xFF, dwFlags: KEYEVENTF_SCANCODE, time: 0, dwExtraInfo: 0 };
        if k.scan >> 8 == 0xE0 {
            ki.dwFlags |= KEYEVENTF_EXTENDEDKEY;
        } else if k.scan >> 8 == 0xE1 {
            ki = KEYBDINPUT { wVk: VK_PAUSE, wScan: 0x45, dwFlags: KEYBD_EVENT_FLAGS(0), time: 0, dwExtraInfo: 0 };
        }
        if !down {
            ki.dwFlags |= KEYEVENTF_KEYUP;
        }
        send(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } });
    }

    fn pad(&mut self, index: u8, s: PadState) {
        if !self.vigem {
            return;
        }
        let retry = match self.pads.get(&index) {
            None => true,
            Some(Err(at)) => at.elapsed() > Duration::from_secs(5),
            Some(Ok(_)) => false,
        };
        if retry {
            let plugged = Client::connect().and_then(|c| {
                let mut t = Xbox360Wired::new(c, TargetId::XBOX360_WIRED);
                t.plugin()?;
                t.wait_ready()?;
                let motors = self.motors.clone();
                // The thread ends when the controller is unplugged.
                t.request_notification()?.spawn_thread(move |_, n| motors.set(index, n.large_motor, n.small_motor));
                Ok(t)
            });
            self.pads.insert(index, plugged.map_err(|e| {
                log::warn!("no virtual controller: {e:?}");
                Instant::now()
            }));
        }
        if let Some(Ok(t)) = self.pads.get_mut(&index) {
            let g = XGamepad {
                buttons: XButtons(s.buttons),
                left_trigger: s.lt,
                right_trigger: s.rt,
                thumb_lx: s.lx,
                thumb_ly: s.ly,
                thumb_rx: s.rx,
                thumb_ry: s.ry,
            };
            // Fails for a moment while Windows installs the new controller.
            if let Err(e) = t.update(&g) {
                log::debug!("controller: {e:?}");
            }
        }
    }

    fn pad_gone(&mut self, index: u8) {
        self.pads.remove(&index);
        self.motors.set(index, 0, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use riffle_proto::input::pad;
    use windows::Win32::UI::Input::XboxController::{XINPUT_STATE, XINPUT_VIBRATION, XInputGetState, XInputSetState};

    fn state(player: u32) -> Option<XINPUT_STATE> {
        let mut s = XINPUT_STATE::default();
        // SAFETY: a valid place for the answer.
        (unsafe { XInputGetState(player, &mut s) } == 0).then_some(s)
    }

    /// Uses the controller the way a game does, through XInput.
    #[test]
    #[ignore = "needs the ViGEmBus driver, and Windows 10 or 11"]
    fn a_game_sees_and_shakes_the_controller() {
        let motors = Arc::new(Motors::default());
        let mut host = open(0, motors.clone());
        assert!(host.support().controllers, "ViGEmBus isn't running");
        let sent = PadState { buttons: pad::A | pad::UP, lx: -32_768, rt: 200, ..Default::default() };
        let start = Instant::now();
        let (player, seen) = loop {
            host.pad(0, sent);
            let found = (0..4).find_map(|p| state(p).filter(|s| s.Gamepad.wButtons.0 != 0).map(|s| (p, s)));
            if let Some(f) = found {
                break f;
            }
            if start.elapsed() > Duration::from_secs(40) {
                let c = Client::connect().unwrap();
                let mut t = Xbox360Wired::new(c, TargetId::XBOX360_WIRED);
                let steps = (t.plugin(), t.wait_ready(), t.get_user_index());
                let xinput: Vec<_> = (0..4).map(|p| state(p).map(|s| s.Gamepad.wButtons.0)).collect();
                panic!("no controller appeared: {steps:?}, XInput sees {xinput:?}");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let g = seen.Gamepad;
        assert_eq!((g.wButtons.0, g.sThumbLX, g.bRightTrigger), (pad::A | pad::UP, -32_768, 200));

        let shake = |strong, weak| {
            // SAFETY: a valid structure.
            unsafe { XInputSetState(player, &XINPUT_VIBRATION { wLeftMotorSpeed: strong, wRightMotorSpeed: weak }) };
        };
        for (strong, weak) in [(0xFFFF, 0x8000), (0, 0)] {
            shake(strong, weak);
            let want = ((strong >> 8) as u8, (weak >> 8) as u8);
            let start = Instant::now();
            while motors.get(0) != want {
                assert!(start.elapsed() < Duration::from_secs(3), "{:?} instead of {want:?}", motors.get(0));
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
