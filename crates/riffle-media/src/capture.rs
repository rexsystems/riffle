//! Where pictures come from.

use crate::ff::{BufferRef, Codec, Dict, EAGAIN, Frame, Packet, check, cstr, init};
use anyhow::{Context, Result, bail};
use ffmpeg_sys_next as ff;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

/// How the host looks at its own screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    #[default]
    Auto,
    /// Windows desktop duplication, straight from the GPU.
    Duplication,
    /// Windows GDI. Slow, but works where nothing else does.
    Gdi,
    /// Linux: the desktop portal, for Wayland.
    Portal,
    X11,
    /// Moving test picture, no screen needed.
    Test,
}

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub method: Method,
    /// Which screen, counted from 0.
    pub display: u32,
    pub fps: u32,
    /// Remembers the permission given in the Wayland screen picker.
    pub token_file: Option<PathBuf>,
}

pub enum Next {
    Frame { frame: Frame, at: Instant },
    /// Nothing changed on screen for a while.
    Idle,
}

pub trait Source: Send {
    fn next(&mut self) -> Result<Next>;
    fn name(&self) -> &'static str;
}

/// Pictures out of an FFmpeg filter graph.
pub(crate) struct Graph {
    graph: *mut ff::AVFilterGraph,
    sink: *mut ff::AVFilterContext,
    name: &'static str,
    /// Set when the graph itself doesn't run in real time.
    pace: Option<(Instant, Duration, u32)>,
}

// SAFETY: only used through its owner.
unsafe impl Send for Graph {}

impl Graph {
    pub fn open(desc: &str, name: &'static str, pace: Option<u32>) -> Result<Self> {
        init();
        log::debug!("capture graph: {desc}");
        let mut g = Self {
            // SAFETY: allocation only.
            graph: unsafe { ff::avfilter_graph_alloc() },
            sink: null_mut(),
            name,
            pace: pace.map(|fps| (Instant::now(), Duration::from_secs(1) / fps.max(1), 0)),
        };
        // SAFETY: follows FFmpeg's filtering example. The parser takes over both
        // AVFilterInOut lists, whatever is left of them is freed.
        unsafe {
            let mut input = ff::avfilter_inout_alloc();
            anyhow::ensure!(!g.graph.is_null() && !input.is_null(), "out of memory");
            let made = ff::avfilter_graph_create_filter(
                &mut g.sink,
                ff::avfilter_get_by_name(c"buffersink".as_ptr()),
                c"out".as_ptr(),
                null(),
                null_mut(),
                g.graph,
            );
            (*input).name = ff::av_strdup(c"out".as_ptr());
            (*input).filter_ctx = g.sink;
            (*input).pad_idx = 0;
            (*input).next = null_mut();
            let mut output = null_mut();
            let parsed = if made < 0 {
                made
            } else {
                ff::avfilter_graph_parse_ptr(g.graph, cstr(desc).as_ptr(), &mut input, &mut output, null_mut())
            };
            ff::avfilter_inout_free(&mut input);
            ff::avfilter_inout_free(&mut output);
            check("setting up the capture", parsed)?;
            check("starting the capture", ff::avfilter_graph_config(g.graph, null_mut()))?;
        }
        Ok(g)
    }
}

impl Source for Graph {
    fn next(&mut self) -> Result<Next> {
        if let Some((start, step, n)) = &mut self.pace {
            let due = *start + *step * *n;
            *n += 1;
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            } else if now - due > Duration::from_millis(500) {
                (*start, *n) = (now, 1);
            }
        }
        let frame = Frame::new();
        let started = Instant::now();
        loop {
            // SAFETY: sink belongs to our configured graph.
            let r = unsafe { ff::av_buffersink_get_frame(self.sink, frame.as_ptr()) };
            if r == EAGAIN {
                if started.elapsed() > Duration::from_millis(100) {
                    return Ok(Next::Idle);
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            check("capturing the screen", r)?;
            return Ok(Next::Frame { frame, at: Instant::now() });
        }
    }

    fn name(&self) -> &'static str {
        self.name
    }
}

impl Drop for Graph {
    fn drop(&mut self) {
        // SAFETY: frees the sink as well.
        unsafe { ff::avfilter_graph_free(&mut self.graph) }
    }
}

/// Pictures out of an FFmpeg input device (x11grab, gdigrab).
pub(crate) struct Device {
    input: *mut ff::AVFormatContext,
    codec: Codec,
    packet: Packet,
    name: &'static str,
}

// SAFETY: only used through its owner.
unsafe impl Send for Device {}

impl Device {
    pub fn open(format: &str, url: &str, options: &[(&str, &str)], name: &'static str) -> Result<Self> {
        init();
        let mut dict = Dict::new(options);
        let mut input = null_mut();
        // SAFETY: open_input frees everything itself on failure; the stream
        // pointer is checked before use.
        unsafe {
            let fmt = ff::av_find_input_format(cstr(format).as_ptr());
            anyhow::ensure!(!fmt.is_null(), "{format} isn't part of this FFmpeg build");
            check("opening the screen", ff::avformat_open_input(&mut input, cstr(url).as_ptr(), fmt, &mut dict.0))?;
            let mut guard = scopeguard(input);
            anyhow::ensure!((*input).nb_streams > 0, "the screen gave no picture");
            let par = (**(*input).streams).codecpar;
            let mut codec = Codec::new(ff::avcodec_find_decoder((*par).codec_id))?;
            check("reading the screen format", ff::avcodec_parameters_to_context(codec.as_ptr(), par))?;
            codec.open(&[])?;
            guard.0 = null_mut();
            Ok(Self { input, codec, packet: Packet::new(), name })
        }
    }
}

