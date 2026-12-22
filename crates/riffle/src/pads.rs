//! Controllers plugged into this computer.

use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};
use riffle_proto::input::{InputEvent, MAX_PADS, PadState, pad};

pub struct Pads {
    gilrs: Option<Gilrs>,
    /// Which controller has which number on the host.
    slots: [Option<(GamepadId, PadState)>; MAX_PADS as usize],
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
        Self { gilrs, slots: Default::default() }
    }

    fn read(g: &gilrs::Gamepad) -> PadState {
        let stick = |a| (g.value(a).clamp(-1.0, 1.0) * 32_767.0) as i16;
        let trigger = |b: Button, a: Axis| {
            // Analog triggers report as button values or as axes, by driver.
            let v = g.button_data(b).map_or(0.0, |d| d.value()).max(g.axis_data(a).map_or(0.0, |d| d.value()));
            (v.clamp(0.0, 1.0) * 255.0) as u8
        };
        PadState {
            buttons: BUTTONS.iter().filter(|(b, _)| g.is_pressed(*b)).fold(0, |all, (_, bit)| all | bit),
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
}
