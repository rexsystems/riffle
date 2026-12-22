//! Sound: what the host's speakers play, as Opus, back to samples.
//!
//! Everything is 48 kHz stereo in 10 ms chunks between the two computers.

use crate::ff::{self as w, Codec, Frame, Packet, check};
use anyhow::{Result, ensure};
use ffmpeg_sys_next as ff;
use std::ptr::null_mut;

pub const RATE: u32 = 48_000;
/// Sample pairs per chunk.
pub const CHUNK: usize = 480;

fn stereo() -> ff::AVChannelLayout {
    // SAFETY: a zeroed layout is the documented "unset" value.
    unsafe {
        let mut l = std::mem::zeroed();
        ff::av_channel_layout_default(&mut l, 2);
        l
    }
}

pub struct Encoder {
    codec: Codec,
    packet: Packet,
    pts: i64,
}

impl Encoder {
    pub fn new(kbps: u32) -> Result<Self> {
        w::init();
        let mut codec = Codec::encoder("libopus")?;
        let c = codec.raw();
        c.sample_rate = RATE as i32;
        c.sample_fmt = ff::AVSampleFormat::AV_SAMPLE_FMT_FLT;
        c.ch_layout = stereo();
        c.bit_rate = kbps as i64 * 1000;
        c.time_base = ff::AVRational { num: 1, den: RATE as i32 };
        codec.open(&[("application", "lowdelay"), ("frame_duration", "10"), ("vbr", "on")])?;
        ensure!(codec.raw().frame_size == CHUNK as i32, "unexpected Opus frame size");
        Ok(Self { codec, packet: Packet::new(), pts: 0 })
    }

    /// Takes one [`CHUNK`] of interleaved stereo.
    pub fn encode(&mut self, samples: &[f32]) -> Result<Vec<u8>> {
        ensure!(samples.len() == CHUNK * 2);
        let mut f = Frame::new();
        let r = f.raw_mut();
        r.format = ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32;
        r.ch_layout = stereo();
        r.sample_rate = RATE as i32;
        r.nb_samples = CHUNK as i32;
        r.pts = self.pts;
        self.pts += CHUNK as i64;
        // SAFETY: the buffer is allocated for CHUNK stereo f32 samples.
        unsafe {
            check("allocating sound", ff::av_frame_get_buffer(f.as_ptr(), 0))?;
            std::ptr::copy_nonoverlapping(samples.as_ptr(), f.raw().data[0].cast::<f32>(), samples.len());
        }
        let mut out = vec![];
        self.codec.encode(&f, &mut self.packet, |p| out.extend_from_slice(p.data()))?;
        Ok(out)
    }
}

pub struct Decoder {
    codec: Codec,
}

impl Decoder {
    pub fn new() -> Result<Self> {
        w::init();
        // SAFETY: lookup by id.
        let mut codec = Codec::new(unsafe { ff::avcodec_find_decoder(ff::AVCodecID::AV_CODEC_ID_OPUS) })?;
        let c = codec.raw();
        c.sample_rate = RATE as i32;
        c.ch_layout = stereo();
        codec.open(&[])?;
        Ok(Self { codec })
    }

    /// Appends interleaved stereo to `out`.
    pub fn decode(&mut self, data: &[u8], out: &mut Vec<f32>) -> Result<()> {
        self.codec.decode(&Packet::from_data(data)?, |f| {
            let r = f.raw();
            let n = r.nb_samples.max(0) as usize;
            // SAFETY: the format says how the n samples per channel are stored.
            unsafe {
                let ch = r.ch_layout.nb_channels;
                if r.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32 && ch == 2 {
                    let l = std::slice::from_raw_parts(r.data[0].cast::<f32>(), n);
                    let right = std::slice::from_raw_parts(r.data[1].cast::<f32>(), n);
                    out.extend(l.iter().zip(right).flat_map(|(a, b)| [*a, *b]));
                } else if r.format == ff::AVSampleFormat::AV_SAMPLE_FMT_FLT as i32 && ch == 2 {
                    out.extend_from_slice(std::slice::from_raw_parts(r.data[0].cast::<f32>(), n * 2));
                } else if r.format == ff::AVSampleFormat::AV_SAMPLE_FMT_S16 as i32 && ch == 2 {
                    out.extend(std::slice::from_raw_parts(r.data[0].cast::<i16>(), n * 2).iter().map(|s| *s as f32 / 32768.0));
                }
            }
        })
    }
}

