//! Encrypted UDP packets.
//!
//! `[0xF1][kind][session: u32][counter: u64][ciphertext][tag: 16]`
//!
//! The first 14 bytes are authenticated but readable, the rest is AES-128-GCM.
//! The counter is the nonce, orders packets and exposes loss.

use crate::input::InputEvent;
use ring::aead::{AES_128_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::{Deserialize, Serialize};

pub const PACKET_MAGIC: u8 = 0xF1;
pub const HEADER: usize = 14;
pub const TAG: usize = 16;
/// Largest datagram either side sends or expects.
pub const MAX_DATAGRAM: usize = 1472;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Video = 1,
    Audio = 2,
    ToClient = 3,
    ToHost = 4,
}

impl Kind {
    fn from_u8(b: u8) -> Option<Self> {
        Some(match b {
            1 => Kind::Video,
            2 => Kind::Audio,
            3 => Kind::ToClient,
            4 => Kind::ToHost,
            _ => return None,
        })
    }
}

/// Small messages from client to host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Up {
    /// Tells the host where to send, keeps firewalls open, measures the trip.
    Ping { time_us: u64 },
    /// `events[0]` has sequence number `first`.
    Input { first: u64, events: Vec<InputEvent> },
    /// Frame `lost` never arrived; nothing after it can be shown until the next
    /// keyframe.
    Keyframe { lost: u32 },
    /// Packets that should have arrived since the last report, and that did.
    Report { expected: u32, received: u32 },
}

/// Small messages from host to client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Down {
    Pong { time_us: u64 },
    /// Every input event before `next` has been applied.
    InputAck { next: u64 },
    /// Motor strengths of a controller. Repeated while it rumbles, so a lost
    /// packet neither misses a rumble nor makes one go on forever.
    Rumble { pad: u8, strong: u8, weak: u8 },
}

/// Audio packets repeat the previous chunk, so one lost packet is silent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Audio {
    pub seq: u32,
    pub data: Vec<u8>,
    pub previous: Vec<u8>,
}

/// Reads a small message out of a decrypted packet.
pub fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> anyhow::Result<T> {
    Ok(postcard::from_bytes(body)?)
}

fn key(bytes: &[u8; 16]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_128_GCM, bytes).expect("16 byte key"))
}

fn nonce(counter: u64) -> Nonce {
    let mut n = [0; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    Nonce::assume_unique_for_key(n)
}

/// Encrypts packets in one direction.
pub struct Sealer {
    key: LessSafeKey,
    session: u32,
    counter: u64,
}

impl Sealer {
    pub fn new(secret: &[u8; 16], session: u32) -> Self {
        Self { key: key(secret), session, counter: 0 }
    }

    /// Writes one packet into `out`, replacing its contents.
    pub fn seal(&mut self, kind: Kind, parts: &[&[u8]], out: &mut Vec<u8>) {
        self.counter += 1;
        out.clear();
        out.extend_from_slice(&[PACKET_MAGIC, kind as u8]);
        out.extend_from_slice(&self.session.to_be_bytes());
        out.extend_from_slice(&self.counter.to_be_bytes());
        for p in parts {
            out.extend_from_slice(p);
        }
        let (head, body) = out.split_at_mut(HEADER);
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce(self.counter), Aad::from(&*head), body)
            .expect("packet is far below the AEAD limit");
        out.extend_from_slice(tag.as_ref());
    }

    pub fn seal_msg<T: Serialize>(&mut self, kind: Kind, msg: &T, out: &mut Vec<u8>) {
        let body = postcard::to_stdvec(msg).expect("plain data always serializes");
        self.seal(kind, &[&body], out);
    }
}

const WINDOW: u64 = 1024;

/// Decrypts packets from one direction and drops repeats.
pub struct Opener {
    key: LessSafeKey,
    session: u32,
    highest: u64,
    seen: [u64; (WINDOW / 64) as usize],
    received: u64,
    reported: (u64, u64),
}

impl Opener {
    pub fn new(secret: &[u8; 16], session: u32) -> Self {
        Self { key: key(secret), session, highest: 0, seen: [0; 16], received: 0, reported: (0, 0) }
    }

