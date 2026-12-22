//! Screen pictures in, compressed video out, with as little waiting as possible.

use crate::{
    capture::{self, Next, Options, Source, Upload},
    ff::{self as w, Codec, Frame, Packet},
    scale::ToNv12,
};
use anyhow::{Context, Result, anyhow};
use ffmpeg_sys_next as ff;
use riffle_proto::msg::{self, StreamRequest};
use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Family {
    Nvenc,
    #[cfg_attr(not(windows), allow(dead_code))]
    Amf,
    Qsv,
    #[cfg_attr(windows, allow(dead_code))]
    Vaapi,
    Software,
}

#[cfg(windows)]
const HARDWARE: &[Family] = &[Family::Nvenc, Family::Amf, Family::Qsv];
#[cfg(not(windows))]
const HARDWARE: &[Family] = &[Family::Nvenc, Family::Vaapi, Family::Qsv];

impl Family {
    fn encoder(self, c: msg::Codec) -> &'static str {
        use msg::Codec::*;
        match (self, c) {
            (Family::Nvenc, H264) => "h264_nvenc",
            (Family::Nvenc, Hevc) => "hevc_nvenc",
            (Family::Nvenc, Av1) => "av1_nvenc",
            (Family::Amf, H264) => "h264_amf",
            (Family::Amf, Hevc) => "hevc_amf",
            (Family::Amf, Av1) => "av1_amf",
            (Family::Qsv, H264) => "h264_qsv",
            (Family::Qsv, Hevc) => "hevc_qsv",
            (Family::Qsv, Av1) => "av1_qsv",
            (Family::Vaapi, H264) => "h264_vaapi",
            (Family::Vaapi, Hevc) => "hevc_vaapi",
            (Family::Vaapi, Av1) => "av1_vaapi",
            (Family::Software, _) => "libx264",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Family::Nvenc => "NVIDIA NVENC",
            Family::Amf => "AMD AMF",
            Family::Qsv => "Intel Quick Sync",
            Family::Vaapi => "VA-API",
            Family::Software => "CPU (x264)",
        }
    }

    /// Option sets to try, best first. Unknown option names are skipped.
    fn options(self) -> &'static [&'static [(&'static str, &'static str)]] {
        match self {
            Family::Nvenc => &[&[
                ("preset", "p3"), ("tune", "ull"), ("rc", "cbr"), ("multipass", "qres"),
                ("zerolatency", "1"), ("delay", "0"), ("forced-idr", "1"),
            ]],
            Family::Amf => &[&[
                ("usage", "ultralowlatency"), ("quality", "speed"), ("rc", "cbr"),
                ("forced_idr", "1"), ("filler_data", "0"), ("async_depth", "1"),
            ]],
            Family::Qsv => &[&[("preset", "veryfast"), ("async_depth", "1"), ("forced_idr", "1"), ("look_ahead", "0")]],
            // Which rate controls exist, and on which engine, is up to the driver.
            Family::Vaapi => &[
                &[("async_depth", "1"), ("rc_mode", "CBR")],
                &[("async_depth", "1"), ("rc_mode", "CBR"), ("low_power", "1")],
                &[("async_depth", "1")],
                &[("async_depth", "1"), ("low_power", "1")],
            ],
            Family::Software => &[&[("preset", "superfast"), ("tune", "zerolatency"), ("forced-idr", "1"), ("x264-params", "scenecut=0:rc-lookahead=0")]],
        }
    }

    /// Whether the rate can change while running.
    fn can_retune(self) -> bool {
        matches!(self, Family::Nvenc | Family::Software)
    }

    /// Rest of the capture graph that hands pictures over inside the GPU.
    #[cfg(windows)]
    fn gpu_graph(self, scale: Option<(u32, u32)>) -> Option<String> {
        match self {
            Family::Nvenc | Family::Amf => Some(scale.map_or(String::new(), |(w, h)| format!(",scale_d3d11=width={w}:height={h}:format=nv12"))),
            Family::Qsv => {
                let size = scale.map_or(String::new(), |(w, h)| format!("w={w}:h={h}:"));
                Some(format!(",hwmap=derive_device=qsv,format=qsv,vpp_qsv={size}format=nv12:out_color_matrix=bt709"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Settings {
    codec: msg::Codec,
    width: u32,
    height: u32,
    fps: u32,
    kbps: u32,
}

struct Encoder {
    codec: Codec,
    packet: Packet,
    family: Family,
    set: Settings,
    convert: Option<ToNv12>,
    upload: Option<Upload>,
    pts: i64,
}

impl Encoder {
    /// `first` decides what kind of pictures the encoder has to take.
    fn open(family: Family, set: Settings, first: &Frame) -> Result<Self> {
        let mut last = anyhow!("nothing to try");
        for options in family.options() {
            match Self::open_with(family, set, first, options) {
                Ok(e) => return Ok(e),
                Err(e) => last = e,
            }
        }
        Err(last.context(family.encoder(set.codec)))
    }

    fn open_with(family: Family, set: Settings, first: &Frame, options: &[(&str, &str)]) -> Result<Self> {
        let mut codec = Codec::encoder(family.encoder(set.codec))?;
        let (mut convert, mut upload) = (None, None);
        let c = codec.raw();
        c.width = set.width as i32;
        c.height = set.height as i32;
        c.time_base = ff::AVRational { num: 1, den: set.fps as i32 };
        c.framerate = ff::AVRational { num: set.fps as i32, den: 1 };
        // Keyframes are big and only sent when a client asks for one.
        c.gop_size = if family == Family::Qsv { 60_000 } else { 1 << 20 };
        c.max_b_frames = 0;
        c.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
        c.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        c.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
        c.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
        c.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        if first.is_hardware() {
            let r = first.raw();
            // SAFETY: capture sources only use formats FFmpeg defines, and the
            // frames context stays alive through the new reference.
            unsafe {
                c.pix_fmt = std::mem::transmute::<i32, ff::AVPixelFormat>(r.format);
                c.hw_frames_ctx = ff::av_buffer_ref(r.hw_frames_ctx);
                let frames = &*(*r.hw_frames_ctx).data.cast::<ff::AVHWFramesContext>();
                if family != Family::Qsv && frames.sw_format == ff::AVPixelFormat::AV_PIX_FMT_NV12 {
                    // The D3D11 video processor converts with BT.601 unless told
                    // otherwise, and FFmpeg doesn't tell it.
                    c.colorspace = ff::AVColorSpace::AVCOL_SPC_SMPTE170M;
                }
            }
        } else {
            convert = Some(ToNv12::new(set.width, set.height));
            c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            if family == Family::Vaapi {
                let pool = Upload::vaapi(set.width, set.height)?;
                c.pix_fmt = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
                c.hw_frames_ctx = pool.frames().share();
                upload = Some(pool);
            }
        }
        if family == Family::Software {
            c.thread_count = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as i32;
            c.thread_type = ff::FF_THREAD_SLICE as i32;
        }
        Self::set_rate(c, set);
        codec.open(options)?;
        Ok(Self { codec, packet: Packet::new(), family, set, convert, upload, pts: 0 })
    }

    /// Constant rate with a buffer of little more than one frame: no single
    /// frame may take much longer to send than the others.
    fn set_rate(c: &mut ff::AVCodecContext, s: Settings) {
        let bits = s.kbps as i64 * 1000;
        c.bit_rate = bits;
        c.rc_max_rate = bits;
        c.rc_buffer_size = (bits * 3 / 2 / s.fps as i64).min(i32::MAX as i64) as i32;
    }

    /// Returns false if the encoder has to be opened again instead.
    fn retune(&mut self, kbps: u32) -> bool {
        self.set.kbps = kbps;
        let ok = self.family.can_retune();
        if ok {
            Self::set_rate(self.codec.raw(), self.set);
        }
        ok
    }

    fn encode(&mut self, src: &Frame, key: bool, out: &mut dyn FnMut(&[u8], bool)) -> Result<()> {
        let mut f = match &mut self.convert {
            Some(c) => c.convert(src)?,
            None => src.share(),
        };
        if let Some(u) = &self.upload {
            f = u.copy(&f)?;
        }
        let r = f.raw_mut();
        r.pts = self.pts;
        r.pict_type = if key || self.pts == 0 { ff::AVPictureType::AV_PICTURE_TYPE_I } else { ff::AVPictureType::AV_PICTURE_TYPE_NONE };
        self.pts += 1;
        let headers = {
            let c = self.codec.raw();
            // SAFETY: extradata is null or extradata_size bytes long, and isn't
            // touched while we hold the copy.
            if c.extradata.is_null() { vec![] } else { unsafe { std::slice::from_raw_parts(c.extradata, c.extradata_size.max(0) as usize).to_vec() } }
        };
        let codec = self.set.codec;
        self.codec.encode(&f, &mut self.packet, |p| {
            // A client can only start from a keyframe that carries its headers.
            // Most encoders repeat them, some drivers don't.
            if p.is_key() && !headers.is_empty() && !has_headers(codec, p.data()) {
                out(&[&headers, p.data()].concat(), true);
            } else {
                out(p.data(), p.is_key());
            }
        })
    }
}

/// Looks for a sequence parameter set among the first units of a keyframe.
fn has_headers(codec: msg::Codec, data: &[u8]) -> bool {
    let units = data.windows(4).take(4096).filter(|w| w[..3] == [0, 0, 1]).map(|w| w[3]);
    match codec {
        msg::Codec::H264 => units.map(|b| b & 0x1F).any(|t| t == 7),
        msg::Codec::Hevc => units.map(|b| (b >> 1) & 0x3F).any(|t| t == 33),
        msg::Codec::Av1 => true,
    }
}

/// Whether an encoder works on this computer. Tried for real once, since a
/// driver being installed says little.
fn works(family: Family, codec: msg::Codec) -> bool {
    static KNOWN: Mutex<Option<HashMap<(Family, msg::Codec), bool>>> = Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let known = known.get_or_insert_default();
    *known.entry((family, codec)).or_insert_with(|| {
        let set = Settings { codec, width: 640, height: 360, fps: 60, kbps: 4000 };
        let r = Frame::picture(ff::AVPixelFormat::AV_PIX_FMT_BGR0, 640, 360).and_then(|f| {
            let mut got = false;
            Encoder::open(family, set, &f)?.encode(&f, true, &mut |_, _| got = true)?;
            anyhow::ensure!(got, "keeps frames to itself");
            Ok(())
        });
        match &r {
            Ok(()) => log::info!("{} works", family.encoder(codec)),
            Err(e) => log::debug!("{} doesn't work here: {e:#}", family.encoder(codec)),
        }
        r.is_ok()
    })
}

/// Working hardware encoders, for display.
pub fn hardware_encoders() -> Vec<(&'static str, Vec<msg::Codec>)> {
    w::init();
    HARDWARE
        .iter()
        .map(|f| (f.label(), msg::Codec::ALL.into_iter().filter(|c| works(*f, *c)).collect::<Vec<_>>()))
        .filter(|(_, c)| !c.is_empty())
        .collect()
}

/// Largest even size with the screen's shape that fits the request. Never
/// scales up: the client can do that without sending the extra pixels.
fn fit(screen: (u32, u32), wanted: (u32, u32)) -> (u32, u32) {
    let (sw, sh) = (screen.0 as f64, screen.1 as f64);
    let k = if wanted.0 == 0 || wanted.1 == 0 { 1.0 } else { (wanted.0 as f64 / sw).min(wanted.1 as f64 / sh).min(1.0) };
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    if k == 1.0 { (screen.0.max(2) & !1, screen.1.max(2) & !1) } else { (even(sw * k), even(sh * k)) }
}

/// Repeats the picture this often while the screen is still, so quality settles
/// and the client knows the stream is alive.
const STILL: Duration = Duration::from_millis(100);

/// Capture and encoder working together.
pub struct Pipeline {
    source: Box<dyn Source>,
    encoder: Encoder,
    last: Frame,
    /// Set until the picture that opened the encoder has been sent.
    fresh: Option<Instant>,
    encoded_at: Instant,
}

/// One encoded picture.
pub struct Encoded<'a> {
    pub data: &'a [u8],
    pub key: bool,
    /// When the picture was taken.
    pub at: Instant,
}

impl Pipeline {
    pub fn open(options: &Options, req: &StreamRequest) -> Result<Self> {
        w::init();
        let options = Options { fps: req.fps, ..options.clone() };
        let mut attempts: Vec<(Family, msg::Codec)> = vec![];
        for c in &req.codecs {
            attempts.extend(HARDWARE.iter().filter(|f| works(**f, *c)).map(|f| (*f, *c)));
        }
        attempts.push((Family::Software, msg::Codec::H264));

        #[cfg(windows)]
        if matches!(options.method, capture::Method::Auto | capture::Method::Duplication) {
            for &(family, codec) in &attempts {
                match Self::open_gpu(&options, req, family, codec) {
                    Ok(p) => return Ok(p),
                    Err(e) => log::info!("{} can't take pictures from the GPU directly: {e:#}", family.encoder(codec)),
                }
            }
        }

        let mut source = capture::open(&options)?;
        let (last, at) = first_frame(source.as_mut())?;
        let (width, height) = fit((last.width(), last.height()), (req.width, req.height));
        let mut error = anyhow!("no encoder");
        for (family, codec) in attempts {
            match Encoder::open(family, Settings { codec, width, height, fps: req.fps, kbps: req.bitrate_kbps }, &last) {
                Ok(encoder) => return Ok(Self { source, encoder, last, fresh: Some(at), encoded_at: at }),
                Err(e) => {
                    log::warn!("{e:#}");
                    error = e;
                }
            }
        }
        Err(error.context("no video encoder works"))
    }

    #[cfg(windows)]
    fn open_gpu(options: &Options, req: &StreamRequest, family: Family, codec: msg::Codec) -> Result<Self> {
        let open = |scale| {
            let graph = family.gpu_graph(scale).context("no direct path")?;
            let mut source = capture::open_gpu(options, &graph)?;
            let (last, at) = first_frame(source.as_mut())?;
            anyhow::Ok((source, last, at))
        };
        let (mut source, mut last, mut at) = open(None)?;
        let screen = (last.width(), last.height());
        let (width, height) = fit(screen, (req.width, req.height));
        if (width, height) != screen {
            // Only one duplication per screen is allowed at a time.
            drop(last);
            drop(source);
            (source, last, at) = open(Some((width, height)))?;
        }
        let encoder = Encoder::open(family, Settings { codec, width, height, fps: req.fps, kbps: req.bitrate_kbps }, &last)?;
        Ok(Self { source, encoder, last, fresh: Some(at), encoded_at: at })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.encoder.set.width, self.encoder.set.height)
    }

    pub fn codec(&self) -> msg::Codec {
        self.encoder.set.codec
    }

    pub fn is_hardware(&self) -> bool {
        self.encoder.family != Family::Software
    }

    /// For people, such as "NVIDIA NVENC, desktop duplication".
    pub fn describe(&self) -> String {
        format!("{}, {}", self.encoder.family.label(), self.source.name())
    }

    pub fn bitrate(&self) -> u32 {
        self.encoder.set.kbps
    }

    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        if kbps != self.encoder.set.kbps && !self.encoder.retune(kbps) {
            self.encoder = Encoder::open(self.encoder.family, self.encoder.set, &self.last)?;
        }
        Ok(())
    }

    /// Waits for the next picture and encodes it. Returns without output while
    /// the screen is still. An error means the pipeline has to be opened again:
    /// the resolution changed, or the desktop switched.
    pub fn step(&mut self, key: bool, mut out: impl FnMut(Encoded)) -> Result<()> {
        let at = match self.fresh.take() {
            Some(at) => at,
            None => match self.source.next()? {
                Next::Frame { frame, at } => {
                    if (frame.width(), frame.height()) != (self.last.width(), self.last.height()) {
                        anyhow::bail!("the screen is now {}x{}", frame.width(), frame.height());
                    }
                    self.last = frame;
                    at
                }
                Next::Idle if key || self.encoded_at.elapsed() >= STILL => Instant::now(),
                Next::Idle => return Ok(()),
            },
        };
        self.encoded_at = Instant::now();
        self.encoder.encode(&self.last, key, &mut |data, key| out(Encoded { data, key, at }))
    }
}

fn first_frame(source: &mut dyn Source) -> Result<(Frame, Instant)> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Next::Frame { frame, at } = source.next()? {
            return Ok((frame, at));
        }
    }
    Err(anyhow!("the screen gave no picture; it may be off or locked")).context(source.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(fit((2560, 1440), (0, 0)), (2560, 1440));
        assert_eq!(fit((2560, 1440), (1920, 1080)), (1920, 1080));
        assert_eq!(fit((3440, 1440), (1920, 1080)), (1920, 804));
        assert_eq!(fit((1280, 720), (3840, 2160)), (1280, 720));
        assert_eq!(fit((1367, 769), (0, 0)), (1366, 768));
    }

    #[test]
    fn finds_headers() {
        assert!(has_headers(msg::Codec::H264, &[0, 0, 0, 1, 0x67, 1, 2]));
        assert!(!has_headers(msg::Codec::H264, &[0, 0, 0, 1, 0x65, 1, 2]));
        assert!(has_headers(msg::Codec::Hevc, &[0, 0, 0, 1, 0x40, 1, 0, 0, 1, 0x42, 1]));
    }
}
