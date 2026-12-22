//! The few FFmpeg objects Riffle needs, owned the Rust way.

use anyhow::{Result, anyhow, bail};
use ffmpeg_sys_next as ff;
use std::{
    ffi::{CStr, CString},
    ptr::{null, null_mut},
    sync::Once,
};

pub const EAGAIN: i32 = ff::AVERROR(ff::EAGAIN);

pub fn init() {
    static ONCE: Once = Once::new();
    // SAFETY: plain global setup, run once.
    ONCE.call_once(|| unsafe {
        let level = if log::log_enabled!(log::Level::Debug) { ff::AV_LOG_INFO } else { ff::AV_LOG_FATAL };
        ff::av_log_set_level(level);
        ff::avdevice_register_all();
    });
}

pub fn message(code: i32) -> String {
    let mut buf = [0 as std::ffi::c_char; 256];
    // SAFETY: the buffer is always NUL-terminated by FFmpeg.
    unsafe {
        ff::av_strerror(code, buf.as_mut_ptr(), buf.len());
        CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
    }
}

/// Turns a negative return code into an error.
pub fn check(what: &str, code: i32) -> Result<i32> {
    if code < 0 { Err(anyhow!("{what}: {}", message(code))) } else { Ok(code) }
}

pub fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("NULs were removed")
}

/// Reference to a hardware device or a pool of hardware frames.
pub struct BufferRef(*mut ff::AVBufferRef);

// SAFETY: AVBufferRef counting is atomic.
unsafe impl Send for BufferRef {}

impl BufferRef {
    pub unsafe fn from_raw(p: *mut ff::AVBufferRef) -> Option<Self> {
        (!p.is_null()).then_some(Self(p))
    }

    pub fn as_ptr(&self) -> *mut ff::AVBufferRef {
        self.0
    }

    /// A new reference for a struct that will free it by itself.
    pub fn share(&self) -> *mut ff::AVBufferRef {
        // SAFETY: self.0 is valid as long as self.
        unsafe { ff::av_buffer_ref(self.0) }
    }

    pub fn device(kind: ff::AVHWDeviceType, name: Option<&str>) -> Result<Self> {
        let name = name.map(cstr);
        let mut p = null_mut();
        // SAFETY: out pointer and an optional C string.
        check("opening the video device", unsafe {
            ff::av_hwdevice_ctx_create(&mut p, kind, name.as_ref().map_or(null(), |n| n.as_ptr()), null_mut(), 0)
        })?;
        Ok(Self(p))
    }
}

impl Drop for BufferRef {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { ff::av_buffer_unref(&mut self.0) }
    }
}

/// A picture or a chunk of sound, in system or graphics memory.
pub struct Frame(*mut ff::AVFrame);

// SAFETY: a frame is only reachable through its owner.
unsafe impl Send for Frame {}
// SAFETY: shared access only reads.
unsafe impl Sync for Frame {}

impl Default for Frame {
    fn default() -> Self {
        Self::new()
    }
}

impl Frame {
    pub fn new() -> Self {
        // SAFETY: allocation only.
        let p = unsafe { ff::av_frame_alloc() };
        assert!(!p.is_null(), "out of memory");
        Self(p)
    }

    /// A writable picture in system memory.
    pub fn picture(format: ff::AVPixelFormat, width: u32, height: u32) -> Result<Self> {
        let mut f = Self::new();
        let r = f.raw_mut();
        r.format = format as i32;
        r.width = width as i32;
        r.height = height as i32;
        // SAFETY: format and size are set.
        check("allocating a picture", unsafe { ff::av_frame_get_buffer(f.0, 0) })?;
        Ok(f)
    }

    pub fn raw(&self) -> &ff::AVFrame {
        // SAFETY: never null, see new().
        unsafe { &*self.0 }
    }

    pub fn raw_mut(&mut self) -> &mut ff::AVFrame {
        // SAFETY: never null, and we have exclusive access.
        unsafe { &mut *self.0 }
    }

