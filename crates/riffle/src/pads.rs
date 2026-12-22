//! Controllers plugged into this computer.

use gilrs::{
    Axis, Button, EventType, GamepadId, Gilrs,
    ff::{BaseEffect, BaseEffectType, Effect, EffectBuilder, Repeat, Replay, Ticks},
};
use riffle_proto::input::{InputEvent, MAX_PADS, PadState, pad};

pub struct Pads {
    gilrs: Option<Gilrs>,
    /// Which controller has which number on the host.
    slots: [Option<(GamepadId, PadState)>; MAX_PADS as usize],
    /// What each controller is doing right now. Dropping an effect stops it.
    rumble: [((u8, u8), Option<Effect>); MAX_PADS as usize],
}

const BUTTONS: [(Button, u16); 15] = [
    (Button::South, pad::A),
    (Button::East, pad::B),
    (Button::West, pad::X),
    (Button::North, pad::Y),
    (Button::LeftTrigger, pad::LB),
    (Button::RightTrigger, pad::RB),
    (Button::Select, pad::BACK),
    (Button::Start, pad::START),
    (Button::Mode, pad::GUIDE),
    (Button::LeftThumb, pad::LSTICK),
    (Button::RightThumb, pad::RSTICK),
    (Button::DPadUp, pad::UP),
    (Button::DPadDown, pad::DOWN),
    (Button::DPadLeft, pad::LEFT),
    (Button::DPadRight, pad::RIGHT),
];

impl Pads {
    pub fn new() -> Self {
        // Dead zones are the game's business.
        let gilrs = gilrs::GilrsBuilder::new().with_default_filters(false).build().map_err(|e| log::warn!("no controllers: {e}")).ok();
        Self { gilrs, slots: Default::default(), rumble: Default::default() }
    }

    fn read(g: &gilrs::Gamepad) -> PadState {
        let stick = |a| (g.value(a).clamp(-1.0, 1.0) * 32_767.0) as i16;
        let trigger = |b: Button, a: Axis| {
            // Analog triggers report as button values or as axes, by driver.
            let v = g.button_data(b).map_or(0.0, |d| d.value()).max(g.axis_data(a).map_or(0.0, |d| d.value()));
            (v.clamp(0.0, 1.0) * 255.0) as u8
        };
        let mut buttons = BUTTONS.iter().filter(|(b, _)| g.is_pressed(*b)).fold(0, |all, (_, bit)| all | bit);
        // Many controllers, Xbox ones on Linux among them, report the D-pad as
        // two axes instead of four buttons.
        let hat = |a| g.axis_data(a).map_or(0.0, |d| d.value());
        for (axis, low, high) in [(Axis::DPadX, pad::LEFT, pad::RIGHT), (Axis::DPadY, pad::DOWN, pad::UP)] {
            if hat(axis) < -0.5 {
                buttons |= low;
            } else if hat(axis) > 0.5 {
                buttons |= high;
            }
        }
        PadState {
            buttons,
            lx: stick(Axis::LeftStickX),
            ly: stick(Axis::LeftStickY),
            rx: stick(Axis::RightStickX),
            ry: stick(Axis::RightStickY),
            lt: trigger(Button::LeftTrigger2, Axis::LeftZ),
            rt: trigger(Button::RightTrigger2, Axis::RightZ),
        }
    }

    /// Calls `send` for everything that changed since the last call.
    pub fn poll(&mut self, mut send: impl FnMut(InputEvent)) {
        let Some(gilrs) = &mut self.gilrs else { return };
        while let Some(e) = gilrs.next_event() {
            if e.event == EventType::Disconnected
                && let Some(i) = self.slots.iter().position(|s| s.is_some_and(|(id, _)| id == e.id))
            {
                self.slots[i] = None;
                self.rumble[i] = Default::default();
                send(InputEvent::PadGone { index: i as u8 });
            }
        }
        for (id, g) in gilrs.gamepads() {
            let now = Self::read(&g);
            let slot = self.slots.iter().position(|s| s.is_some_and(|(s, _)| s == id));
            match slot {
                Some(i) => {
                    if self.slots[i] != Some((id, now)) {
                        self.slots[i] = Some((id, now));
                        send(InputEvent::Pad { index: i as u8, state: now });
                    }
                }
                None => {
                    if let Some(i) = self.slots.iter().position(Option::is_none) {
                        log::info!("controller {}: {}", i + 1, g.name());
                        self.slots[i] = Some((id, now));
                        send(InputEvent::Pad { index: i as u8, state: now });
                    }
                }
            }
        }
    }

