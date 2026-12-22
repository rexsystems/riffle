//! Splits encoded frames into packets with parity, and puts them back together.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub const VIDEO_HEADER: usize = 26;
const MAX_SHARDS: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoHeader {
    pub frame: u32,
    /// Most recent keyframe, so a client that missed all of it finds out.
    pub last_key: u32,
    pub len: u32,
    pub index: u16,
    pub data: u16,
    pub parity: u16,
    pub size: u16,
    /// Time from the moment the picture was captured until it was encoded.
    pub host_us: u32,
    pub key: bool,
}

impl VideoHeader {
    pub fn encode(&self) -> [u8; VIDEO_HEADER] {
        let mut b = [0; VIDEO_HEADER];
        b[0..4].copy_from_slice(&self.frame.to_be_bytes());
        b[4..8].copy_from_slice(&self.last_key.to_be_bytes());
        b[8..12].copy_from_slice(&self.len.to_be_bytes());
        b[12..14].copy_from_slice(&self.index.to_be_bytes());
        b[14..16].copy_from_slice(&self.data.to_be_bytes());
        b[16..18].copy_from_slice(&self.parity.to_be_bytes());
        b[18..20].copy_from_slice(&self.size.to_be_bytes());
        b[20..24].copy_from_slice(&self.host_us.to_be_bytes());
        b[24] = self.key as u8;
        b
    }

    pub fn decode(b: &[u8]) -> Option<(Self, &[u8])> {
        if b.len() < VIDEO_HEADER {
            return None;
        }
        let (h, body) = b.split_at(VIDEO_HEADER);
        let u32_at = |i: usize| u32::from_be_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let u16_at = |i: usize| u16::from_be_bytes([h[i], h[i + 1]]);
        let v = Self {
            frame: u32_at(0),
            last_key: u32_at(4),
            len: u32_at(8),
            index: u16_at(12),
            data: u16_at(14),
            parity: u16_at(16),
            size: u16_at(18),
            host_us: u32_at(20),
            key: h[24] & 1 != 0,
        };
        let (data, parity, size) = (v.data as usize, v.parity as usize, v.size as usize);
        let sane = data > 0
            && data + parity <= MAX_SHARDS
            && (v.index as usize) < data + parity
            && size > 0
            && size % 2 == 0
            && size == body.len()
            && (v.len as usize) <= data * size
            && (v.len as usize) > (data - 1) * size;
        sane.then_some((v, body))
    }
}

/// Splits one encoded frame into equally sized shards followed by parity.
pub struct Packetizer {
    frame: u32,
    last_key: u32,
}

pub struct Shards<'a> {
    header: VideoHeader,
    frame: &'a [u8],
    tail: Vec<u8>,
    parity: Vec<Vec<u8>>,
}

impl Default for Packetizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Packetizer {
    pub fn new() -> Self {
        Self { frame: 0, last_key: 0 }
    }

    /// Number of the most recent keyframe.
    pub fn last_key(&self) -> u32 {
        self.last_key
    }

    /// `parity_permille` is the share of extra packets that can be lost without
    /// losing the frame.
    pub fn split<'a>(&mut self, frame: &'a [u8], key: bool, host_us: u32, shard_size: u16, parity_permille: u32) -> Shards<'a> {
        self.frame += 1;
        if key {
            self.last_key = self.frame;
        }
        let size = shard_size as usize;
        let data = frame.len().div_ceil(size).clamp(1, MAX_SHARDS / 2);
        let parity = if parity_permille == 0 { 0 } else { (data * parity_permille as usize).div_ceil(1000).clamp(1, MAX_SHARDS / 2) };
        let mut tail = frame[(data - 1) * size..].to_vec();
        tail.resize(size, 0);
        // Only fails for impossible counts and sizes, which are ruled out above.
        let parity = if parity == 0 {
            vec![]
        } else {
            let shards = (0..data - 1).map(|i| &frame[i * size..(i + 1) * size]).chain([&tail[..]]);
            reed_solomon_simd::encode(data, parity, shards).unwrap_or_default()
        };
        let header = VideoHeader {
            frame: self.frame,
            last_key: self.last_key,
            len: frame.len() as u32,
            index: 0,
            data: data as u16,
            parity: parity.len() as u16,
            size: shard_size,
            host_us,
            key,
        };
        Shards { header, frame, tail, parity }
    }
}