    pub fn as_ptr(&self) -> *mut ff::AVFrame {
        self.0
    }

    pub fn width(&self) -> u32 {
        self.raw().width as u32
    }

    pub fn height(&self) -> u32 {
        self.raw().height as u32
    }

    pub fn is_hardware(&self) -> bool {
        !self.raw().hw_frames_ctx.is_null()
    }

    pub fn is(&self, format: ff::AVPixelFormat) -> bool {
        self.raw().format == format as i32
    }

    /// Bytes of one plane, `rows` lines of [`Frame::stride`] bytes.
    pub fn plane(&self, i: usize, rows: usize) -> &[u8] {
        let r = self.raw();
        if self.is_hardware() || r.data[i].is_null() || r.linesize[i] <= 0 {
            return &[];
        }
        // SAFETY: FFmpeg allocates at least linesize bytes for every line.
        unsafe { std::slice::from_raw_parts(r.data[i], r.linesize[i] as usize * rows) }
    }

    pub fn stride(&self, i: usize) -> usize {
        self.raw().linesize[i].max(0) as usize
    }

    pub fn share(&self) -> Self {
        let f = Self::new();
        // SAFETY: both frames are valid; on failure the new one stays empty.
        unsafe { ff::av_frame_ref(f.0, self.0) };
        f
    }

    pub fn unref(&mut self) {
        // SAFETY: valid frame.
        unsafe { ff::av_frame_unref(self.0) }
    }

    /// Copies a hardware picture into system memory; other pictures pass through.
    pub fn download(self) -> Result<Self> {
        if !self.is_hardware() {
            return Ok(self);
        }
        let mut out = Self::new();
        // SAFETY: both frames are valid; FFmpeg picks format and buffers.
        unsafe {
            check("reading the picture back from the GPU", ff::av_hwframe_transfer_data(out.0, self.0, 0))?;
            ff::av_frame_copy_props(out.0, self.0);
        }
        // Drivers round sizes up to whole blocks; the picture keeps its own.
        let (w, h) = (self.raw().width, self.raw().height);
        let r = out.raw_mut();
        r.width = w;
        r.height = h;
        Ok(out)
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { ff::av_frame_free(&mut self.0) }
    }
}

pub struct Packet(*mut ff::AVPacket);

// SAFETY: as for Frame.
unsafe impl Send for Packet {}

impl Default for Packet {
    fn default() -> Self {
        Self::new()
    }
}

impl Packet {
    pub fn new() -> Self {
        // SAFETY: allocation only.
        let p = unsafe { ff::av_packet_alloc() };
        assert!(!p.is_null(), "out of memory");
        Self(p)
    }

    /// Copies `data` with the padding decoders want.
    pub fn from_data(data: &[u8]) -> Result<Self> {
        let p = Self::new();
        // SAFETY: av_new_packet allocates len + padding bytes and zeroes the padding.
        unsafe {
            check("allocating a packet", ff::av_new_packet(p.0, i32::try_from(data.len())?))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), (*p.0).data, data.len());
        }
        Ok(p)
    }

    pub fn as_ptr(&self) -> *mut ff::AVPacket {
        self.0
    }

    pub fn data(&self) -> &[u8] {
        // SAFETY: data and size describe one buffer, or data is null.
        unsafe {
            let p = &*self.0;
            if p.data.is_null() { &[] } else { std::slice::from_raw_parts(p.data, p.size as usize) }
        }
    }

    pub fn is_key(&self) -> bool {
        // SAFETY: valid packet.
        unsafe { (*self.0).flags & ff::AV_PKT_FLAG_KEY != 0 }
    }

    pub fn unref(&mut self) {
        // SAFETY: valid packet.
        unsafe { ff::av_packet_unref(self.0) }
    }
}

impl Drop for Packet {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { ff::av_packet_free(&mut self.0) }
    }
}

