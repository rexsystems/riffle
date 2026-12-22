//! Plays the stream's sound with a small, self-correcting buffer.

use anyhow::{Context, Result};
use cpal::{
    BufferSize, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use riffle_media::audio::{CHUNK, Decoder, RATE, Resampler};
use riffle_proto::packet::Audio;
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::Duration,
};

/// Sound kept ready before playing starts. Wi-Fi delivers in bursts, so this
/// grows every time it wasn't enough.
const TARGET_MS: usize = 30;
const MAX_TARGET_MS: usize = 80;
/// This far above the target the sound would lag behind the picture: skip.
const SPARE_MS: usize = 60;

/// The two computers' sound cards never run at exactly the same speed. Plays a
/// touch slower or faster so the buffer neither runs dry nor grows.
#[derive(Default)]
struct Pace {
    levels: usize,
    count: usize,
}

impl Pace {
    /// Takes the buffer's level; every 100 ms says how many samples to add.
    fn adjust(&mut self, level_ms: usize, target_ms: usize, rate: u32) -> Option<i32> {
        self.levels += level_ms;
        self.count += 1;
        if self.count < 10 {
            return None;
        }
        let level = self.levels as f32 / self.count as f32;
        *self = Self::default();
        let off = ((target_ms as f32 - level) / TARGET_MS as f32).clamp(-1.0, 1.0);
        Some((off * 0.005 * rate as f32 / 10.0).round() as i32)
    }
}

/// Interleaved samples on their way to the speakers.
struct Buffer {
    samples: VecDeque<f32>,
    playing: bool,
    /// Samples per millisecond, all channels.
    per_ms: usize,
    channels: usize,
    target_ms: usize,
}

impl Buffer {
    fn new(rate: u32, channels: u16) -> Self {
        Self { samples: VecDeque::new(), playing: false, per_ms: rate as usize * channels as usize / 1000, channels: channels as usize, target_ms: TARGET_MS }
    }

    fn push(&mut self, s: &[f32]) {
        self.samples.extend(s);
        if self.samples.len() > (self.target_ms + SPARE_MS) * self.per_ms {
            let extra = self.samples.len() - self.target_ms * self.per_ms;
            self.samples.drain(..extra - extra % self.channels);
        }
    }

    fn pull(&mut self, out: &mut [f32]) {
        self.playing |= self.samples.len() >= self.target_ms * self.per_ms;
        if !self.playing {
            return out.fill(0.0);
        }
        let n = out.len().min(self.samples.len());
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = s;
        }
        if n < out.len() {
            // Ran dry: collect a cushion again instead of crackling along.
            out[n..].fill(0.0);
            self.playing = false;
            self.target_ms = (self.target_ms + 10).min(MAX_TARGET_MS);
        }
    }
}

/// Puts packets in order and fills single gaps from the copy in the next one.
struct Unpacker {
    decoder: Decoder,
    last: Option<u32>,
}

impl Unpacker {
    /// Decoded stereo at 48 kHz.
    fn take(&mut self, p: &Audio, out: &mut Vec<f32>) {
        let missing = match self.last {
            // Late or repeated.
            Some(last) if p.seq <= last => return,
            Some(last) => p.seq - last - 1,
            None => 0,
        };
        self.last = Some(p.seq);
        if (1..=8).contains(&missing) {
            out.resize(out.len() + (missing as usize - 1) * CHUNK * 2, 0.0);
            if !p.previous.is_empty() {
                let _ = self.decoder.decode(&p.previous, out);
            }
        }
        let _ = self.decoder.decode(&p.data, out);
    }
}

/// Runs until `packets` closes. Follows the default device when it changes.
pub fn play(packets: &mpsc::Receiver<Audio>) {
    let mut unpacker = match Decoder::new() {
        Ok(decoder) => Unpacker { decoder, last: None },
        Err(e) => return log::warn!("no sound: {e:#}"),
    };
    loop {
        match play_on_device(packets, &mut unpacker) {
            Ok(()) => return,
            Err(e) => log::info!("sound output: {e:#}"),
        }
        // Don't let packets pile up while there is no device.
        let until = std::time::Instant::now() + Duration::from_secs(1);
        while std::time::Instant::now() < until {
            match packets.recv_timeout(Duration::from_millis(100)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                _ => continue,
            }
        }
    }
}