/// Interleaved f32 from one rate and channel count to another.
pub struct Resampler {
    ctx: *mut ff::SwrContext,
    from: usize,
    to: usize,
}

// SAFETY: only used through its owner.
unsafe impl Send for Resampler {}

impl Resampler {
    pub fn new(from: (u32, u16), to: (u32, u16)) -> Result<Self> {
        let mut ctx = null_mut();
        // SAFETY: swr_alloc_set_opts2 copies both layouts.
        unsafe {
            let (mut a, mut b): (ff::AVChannelLayout, ff::AVChannelLayout) = (std::mem::zeroed(), std::mem::zeroed());
            ff::av_channel_layout_default(&mut a, from.1.into());
            ff::av_channel_layout_default(&mut b, to.1.into());
            let f32_ = ff::AVSampleFormat::AV_SAMPLE_FMT_FLT;
            let r = ff::swr_alloc_set_opts2(&mut ctx, &b, f32_, to.0 as i32, &a, f32_, from.0 as i32, 0, null_mut());
            check("preparing sound", r)?;
            let me = Self { ctx, from: from.1 as usize, to: to.1 as usize };
            check("preparing sound", ff::swr_init(ctx))?;
            Ok(me)
        }
    }

    /// Makes the next `over` samples `extra` longer, or shorter if negative.
    /// Up to about half a percent nobody hears.
    pub fn stretch(&mut self, extra: i32, over: i32) {
        // SAFETY: valid context; a failure leaves the speed as it was.
        let r = unsafe { ff::swr_set_compensation(self.ctx, extra, over) };
        if r < 0 {
            log::debug!("sound speed: {}", w::message(r));
        }
    }

    pub fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let n = (input.len() / self.from) as i32;
        // SAFETY: `out` is grown to what FFmpeg says it needs at most, and cut
        // to what it wrote.
        unsafe {
            let room = ff::swr_get_out_samples(self.ctx, n).max(0) as usize;
            let start = out.len();
            out.resize(start + room * self.to, 0.0);
            let mut dst = out.as_mut_ptr().add(start).cast::<u8>();
            let mut src = input.as_ptr().cast::<u8>();
            let got = ff::swr_convert(self.ctx, (&raw mut dst).cast(), room as i32, (&raw mut src).cast(), n);
            out.truncate(start + got.max(0) as usize * self.to);
        }
    }
}

impl Drop for Resampler {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { ff::swr_free(&mut self.ctx) }
    }
}

/// Records what the default speakers play until `sink` returns false. Returns
/// early with an error when the sound device goes away; just call it again.
#[cfg(target_os = "linux")]
pub fn record_speakers(mut sink: impl FnMut(&[f32]) -> bool + Send + 'static) -> Result<()> {
    use anyhow::anyhow;
    use libpulse_binding::{def::BufferAttr, sample, stream::Direction};
    use libpulse_simple_binding::Simple;
    let spec = sample::Spec { format: sample::Format::FLOAT32NE, channels: 2, rate: RATE };
    const BYTES: usize = CHUNK * 2 * 4;
    let attr = BufferAttr { maxlength: u32::MAX, tlength: u32::MAX, prebuf: u32::MAX, minreq: u32::MAX, fragsize: BYTES as u32 };
    // PipeWire answers to this name as well.
    let pulse = Simple::new(None, "Riffle", Direction::Record, Some("@DEFAULT_MONITOR@"), "Game sound", &spec, None, Some(&attr))
        .map_err(|e| anyhow!("no sound server: {e}"))?;
    let mut bytes = [0u8; BYTES];
    loop {
        pulse.read(&mut bytes).map_err(|e| anyhow!("recording stopped: {e}"))?;
        let samples: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_ne_bytes(*b)).collect();
        if !sink(&samples) {
            return Ok(());
        }
    }
}