impl Shards<'_> {
    pub fn iter(&self) -> impl Iterator<Item = ([u8; VIDEO_HEADER], &[u8])> {
        let (data, size) = (self.header.data as usize, self.header.size as usize);
        (0..data + self.parity.len()).map(move |i| {
            let body = if i + 1 < data {
                &self.frame[i * size..(i + 1) * size]
            } else if i + 1 == data {
                &self.tail[..]
            } else {
                &self.parity[i - data][..]
            };
            (VideoHeader { index: i as u16, ..self.header }.encode(), body)
        })
    }

    pub fn count(&self) -> usize {
        self.header.data as usize + self.parity.len()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub number: u32,
    pub key: bool,
    pub host_us: u32,
    pub data: Vec<u8>,
    /// First packet in, to last needed packet in.
    pub spread: Duration,
    /// Rebuilt from parity.
    pub repaired: bool,
}

struct Partial {
    header: VideoHeader,
    shards: Vec<Option<Box<[u8]>>>,
    have: usize,
    since: Instant,
    done: Option<Frame>,
}

impl Partial {
    fn finish(&mut self, now: Instant) {
        let h = self.header;
        let (data, size) = (h.data as usize, h.size as usize);
        let missing = self.shards[..data].iter().any(Option::is_none);
        if missing {
            let (orig, rec) = self.shards.split_at(data);
            let pick = |s: &[Option<Box<[u8]>>]| s.iter().enumerate().filter_map(|(i, s)| s.clone().map(|s| (i, s))).collect::<Vec<_>>();
            match reed_solomon_simd::decode(data, h.parity as usize, pick(orig), pick(rec)) {
                Ok(found) => {
                    for (i, s) in found {
                        self.shards[i] = Some(s.into());
                    }
                }
                Err(_) => return,
            }
        }
        let mut out = Vec::with_capacity(data * size);
        for s in &self.shards[..data] {
            out.extend_from_slice(s.as_deref().unwrap_or_default());
        }
        out.truncate(h.len as usize);
        self.shards = Vec::new();
        self.done = Some(Frame {
            number: h.frame,
            key: h.key,
            host_us: h.host_us,
            data: out,
            spread: now.duration_since(self.since),
            repaired: missing,
        });
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Frame(Frame),
    /// Ask the host for a keyframe, naming this frame as lost.
    Lost(u32),
}

/// How long a gap may be plain reordering, counted from the first packet of a
/// later frame.
const GRACE: Duration = Duration::from_millis(6);
/// Pause between repeated keyframe requests.
const ASK_AGAIN: Duration = Duration::from_millis(80);
const MAX_PENDING: usize = 64;

/// Collects packets and hands out complete frames in order.
pub struct Reassembler {
    pending: BTreeMap<u32, Partial>,
    /// Next frame to hand out; `None` while waiting for a keyframe.
    next: Option<u32>,
    /// Everything up to here is given up on or handed out.
    floor: u32,
    newest: u32,
    last_key: u32,
    asked: Option<Instant>,
    pub lost_frames: u64,
    pub repaired_frames: u64,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self { pending: BTreeMap::new(), next: None, floor: 0, newest: 0, last_key: 0, asked: None, lost_frames: 0, repaired_frames: 0 }
    }