fn play_on_device(packets: &mpsc::Receiver<Audio>, unpacker: &mut Unpacker) -> Result<()> {
    let device = cpal::default_host().default_output_device().context("no speakers or headphones")?;
    let config = device.default_output_config()?;
    let (rate, channels) = (config.sample_rate(), config.channels());
    let buffer = Arc::new(Mutex::new(Buffer::new(rate, channels)));
    let mut resampler = Resampler::new((RATE, 2), (rate, channels))?;
    let mut pace = Pace::default();
    let broken = Arc::new(AtomicBool::new(false));

    let open = |buffer_size| {
        let (b, broken) = (buffer.clone(), broken.clone());
        device.build_output_stream(
            StreamConfig { channels, sample_rate: rate, buffer_size },
            move |out: &mut [f32], _: &_| b.lock().unwrap_or_else(|e| e.into_inner()).pull(out),
            move |e| {
                log::debug!("sound output: {e}");
                if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated) {
                    broken.store(true, Relaxed);
                }
            },
            None,
        )
    };
    let stream = open(BufferSize::Fixed(rate / 64)).or_else(|_| open(BufferSize::Default))?;
    stream.play()?;
    log::info!("sound: {rate} Hz, {channels} channels");
    let (mut pcm, mut converted) = (vec![], vec![]);
    while !broken.load(Relaxed) {
        let p = match packets.recv_timeout(Duration::from_millis(200)) {
            Ok(p) => p,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        pcm.clear();
        unpacker.take(&p, &mut pcm);
        converted.clear();
        resampler.run(&pcm, &mut converted);
        let mut b = buffer.lock().unwrap_or_else(|e| e.into_inner());
        b.push(&converted);
        let (level, target, playing) = (b.samples.len() / b.per_ms, b.target_ms, b.playing);
        drop(b);
        if playing && let Some(extra) = pace.adjust(level, target, rate) {
            resampler.stretch(extra, rate as i32 / 10);
        }
    }
    anyhow::bail!("the device changed")
}

/// Joins a playing thread to its packet queue.
pub fn spawn() -> Result<mpsc::SyncSender<Audio>> {
    let (tx, rx) = mpsc::sync_channel(32);
    thread::Builder::new().name("sound".into()).spawn(move || play(&rx))?;
    Ok(tx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use riffle_media::audio::Encoder;

    #[test]
    fn buffer_waits_plays_and_catches_up() {
        let mut b = Buffer::new(48_000, 2);
        let mut out = [9.0; 960];
        b.push(&[0.5; 960]);
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0.0), "too early");
        b.push(&[0.5; 960 * 2]);
        b.pull(&mut out);
        assert!(out.iter().all(|s| *s == 0.5));
        b.push(&[0.5; 960 * 20]);
        assert_eq!(b.samples.len(), TARGET_MS * 96);
        for _ in 0..4 {
            b.pull(&mut out);
        }
        assert!(!b.playing && out.iter().all(|s| *s == 0.0), "ran dry");
    }

    #[test]
    fn keeps_up_with_a_faster_sound_card() {
        // The speakers take 0.2 % more than the host sends.
        let mut b = Buffer::new(48_000, 2);
        let mut r = Resampler::new((RATE, 2), (48_000, 2)).unwrap();
        let (mut pace, mut owed, mut dry) = (Pace::default(), 0.0, 0);
        for i in 0..6000 {
            let mut out = vec![];
            r.run(&[0.5; CHUNK * 2], &mut out);
            b.push(&out);
            if b.playing && let Some(extra) = pace.adjust(b.samples.len() / b.per_ms, b.target_ms, 48_000) {
                r.stretch(extra, 4800);
            }
            owed += CHUNK as f64 * 1.002;
            let mut speaker = vec![0.0; owed as usize * 2];
            owed -= owed.floor();
            let was = b.playing;
            b.pull(&mut speaker);
            dry += (was && !b.playing) as u32;
            assert!(i < 100 || b.samples.len() < 60 * b.per_ms);
        }
        assert_eq!(dry, 0);
    }

    #[test]
    fn a_lost_packet_is_not_heard() {
        let mut e = Encoder::new(128).unwrap();
        let mut u = Unpacker { decoder: Decoder::new().unwrap(), last: None };
        let (mut previous, mut out) = (vec![], vec![]);
        for seq in 1..=20u32 {
            let data = e.encode(&[0.1; CHUNK * 2]).unwrap();
            let p = Audio { seq, data: data.clone(), previous: std::mem::replace(&mut previous, data) };
            if seq != 10 {
                u.take(&p, &mut out);
                u.take(&p, &mut out);
            }
        }
        // The decoder may hold back its start, nothing else.
        assert!(out.len() >= 19 * CHUNK * 2 && out.len() <= 20 * CHUNK * 2, "{}", out.len());
    }
}
