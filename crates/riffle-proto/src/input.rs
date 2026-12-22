//! Input events and their reliable delivery over UDP.
//!
//! TCP would stall for hundreds of milliseconds after one lost packet. Here
//! every datagram repeats everything that isn't confirmed yet, so a lost packet
//! costs only the time until the next one.

use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Back,
    Forward,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PadState {
    /// Bits in [`pad`].
    pub buttons: u16,
    /// Sticks, up and right are positive.
    pub lx: i16,
    pub ly: i16,
    pub rx: i16,
    pub ry: i16,
    pub lt: u8,
    pub rt: u8,
}

/// Bits of [`PadState::buttons`], laid out like XInput.
pub mod pad {
    pub const UP: u16 = 0x0001;
    pub const DOWN: u16 = 0x0002;
    pub const LEFT: u16 = 0x0004;
    pub const RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LSTICK: u16 = 0x0040;
    pub const RSTICK: u16 = 0x0080;
    pub const LB: u16 = 0x0100;
    pub const RB: u16 = 0x0200;
    pub const GUIDE: u16 = 0x0400;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

pub const MAX_PADS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Relative motion, for games.
    Move { dx: i32, dy: i32 },
    /// Position on the streamed screen, 0..=65535 on both axes.
    MoveTo { x: u16, y: u16 },
    Button { button: MouseButton, down: bool },
    /// 120 units per notch; up and right are positive.
    Wheel { dx: i32, dy: i32 },
    /// USB HID usage from the keyboard page, i.e. the physical key.
    Key { hid: u16, down: bool },
    Pad { index: u8, state: PadState },
    PadGone { index: u8 },
    /// The client lost focus: let go of everything.
    ReleaseAll,
}

const MAX_EVENTS: usize = 48;
const RESEND: Duration = Duration::from_millis(8);
/// Beyond this the host is clearly gone and old input would be harmful.
const MAX_QUEUE: usize = 2048;

/// Client side: queues events until the host has confirmed them.
#[derive(Default)]
pub struct InputSender {
    queue: VecDeque<InputEvent>,
    /// Sequence number of `queue[0]`.
    first: u64,
    /// Events before this number have been sent at least once.
    sent: u64,
    last_send: Option<Instant>,
}

impl InputSender {
    pub fn push(&mut self, e: InputEvent) {
        // Merge into the previous event only if nobody has seen that one yet.
        let unsent = self.first + self.queue.len() as u64 > self.sent;
        if unsent && let Some(last) = self.queue.back_mut() {
            match (last, e) {
                (InputEvent::Move { dx, dy }, InputEvent::Move { dx: x, dy: y }) => {
                    *dx = dx.saturating_add(x);
                    *dy = dy.saturating_add(y);
                    return;
                }
                (last @ InputEvent::MoveTo { .. }, InputEvent::MoveTo { .. }) => {
                    *last = e;
                    return;
                }
                _ => {}
            }
        }
        if self.queue.len() >= MAX_QUEUE {
            self.first += self.queue.len() as u64;
            self.queue.clear();
            self.queue.push_back(InputEvent::ReleaseAll);
        }
        self.queue.push_back(e);
    }

    pub fn ack(&mut self, next: u64) {
        while self.first < next && self.queue.pop_front().is_some() {
            self.first += 1;
        }
    }

    /// Events to put in the next datagram, if one is due.
    pub fn due(&mut self, now: Instant) -> Option<(u64, Vec<InputEvent>)> {
        let end = self.first + self.queue.len() as u64;
        let resend = self.last_send.is_none_or(|t| now.duration_since(t) >= RESEND);
        if self.queue.is_empty() || (end <= self.sent && !resend) {
            return None;
        }
        let events: Vec<_> = self.queue.iter().take(MAX_EVENTS).copied().collect();
        self.sent = self.sent.max(self.first + events.len() as u64);
        self.last_send = Some(now);
        Some((self.first, events))
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Host side: applies every event exactly once, in order.
#[derive(Default)]
pub struct InputReceiver {
    next: u64,
}

impl InputReceiver {
    /// Returns the events that are new.
    pub fn accept<'a>(&mut self, first: u64, events: &'a [InputEvent]) -> &'a [InputEvent] {
        let end = first.saturating_add(events.len() as u64);
        if end <= self.next {
            return &[];
        }
        // `first` only jumps ahead when the client dropped its queue.
        let skip = self.next.saturating_sub(first) as usize;
        self.next = end;
        &events[skip..]
    }

    pub fn next(&self) -> u64 {
        self.next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[test]
    fn exactly_once_in_order_on_a_bad_network() {
        let mut rng = StdRng::seed_from_u64(2);
        let (mut tx, mut rx) = (InputSender::default(), InputReceiver::default());
        let (mut now, mut got) = (Instant::now(), vec![]);
        let all: Vec<_> = (0..2000u16).map(|hid| InputEvent::Key { hid, down: hid % 2 == 0 }).collect();
        let mut todo = all.iter();
        let mut delayed = vec![];
        for _ in 0..20_000 {
            if let Some(e) = todo.next() {
                tx.push(*e);
            }
            if let Some(p) = tx.due(now) {
                delayed.push(p);
            }
            if !delayed.is_empty() && rng.random_bool(0.7) {
                let (first, ev) = delayed.remove(rng.random_range(0..delayed.len()));
                if rng.random_bool(0.6) {
                    got.extend_from_slice(rx.accept(first, &ev));
                    if rng.random_bool(0.5) {
                        tx.ack(rx.next());
                    }
                }
            }
            now += Duration::from_millis(2);
        }
        assert_eq!(got, all);
        assert!(tx.is_empty());
    }

    #[test]
    fn motion_is_merged_until_sent() {
        let mut tx = InputSender::default();
        let now = Instant::now();
        tx.push(InputEvent::Move { dx: 1, dy: 2 });
        tx.push(InputEvent::Move { dx: 3, dy: -5 });
        assert_eq!(tx.due(now).unwrap().1, [InputEvent::Move { dx: 4, dy: -3 }]);
        assert_eq!(tx.due(now), None);
        tx.push(InputEvent::Move { dx: 1, dy: 0 });
        assert_eq!(tx.due(now).unwrap().1.len(), 2, "a sent event must not change");
    }

    #[test]
    fn a_dead_host_ends_in_released_keys() {
        let mut tx = InputSender::default();
        for i in 0..=MAX_QUEUE {
            tx.push(InputEvent::Key { hid: i as u16, down: true });
        }
        let (first, ev) = tx.due(Instant::now()).unwrap();
        assert_eq!(first, MAX_QUEUE as u64);
        assert_eq!(ev[0], InputEvent::ReleaseAll);
        assert_eq!(InputReceiver::default().accept(first, &ev).len(), 2);
    }
}