    pub fn push(&mut self, packet: &[u8], now: Instant) {
        let Some((h, body)) = VideoHeader::decode(packet) else { return };
        self.newest = self.newest.max(h.frame);
        self.last_key = self.last_key.max(h.last_key);
        if h.frame <= self.floor {
            return;
        }
        let p = self.pending.entry(h.frame).or_insert_with(|| Partial {
            header: h,
            shards: vec![None; h.data as usize + h.parity as usize],
            have: 0,
            since: now,
            done: None,
        });
        let same = (p.header.data, p.header.parity, p.header.size, p.header.len) == (h.data, h.parity, h.size, h.len);
        if p.done.is_some() || !same || p.shards[h.index as usize].is_some() {
            return;
        }
        p.shards[h.index as usize] = Some(body.into());
        p.have += 1;
        if p.have >= h.data as usize {
            p.finish(now);
        }
        while self.pending.len() > MAX_PENDING {
            self.pending.pop_first();
        }
    }

    /// Starts over from the next keyframe, e.g. when the decoder gave up.
    pub fn restart(&mut self) {
        if let Some(n) = self.next.take() {
            self.floor = self.floor.max(n);
        }
    }

    /// True once packets of a frame after `n` have been around for [`GRACE`].
    fn overdue(&self, n: u32, now: Instant) -> bool {
        self.pending.range(n + 1..).any(|(_, p)| now.duration_since(p.since) >= GRACE)
    }

    fn deliver(&mut self, n: u32) -> Option<Event> {
        let f = self.pending.remove(&n)?.done?;
        self.pending = self.pending.split_off(&(n + 1));
        self.floor = n;
        self.next = Some(n + 1);
        self.asked = None;
        self.repaired_frames += f.repaired as u64;
        Some(Event::Frame(f))
    }