#[cfg(windows)]
pub fn record_speakers(mut sink: impl FnMut(&[f32]) -> bool + Send + 'static) -> Result<()> {
    use anyhow::{Context, bail};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::{sync::mpsc, time::Duration};
    let device = cpal::default_host().default_output_device().context("no speakers")?;
    let config = device.default_output_config()?;
    let format = (config.sample_rate(), config.channels());
    let mut resample = Resampler::new(format, (RATE, 2))?;
    let (tx, rx) = mpsc::sync_channel::<Option<Vec<f32>>>(64);
    let failed = tx.clone();
    // An input stream on an output device is WASAPI loopback.
    let stream = device.build_input_stream(
        config.config(),
        move |s: &[f32], _: &_| {
            let _ = tx.try_send(Some(s.to_vec()));
        },
        move |e| {
            log::debug!("sound capture: {e}");
            let _ = failed.try_send(None);
        },
        None,
    )?;
    stream.play()?;
    let mut have = vec![];
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Some(s)) => resample.run(&s, &mut have),
            Ok(None) => bail!("the sound device changed"),
            // Loopback is quiet while nothing plays; check if we should go on.
            Err(mpsc::RecvTimeoutError::Timeout) => have.resize(CHUNK * 2, 0.0),
            Err(mpsc::RecvTimeoutError::Disconnected) => bail!("the sound device went away"),
        }
        while have.len() >= CHUNK * 2 {
            if !sink(&have[..CHUNK * 2]) {
                return Ok(());
            }
            have.drain(..CHUNK * 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize) -> Vec<f32> {
        (0..n).flat_map(|i| [(i as f32 * 0.0576).sin() * 0.5, (i as f32 * 0.0288).sin() * 0.25]).collect()
    }

    #[test]
    fn opus_round_trip() {
        let (mut e, mut d) = (Encoder::new(192).unwrap(), Decoder::new().unwrap());
        let input = tone(CHUNK * 50);
        let (mut out, mut bytes) = (vec![], 0);
        for c in input.chunks(CHUNK * 2) {
            let p = e.encode(c).unwrap();
            bytes += p.len();
            d.decode(&p, &mut out).unwrap();
        }
        assert!(bytes > 0 && bytes < 50 * 500, "{bytes} bytes");
        assert!(out.len() >= CHUNK * 2 * 48, "{} samples", out.len());
        // Same signal, a little later.
        let (a, b) = (&input[CHUNK * 20..], &out[CHUNK * 20..]);
        let best = (0..500)
            .map(|lag| a.iter().zip(&b[lag * 2..]).step_by(2).take(4000).map(|(x, y)| (x - y).powi(2)).sum::<f32>() / 4000.0)
            .fold(f32::MAX, f32::min);
        assert!(best < 0.002, "error {best}");
    }

    #[test]
    fn resamples() {
        let mut r = Resampler::new((44_100, 1), (48_000, 2)).unwrap();
        let mut out = vec![];
        for _ in 0..100 {
            r.run(&[0.25; 441], &mut out);
        }
        assert!((out.len() as i32 / 2 - 48_000).abs() < 100, "{}", out.len());
        assert!((out[10_000] - 0.25).abs() < 0.12);
    }

    #[test]
    fn stretches() {
        let mut r = Resampler::new((48_000, 2), (48_000, 2)).unwrap();
        let mut out = vec![];
        for _ in 0..10 {
            r.stretch(240, 48_000);
            for _ in 0..100 {
                r.run(&[0.25; 960], &mut out);
            }
        }
        let extra = out.len() as i32 / 2 - 480_000;
        assert!((2200..2600).contains(&extra), "{extra}");
    }
}