    /// Decrypts in place. `None` for anything that isn't a fresh packet of this
    /// session.
    pub fn open<'a>(&mut self, packet: &'a mut [u8]) -> Option<(Kind, &'a [u8])> {
        if packet.len() < HEADER + TAG || packet[0] != PACKET_MAGIC {
            return None;
        }
        let kind = Kind::from_u8(packet[1])?;
        let (head, body) = packet.split_at_mut(HEADER);
        if head[2..6] != self.session.to_be_bytes() {
            return None;
        }
        let counter = u64::from_be_bytes(head[6..14].try_into().ok()?);
        if counter == 0 || self.is_repeat(counter) {
            return None;
        }
        let plain = self.key.open_in_place(nonce(counter), Aad::from(&*head), body).ok()?;
        // Only authentic packets may move the window.
        self.mark(counter);
        Some((kind, plain))
    }

    fn slot(counter: u64) -> (usize, u64) {
        let bit = counter % WINDOW;
        ((bit / 64) as usize, 1 << (bit % 64))
    }

    fn is_repeat(&self, counter: u64) -> bool {
        if counter > self.highest {
            return false;
        }
        let (i, bit) = Self::slot(counter);
        self.highest - counter >= WINDOW || self.seen[i] & bit != 0
    }

    fn mark(&mut self, counter: u64) {
        if counter > self.highest {
            if counter - self.highest >= WINDOW {
                self.seen = [0; 16];
            } else {
                for c in self.highest + 1..=counter {
                    let (i, bit) = Self::slot(c);
                    self.seen[i] &= !bit;
                }
            }
            self.highest = counter;
        }
        let (i, bit) = Self::slot(counter);
        self.seen[i] |= bit;
        self.received += 1;
    }

    /// Packets (expected, received) since the last call.
    pub fn take_report(&mut self) -> (u32, u32) {
        let now = (self.highest, self.received);
        let was = std::mem::replace(&mut self.reported, now);
        ((now.0 - was.0) as u32, (now.1 - was.1) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: [u8; 16] = [7; 16];

    fn sealed(s: &mut Sealer, body: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        s.seal(Kind::Video, &[body], &mut out);
        out
    }

    #[test]
    fn round_trip_and_tamper() {
        let (mut s, mut o) = (Sealer::new(&K, 5), Opener::new(&K, 5));
        let p = sealed(&mut s, b"hello");
        for i in 0..p.len() {
            let mut bad = p.clone();
            bad[i] ^= 1;
            assert!(o.open(&mut bad).is_none(), "byte {i} isn't protected");
        }
        assert_eq!(o.open(&mut p.clone()), Some((Kind::Video, &b"hello"[..])));
        assert!(o.open(&mut p.clone()).is_none(), "repeat accepted");
        assert!(Opener::new(&K, 6).open(&mut p.clone()).is_none());
        assert!(Opener::new(&[8; 16], 5).open(&mut p.clone()).is_none());
    }

    #[test]
    fn reordering_is_fine_but_old_packets_are_not() {
        let (mut s, mut o) = (Sealer::new(&K, 1), Opener::new(&K, 1));
        let all: Vec<_> = (0..3000).map(|_| sealed(&mut s, b"x")).collect();
        assert!(o.open(&mut all[10].clone()).is_some());
        assert!(o.open(&mut all[3].clone()).is_some());
        assert!(o.open(&mut all[3].clone()).is_none());
        assert!(o.open(&mut all[900].clone()).is_some());
        assert!(o.open(&mut all[4].clone()).is_some());
        assert!(o.open(&mut all[2999].clone()).is_some());
        assert!(o.open(&mut all[5].clone()).is_none());
        assert!(o.open(&mut all[2500].clone()).is_some());
    }

    #[test]
    fn counts_loss() {
        let (mut s, mut o) = (Sealer::new(&K, 1), Opener::new(&K, 1));
        for i in 0..100 {
            let mut p = sealed(&mut s, b"x");
            if i % 10 != 0 {
                o.open(&mut p);
            }
        }
        assert_eq!(o.take_report(), (100, 90));
        assert_eq!(o.take_report(), (0, 0));
    }

    #[test]
    fn junk_never_panics() {
        let mut o = Opener::new(&K, 1);
        for n in 0..200 {
            o.open(&mut vec![PACKET_MAGIC; n]);
            assert!(postcard::from_bytes::<Up>(&vec![0xFF; n]).is_err());
        }
    }
}
