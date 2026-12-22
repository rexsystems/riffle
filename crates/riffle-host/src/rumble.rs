//! Rumble on its way from a game to the client.

use riffle_proto::input::MAX_PADS;
use std::{
    sync::atomic::{AtomicU16, Ordering::Relaxed},
    time::{Duration, Instant},
};

/// Current strength of the heavy and the light motor of every controller.
#[derive(Default)]
pub struct Motors([AtomicU16; MAX_PADS as usize]);

impl Motors {
    pub fn set(&self, pad: u8, strong: u8, weak: u8) {
        if let Some(m) = self.0.get(pad as usize) {
            m.store(u16::from_be_bytes([strong, weak]), Relaxed);
        }
    }

    pub fn get(&self, pad: u8) -> (u8, u8) {
        let [strong, weak] = self.0.get(pad as usize).map_or(0, |m| m.load(Relaxed)).to_be_bytes();
        (strong, weak)
    }
}

/// One rumble as Linux games describe it.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Effect {
    pub strong: u16,
    pub weak: u16,
    /// Zero means until it is stopped.
    pub length: Duration,
}

/// Since when, and how many times in a row.
type Playing = (Instant, u32);

/// Plays effects the way the kernel does for real controllers: games upload
/// them once, start and stop them by number, and several may run at once.
#[cfg_attr(windows, allow(dead_code))]
#[derive(Default)]
pub struct Rumble {
    /// By number.
    effects: Vec<(i16, Effect, Option<Playing>)>,
    gain: Option<u16>,
}

#[cfg_attr(windows, allow(dead_code))]
impl Rumble {
    pub fn upload(&mut self, id: i16, e: Effect) {
        match self.effects.iter_mut().find(|x| x.0 == id) {
            // Games change a running effect by uploading it again.
            Some(x) => x.1 = e,
            None => self.effects.push((id, e, None)),
        }
    }

    pub fn erase(&mut self, id: i16) {
        self.effects.retain(|x| x.0 != id);
    }

    pub fn play(&mut self, id: i16, times: i32, at: Instant) {
        if let Some(x) = self.effects.iter_mut().find(|x| x.0 == id) {
            x.2 = u32::try_from(times).ok().filter(|t| *t > 0).map(|t| (at, t));
        }
    }

    pub fn set_gain(&mut self, gain: i32) {
        self.gain = Some(gain.clamp(0, 0xFFFF) as u16);
    }

    /// Motor strengths at this moment.
    pub fn now(&mut self, at: Instant) -> (u8, u8) {
        let (mut strong, mut weak) = (0u32, 0u32);
        for (_, e, playing) in &mut self.effects {
            let Some((since, times)) = *playing else { continue };
            if !e.length.is_zero() && at.duration_since(since) >= e.length.saturating_mul(times) {
                *playing = None;
                continue;
            }
            strong += u32::from(e.strong);
            weak += u32::from(e.weak);
        }
        let gain = u64::from(self.gain.unwrap_or(0xFFFF));
        let out = |v: u32| {
            let v = u64::from(v.min(0xFFFF)) * gain / 0xFFFF;
            // Rounded up: a faint rumble shouldn't turn into none.
            v.div_ceil(257) as u8
        };
        (out(strong), out(weak))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: Effect = Effect { strong: 0x8000, weak: 0, length: Duration::from_millis(100) };

    #[test]
    fn plays_for_its_time() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut r = Rumble::default();
        r.upload(0, HALF);
        assert_eq!(r.now(t), (0, 0), "uploading isn't playing");
        r.play(0, 2, t);
        assert_eq!(r.now(ms(150)), (128, 0));
        assert_eq!(r.now(ms(200)), (0, 0));
        r.play(0, 1, ms(300));
        r.play(0, 0, ms(310));
        assert_eq!(r.now(ms(311)), (0, 0), "stopped early");
    }

    #[test]
    fn effects_add_up_and_can_change_while_running() {
        let t = Instant::now();
        let mut r = Rumble::default();
        r.upload(0, HALF);
        r.upload(1, Effect { strong: 0xFFFF, weak: 300, length: Duration::ZERO });
        r.play(0, 1, t);
        r.play(1, 1, t);
        assert_eq!(r.now(t), (255, 2));
        r.upload(1, Effect { strong: 0, weak: 0xFFFF, length: Duration::ZERO });
        assert_eq!(r.now(t + Duration::from_secs(60)), (0, 255), "endless until stopped");
        r.set_gain(0x8000);
        assert_eq!(r.now(t + Duration::from_secs(60)), (0, 128));
        r.erase(1);
        assert_eq!(r.now(t + Duration::from_secs(60)), (0, 0));
    }

    #[test]
    fn motors_keep_their_places() {
        let m = Motors::default();
        m.set(2, 200, 3);
        m.set(99, 1, 1);
        assert_eq!((m.get(2), m.get(0), m.get(99)), ((200, 3), (0, 0), (0, 0)));
    }
}