    /// Next thing to do, if any. Call until it returns `None`, after every
    /// packet and every few milliseconds.
    pub fn poll(&mut self, now: Instant) -> Option<Event> {
        if let Some(n) = self.next {
            if self.pending.get(&n).is_some_and(|p| p.done.is_some()) {
                return self.deliver(n);
            }
            if !self.overdue(n, now) {
                return None;
            }
            self.next = None;
            self.lost_frames += 1;
            self.pending.remove(&n);
            self.floor = n;
        }
        // Waiting for a keyframe: the newest complete one wins.
        let key = self.pending.iter().rev().find(|(_, p)| p.done.as_ref().is_some_and(|f| f.key)).map(|(n, _)| *n);
        if let Some(n) = key {
            return self.deliver(n);
        }
        // A keyframe may still be on its way in; don't ask for another one yet.
        let arriving = self.last_key > self.floor && !self.overdue(self.last_key, now);
        let wait = self.asked.is_some_and(|t| now.duration_since(t) < ASK_AGAIN);
        if self.newest == 0 || arriving || wait {
            return None;
        }
        self.asked = Some(now);
        Some(Event::Lost(self.floor.max(self.last_key)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};

    fn packets(p: &mut Packetizer, data: &[u8], key: bool, parity: u32) -> Vec<Vec<u8>> {
        p.split(data, key, 1234, 512, parity).iter().map(|(h, b)| [&h[..], b].concat()).collect()
    }

    fn body(n: usize, seed: u8) -> Vec<u8> {
        (0..n).map(|i| (i as u8).wrapping_mul(31) ^ seed).collect()
    }

    fn frame(e: Option<Event>) -> Frame {
        match e {
            Some(Event::Frame(f)) => f,
            other => panic!("expected a frame, got {other:?}"),
        }
    }

    #[test]
    fn every_size_round_trips() {
        let now = Instant::now();
        for n in [1, 2, 511, 512, 513, 1024, 5000, 700_001] {
            let (mut p, mut r) = (Packetizer::new(), Reassembler::new());
            let data = body(n, 3);
            for k in packets(&mut p, &data, true, 50) {
                r.push(&k, now);
            }
            let f = frame(r.poll(now));
            assert_eq!(f.data, data);
            assert!(!f.repaired && f.key && f.host_us == 1234);
            assert_eq!(r.poll(now), None);
        }
    }

    #[test]
    fn parity_repairs_loss_in_any_order() {
        let now = Instant::now();
        let mut rng = StdRng::seed_from_u64(1);
        for _ in 0..200 {
            let (mut p, mut r) = (Packetizer::new(), Reassembler::new());
            let data = body(rng.random_range(1..60_000), 9);
            let mut all = packets(&mut p, &data, true, 200);
            let lost = all.len() - data.len().div_ceil(512);
            all.shuffle(&mut rng);
            all.truncate(all.len() - lost);
            for k in &all {
                r.push(k, now);
            }
            assert_eq!(frame(r.poll(now)).data, data);
        }
    }

    #[test]
    fn a_lost_frame_asks_for_a_keyframe_and_recovers() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let (mut p, mut r) = (Packetizer::new(), Reassembler::new());
        let mut send = |r: &mut Reassembler, key, lose: bool, at| {
            for k in packets(&mut p, &body(2000, 1), key, 0) {
                if !lose {
                    r.push(&k, at);
                }
            }
        };
        send(&mut r, true, false, t0);
        assert_eq!(frame(r.poll(t0)).number, 1);
        send(&mut r, false, true, ms(16)); // 2 vanishes
        send(&mut r, false, false, ms(32)); // 3 arrives
        assert_eq!(r.poll(ms(33)), None, "may still be reordering");
        assert_eq!(r.poll(ms(39)), Some(Event::Lost(2)));
        assert_eq!(r.poll(ms(40)), None, "asks once");
        send(&mut r, true, true, ms(48)); // the keyframe, 4, vanishes as well
        send(&mut r, false, false, ms(64)); // 5 mentions it
        assert_eq!(r.poll(ms(130)), Some(Event::Lost(4)), "names the lost keyframe");
        send(&mut r, true, false, ms(144));
        let f = frame(r.poll(ms(144)));
        assert_eq!((f.number, f.key), (6, true));
        send(&mut r, false, false, ms(160));
        assert_eq!(frame(r.poll(ms(160))).number, 7);
        assert_eq!(r.lost_frames, 1);
    }

    #[test]
    fn late_joiner_asks_right_away() {
        let t0 = Instant::now();
        let (mut p, mut r) = (Packetizer::new(), Reassembler::new());
        packets(&mut p, &body(900, 1), true, 0);
        for _ in 0..2 {
            for k in packets(&mut p, &body(900, 1), false, 0) {
                r.push(&k, t0);
            }
        }
        assert_eq!(r.poll(t0 + GRACE), Some(Event::Lost(1)));
    }

    #[test]
    fn random_network_only_yields_correct_frames() {
        let mut rng = StdRng::seed_from_u64(7);
        let (mut p, mut r) = (Packetizer::new(), Reassembler::new());
        let mut now = Instant::now();
        let (mut want_key, mut shown, mut last) = (true, 0, 0);
        for n in 1..=3000u32 {
            let data = body(rng.random_range(100..9000), n as u8);
            let key = std::mem::take(&mut want_key);
            let mut ks = packets(&mut p, &data, key, 50);
            if rng.random_bool(0.1) {
                ks.shuffle(&mut rng);
            }
            for k in ks {
                if !rng.random_bool(0.03) {
                    r.push(&k, now);
                }
            }
            for step in 0..2 {
                now += Duration::from_millis(8 * step);
                while let Some(e) = r.poll(now) {
                    match e {
                        Event::Frame(f) => {
                            assert!(f.key || f.number == last + 1, "skipped a reference");
                            assert_eq!(f.data, body(f.data.len(), f.number as u8));
                            last = f.number;
                            shown += 1;
                        }
                        Event::Lost(l) => want_key |= l >= p.last_key(),
                    }
                }
            }
            now += Duration::from_millis(8);
        }
        assert!(shown > 1800, "only {shown} of 3000 frames shown at 3% loss");
    }

    #[test]
    fn junk_headers() {
        let mut rng = StdRng::seed_from_u64(3);
        let mut r = Reassembler::new();
        for _ in 0..20_000 {
            let n = rng.random_range(0..80);
            let b: Vec<u8> = (0..n).map(|_| rng.random_range(0..4)).collect();
            r.push(&b, Instant::now());
            r.poll(Instant::now());
        }
    }
}
