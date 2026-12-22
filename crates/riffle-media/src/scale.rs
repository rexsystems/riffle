//! Color conversion and scaling on the CPU, for paths without a GPU shortcut.

use crate::ff::{self as w, Frame, check};
use anyhow::{Result, ensure};
use ffmpeg_sys_next as ff;
use std::ptr::{null, null_mut};

// Plain numbers: FFmpeg 8 turned these macros into an enum.
const FAST_BILINEAR: i64 = 1;
const BILINEAR: i64 = 2;
const BICUBIC: i64 = 4;

/// RGB or YUV in any size to NV12, BT.709, limited range.
pub struct ToNv12 {
    ctx: *mut ff::SwsContext,
    from: (i32, i32, i32),
    to: (u32, u32),
}

// SAFETY: only used through its owner.
unsafe impl Send for ToNv12 {}

impl ToNv12 {
    pub fn new(width: u32, height: u32) -> Self {
        Self { ctx: null_mut(), from: (0, 0, 0), to: (width, height) }
    }

    fn prepare(&mut self, src: &Frame) -> Result<()> {
        let r = src.raw();
        let from = (r.width, r.height, r.format);
        if !self.ctx.is_null() && self.from == from {
            return Ok(());
        }
        self.free();
        let same = (r.width as u32, r.height as u32) == self.to;
        // Bilinear is the cheap one and plenty when the size stays the same.
        let flags = if same { FAST_BILINEAR } else { BICUBIC };
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 4).to_string();
        // SAFETY: a fresh context, configured only through its option table.
        unsafe {
            let c = ff::sws_alloc_context();
            ensure!(!c.is_null(), "out of memory");
            self.ctx = c;
            let set = |name: &str, value: i64| {
                check(name, ff::av_opt_set_int(c.cast(), w::cstr(name).as_ptr(), value, 0)).map(|_| ())
            };
            set("srcw", r.width.into())?;
            set("srch", r.height.into())?;
            set("src_format", r.format.into())?;
            set("dstw", self.to.0.into())?;
            set("dsth", self.to.1.into())?;
            set("dst_format", ff::AVPixelFormat::AV_PIX_FMT_NV12 as i64)?;
            set("sws_flags", flags)?;
            ff::av_opt_set(c.cast(), c"threads".as_ptr(), w::cstr(&threads).as_ptr(), 0);
            check("preparing the color conversion", ff::sws_init_context(c, null_mut(), null_mut()))?;
            let bt709 = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as i32);
            ff::sws_setColorspaceDetails(c, bt709, 1, bt709, 0, 0, 1 << 16, 1 << 16);
        }
        self.from = from;
        Ok(())
    }

    pub fn convert(&mut self, src: &Frame) -> Result<Frame> {
        self.prepare(src)?;
        let mut out = Frame::picture(ff::AVPixelFormat::AV_PIX_FMT_NV12, self.to.0, self.to.1)?;
        // SAFETY: the context was set up for exactly these two frames.
        check("converting colors", unsafe { ff::sws_scale_frame(self.ctx, out.as_ptr(), src.as_ptr()) })?;
        let r = out.raw_mut();
        r.colorspace = ff::AVColorSpace::AVCOL_SPC_BT709;
        r.color_range = ff::AVColorRange::AVCOL_RANGE_MPEG;
        r.color_primaries = ff::AVColorPrimaries::AVCOL_PRI_BT709;
        r.color_trc = ff::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        Ok(out)
    }

    fn free(&mut self) {
        // SAFETY: owned or null.
        unsafe { ff::sws_freeContext(self.ctx) };
        self.ctx = null_mut();
    }
}

impl Drop for ToNv12 {
    fn drop(&mut self) {
        self.free();
    }
}

/// NV12 or planar YUV to tightly packed RGBA, for screenshots and tests.
pub fn to_rgba(src: &Frame) -> Result<Vec<u8>> {
    let (w_, h) = (src.raw().width, src.raw().height);
    let mut out = vec![0; w_ as usize * h as usize * 4];
    // SAFETY: the format is what FFmpeg itself stored in the frame; the output
    // has room for h lines of w * 4 bytes.
    unsafe {
        let fmt: ff::AVPixelFormat = std::mem::transmute(src.raw().format);
        let c = ff::sws_getContext(
            w_, h, fmt, w_, h, ff::AVPixelFormat::AV_PIX_FMT_RGBA,
            BILINEAR as i32, null_mut(), null_mut(), null(),
        );
        ensure!(!c.is_null(), "unsupported picture format");
        let bt709 = ff::sws_getCoefficients(ff::SWS_CS_ITU709 as i32);
        ff::sws_setColorspaceDetails(c, bt709, 0, bt709, 1, 0, 1 << 16, 1 << 16);
        let data = [out.as_mut_ptr(), null_mut(), null_mut(), null_mut()];
        let r = ff::sws_scale(c, src.raw().data.as_ptr().cast(), src.raw().linesize.as_ptr(), 0, h, data.as_ptr(), [w_ * 4, 0, 0, 0].as_ptr());
        ff::sws_freeContext(c);
        check("converting colors", r)?;
    }
    Ok(out)
}