/// Codec context for either direction.
pub struct Codec(*mut ff::AVCodecContext);

// SAFETY: as for Frame.
unsafe impl Send for Codec {}

impl Codec {
    pub fn new(codec: *const ff::AVCodec) -> Result<Self> {
        if codec.is_null() {
            bail!("not part of this FFmpeg build");
        }
        // SAFETY: codec is valid, checked above.
        let p = unsafe { ff::avcodec_alloc_context3(codec) };
        anyhow::ensure!(!p.is_null(), "out of memory");
        Ok(Self(p))
    }

    pub fn encoder(name: &str) -> Result<Self> {
        // SAFETY: lookup by C string.
        Self::new(unsafe { ff::avcodec_find_encoder_by_name(cstr(name).as_ptr()) })
    }

    pub fn raw(&mut self) -> &mut ff::AVCodecContext {
        // SAFETY: never null, see new().
        unsafe { &mut *self.0 }
    }

    pub fn as_ptr(&self) -> *mut ff::AVCodecContext {
        self.0
    }

    /// Opens with options. An option this FFmpeg doesn't know is skipped: names
    /// differ between versions and none is essential.
    pub fn open(&mut self, options: &[(&str, &str)]) -> Result<()> {
        let mut dict = Dict::new(options);
        // SAFETY: the context remembers which codec it was allocated for.
        check("opening the codec", unsafe { ff::avcodec_open2(self.0, null(), &mut dict.0) })?;
        for name in dict.names() {
            log::debug!("codec option {name} isn't known to this FFmpeg");
        }
        Ok(())
    }

    /// One frame in, any number of packets out.
    pub fn encode(&mut self, frame: &Frame, packet: &mut Packet, mut out: impl FnMut(&Packet)) -> Result<()> {
        // SAFETY: all three objects are valid and ours.
        unsafe {
            check("encoding", ff::avcodec_send_frame(self.0, frame.as_ptr()))?;
            loop {
                let r = ff::avcodec_receive_packet(self.0, packet.as_ptr());
                if r == EAGAIN || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                check("encoding", r)?;
                out(packet);
                packet.unref();
            }
        }
    }

    /// One packet in, any number of frames out.
    pub fn decode(&mut self, packet: &Packet, mut out: impl FnMut(Frame)) -> Result<()> {
        // SAFETY: as above.
        unsafe {
            check("decoding", ff::avcodec_send_packet(self.0, packet.as_ptr()))?;
            loop {
                let f = Frame::new();
                let r = ff::avcodec_receive_frame(self.0, f.as_ptr());
                if r == EAGAIN || r == ff::AVERROR_EOF {
                    return Ok(());
                }
                check("decoding", r)?;
                out(f);
            }
        }
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: we own it.
        unsafe { ff::avcodec_free_context(&mut self.0) }
    }
}

pub struct Dict(pub *mut ff::AVDictionary);

impl Dict {
    pub fn new(options: &[(&str, &str)]) -> Self {
        let mut p = null_mut();
        for (k, v) in options {
            // SAFETY: both strings are copied by FFmpeg.
            unsafe { ff::av_dict_set(&mut p, cstr(k).as_ptr(), cstr(v).as_ptr(), 0) };
        }
        Self(p)
    }

    fn names(&self) -> Vec<String> {
        let mut all = vec![];
        let mut e = null_mut();
        // SAFETY: iteration protocol from the FFmpeg docs; keys are C strings.
        unsafe {
            loop {
                e = ff::av_dict_get(self.0, c"".as_ptr(), e, ff::AV_DICT_IGNORE_SUFFIX as i32);
                if e.is_null() {
                    return all;
                }
                all.push(CStr::from_ptr((*e).key).to_string_lossy().into_owned());
            }
        }
    }
}

impl Drop for Dict {
    fn drop(&mut self) {
        // SAFETY: we own it; null is fine.
        unsafe { ff::av_dict_free(&mut self.0) }
    }
}