struct CloseInput(*mut ff::AVFormatContext);

fn scopeguard(p: *mut ff::AVFormatContext) -> CloseInput {
    CloseInput(p)
}

impl Drop for CloseInput {
    fn drop(&mut self) {
        // SAFETY: owned or null, both are fine.
        unsafe { ff::avformat_close_input(&mut self.0) }
    }
}

impl Source for Device {
    fn next(&mut self) -> Result<Next> {
        loop {
            // SAFETY: both contexts are open; the packet is released after use.
            let r = unsafe { ff::av_read_frame(self.input, self.packet.as_ptr()) };
            if r == EAGAIN {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            check("capturing the screen", r)?;
            let at = Instant::now();
            let mut got = None;
            self.codec.decode(&self.packet, |f| got = Some(f))?;
            self.packet.unref();
            if let Some(frame) = got {
                return Ok(Next::Frame { frame, at });
            }
        }
    }

    fn name(&self) -> &'static str {
        self.name
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        drop(CloseInput(self.input));
    }
}

pub(crate) fn test_pattern(fps: u32) -> Result<Box<dyn Source>> {
    let desc = format!("testsrc2=size=1280x720:rate={fps},format=bgr0[out]");
    Ok(Box::new(Graph::open(&desc, "test picture", Some(fps))?))
}

/// Opens a source that delivers pictures in system memory.
pub fn open(o: &Options) -> Result<Box<dyn Source>> {
    let fps = o.fps.max(1);
    match o.method {
        Method::Test => test_pattern(fps),
        #[cfg(windows)]
        Method::Auto => open(&Options { method: Method::Duplication, ..o.clone() })
            .or_else(|e| {
                log::warn!("desktop duplication isn't available: {e:#}");
                open(&Options { method: Method::Gdi, ..o.clone() })
            }),
        #[cfg(windows)]
        Method::Duplication => {
            let desc = format!("ddagrab=output_idx={}:framerate={fps},hwdownload,format=bgra[out]", o.display);
            Ok(Box::new(Graph::open(&desc, "desktop duplication", None)?))
        }
        #[cfg(windows)]
        Method::Gdi => {
            let rate = fps.min(60).to_string();
            Ok(Box::new(Device::open("gdigrab", "desktop", &[("framerate", &rate), ("draw_mouse", "1")], "GDI")?))
        }
        #[cfg(target_os = "linux")]
        Method::Auto => {
            let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
                || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
            let first = if wayland { Method::Portal } else { Method::X11 };
            open(&Options { method: first, ..o.clone() })
        }
        #[cfg(target_os = "linux")]
        Method::Portal => Ok(Box::new(crate::portal::Portal::open(o)?)),
        #[cfg(target_os = "linux")]
        Method::X11 => {
            let url = std::env::var("DISPLAY").context("no X11 display; is a desktop session running?")?;
            let rate = fps.to_string();
            let mut options = vec![("framerate", rate.as_str()), ("draw_mouse", "1")];
            let screen = crate::displays::list_x11().ok().and_then(|all| all.into_iter().nth(o.display as usize));
            let (x, y, size);
            if let Some(d) = &screen {
                (x, y, size) = (d.x.to_string(), d.y.to_string(), format!("{}x{}", d.width, d.height));
                options.extend([("grab_x", x.as_str()), ("grab_y", y.as_str()), ("video_size", size.as_str())]);
            }
            Ok(Box::new(Device::open("x11grab", &url, &options, "X11")?))
        }
        other => bail!("{other:?} capture isn't available on this system"),
    }
}

/// Desktop duplication that leaves the picture on the GPU, prepared for one
/// kind of encoder.
#[cfg(windows)]
pub(crate) fn open_gpu(o: &Options, after: &str) -> Result<Box<dyn Source>> {
    let desc = format!("ddagrab=output_idx={}:framerate={}{after}[out]", o.display, o.fps.max(1));
    Ok(Box::new(Graph::open(&desc, "desktop duplication", None)?))
}

/// Pool of GPU pictures that system memory pictures are copied into.
pub(crate) struct Upload {
    frames: BufferRef,
}

impl Upload {
    pub fn vaapi(width: u32, height: u32) -> Result<Self> {
        let device = BufferRef::device(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, None)?;
        // SAFETY: hwframe contexts start with an AVHWFramesContext.
        unsafe {
            let frames = BufferRef::from_raw(ff::av_hwframe_ctx_alloc(device.as_ptr())).context("out of memory")?;
            let c = &mut *(*frames.as_ptr()).data.cast::<ff::AVHWFramesContext>();
            c.format = ff::AVPixelFormat::AV_PIX_FMT_VAAPI;
            c.sw_format = ff::AVPixelFormat::AV_PIX_FMT_NV12;
            c.width = width as i32;
            c.height = height as i32;
            c.initial_pool_size = 8;
            check("reserving GPU memory", ff::av_hwframe_ctx_init(frames.as_ptr()))?;
            Ok(Self { frames })
        }
    }

    pub fn copy(&self, src: &Frame) -> Result<Frame> {
        let out = Frame::new();
        // SAFETY: valid frames, matching pool.
        unsafe {
            check("getting GPU memory", ff::av_hwframe_get_buffer(self.frames.as_ptr(), out.as_ptr(), 0))?;
            check("copying to the GPU", ff::av_hwframe_transfer_data(out.as_ptr(), src.as_ptr(), 0))?;
            ff::av_frame_copy_props(out.as_ptr(), src.as_ptr());
        }
        Ok(out)
    }

    pub fn frames(&self) -> &BufferRef {
        &self.frames
    }
}