    /// Shakes the controllers. `wanted` gives heavy and light motor per number.
    pub fn shake(&mut self, wanted: impl Fn(u8) -> (u8, u8)) {
        let Some(gilrs) = &mut self.gilrs else { return };
        for (i, (now, effect)) in self.rumble.iter_mut().enumerate() {
            let want = wanted(i as u8);
            if want == *now {
                continue;
            }
            *now = want;
            *effect = None;
            let Some((id, _)) = self.slots[i] else { continue };
            if want == (0, 0) || !gilrs.gamepad(id).is_ff_supported() {
                continue;
            }
            // Runs until replaced; the host says when it is over.
            let part = |kind| BaseEffect {
                kind,
                scheduling: Replay { play_for: Ticks::from_ms(1000), ..Default::default() },
                ..Default::default()
            };
            let full = |v: u8| v as u16 * 257;
            let made = EffectBuilder::new()
                .add_effect(part(BaseEffectType::Strong { magnitude: full(want.0) }))
                .add_effect(part(BaseEffectType::Weak { magnitude: full(want.1) }))
                .repeat(Repeat::Infinitely)
                .gamepads(&[id])
                .finish(gilrs);
            match made.and_then(|e| e.play().map(|()| e)) {
                Ok(e) => *effect = Some(e),
                Err(e) => log::debug!("rumble: {e}"),
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use riffle_client::{Connection, Stream};
    use riffle_host::{Host, Options};
    use riffle_media::capture::Method;
    use riffle_proto::{identity::Identity, msg::StreamRequest};
    use std::time::{Duration, Instant};

    fn stream(host: &Host) -> Stream {
        let me = Identity::generate().unwrap();
        let addr = ([127, 0, 0, 1], host.port()).into();
        riffle_client::pair(addr, &me, &host.status().code.unwrap(), "test").unwrap();
        let request = StreamRequest {
            width: 640,
            height: 360,
            fps: 30,
            bitrate_kbps: 2000,
            codecs: vec![],
            audio: false,
            shard_size: 0,
            app: None,
        };
        Connection::open(addr, &me, &host.key()).unwrap().stream(request, false, || {}).unwrap()
    }

    /// The controller that the host creates is also one that the client can
    /// read. That closes the circle: buttons go from the stream to the kernel to
    /// here, rumble goes from here to the kernel to the stream.
    #[test]
    #[ignore = "needs /dev/uinput and access to /dev/input"]
    fn buttons_and_rumble_go_all_the_way() {
        let dir = std::env::temp_dir().join(format!("riffle-pads-{}", rand::random::<u64>()));
        let host = Host::start(Options { dir: dir.clone(), port: Some(0), capture: Some(Method::Test) }).unwrap();
        let s = stream(&host);
        assert!(s.info.input.controllers);
        let wait = |what: &str, ok: &mut dyn FnMut() -> bool| {
            let start = Instant::now();
            while !ok() {
                assert!(start.elapsed() < Duration::from_secs(6), "{what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        s.input(InputEvent::Pad { index: 0, state: PadState::default() });
        std::thread::sleep(Duration::from_millis(800));
        let mut pads = Pads::new();
        let sent = PadState { buttons: pad::A | pad::Y | pad::LEFT, lx: 20_000, ly: -20_000, lt: 255, ..Default::default() };
        let mut seen = PadState::default();
        for sent in [sent, PadState { buttons: pad::B | pad::RIGHT | pad::UP | pad::GUIDE, ..sent }, PadState { buttons: pad::DOWN, ..sent }] {
            s.input(InputEvent::Pad { index: 0, state: sent });
            let start = Instant::now();
            while seen.buttons != sent.buttons || seen.lt < 250 {
                pads.poll(|e| {
                    if let InputEvent::Pad { state, .. } = e {
                        println!("{state:?}");
                        seen = state;
                    }
                });
                assert!(start.elapsed() < Duration::from_secs(6), "{seen:?} instead of {sent:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!((seen.lx - sent.lx).abs() < 300 && (seen.ly - sent.ly).abs() < 300, "{seen:?}");

        let slot = pads.slots.iter().position(Option::is_some).unwrap() as u8;
        let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
        pads.shake(|i| if i == slot { (200, 60) } else { (0, 0) });
        wait("the rumble never arrived", &mut || {
            let (strong, weak) = s.rumble(0);
            near(strong, 200) && near(weak, 60)
        });
        std::thread::sleep(Duration::from_millis(1500));
        assert!(near(s.rumble(0).0, 200), "a long rumble has to last");
        pads.shake(|_| (0, 0));
        wait("the rumble never ended", &mut || s.rumble(0) == (0, 0));
        drop(s);
        let _ = std::fs::remove_dir_all(dir);
    }
}
