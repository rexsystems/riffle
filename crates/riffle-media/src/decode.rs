//! Compressed video in, pictures out.

use crate::ff::{self as w, BufferRef, Codec, Frame, Packet};
use anyhow::{Result, anyhow};
use ffmpeg_sys_next as ff;
use riffle_proto::msg;

#[cfg(windows)]
const DEVICES: &[(ff::AVHWDeviceType, &str)] = &[(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA, "D3D11")];
#[cfg(target_os = "linux")]
const DEVICES: &[(ff::AVHWDeviceType, &str)] =
    &[(ff::AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI, "VA-API"), (ff::AVHWDeviceType::AV_HWDEVICE_TYPE_CUDA, "NVDEC")];
#[cfg(not(any(windows, target_os = "linux")))]
const DEVICES: &[(ff::AVHWDeviceType, &str)] = &[];

pub struct Decoder {
    codec: Codec,
    device: Option<&'static str>,
    used: &'static str,
}

/// Called by FFmpeg with the formats it could decode to. Picks the GPU format
/// stored in `opaque`, or the first plain one when the GPU can't do this video.
unsafe extern "C" fn pick_format(ctx: *mut ff::AVCodecContext, list: *const ff::AVPixelFormat) -> ff::AVPixelFormat {
    // SAFETY: FFmpeg passes a valid context and a list that ends with NONE.
    unsafe {
        let wanted = (*ctx).opaque as usize as i32;
        let mut p = list;
        let mut plain = ff::AVPixelFormat::AV_PIX_FMT_NONE;
        while *p != ff::AVPixelFormat::AV_PIX_FMT_NONE {
            if *p as i32 == wanted {
                return *p;
            }
            let desc = ff::av_pix_fmt_desc_get(*p);
            let hardware = !desc.is_null() && (*desc).flags & ff::AV_PIX_FMT_FLAG_HWACCEL as u64 != 0;
            if !hardware && plain == ff::AVPixelFormat::AV_PIX_FMT_NONE {
                plain = *p;
            }
            p = p.add(1);
        }
        plain
    }
}

fn hardware_format(codec: *const ff::AVCodec, kind: ff::AVHWDeviceType) -> Option<ff::AVPixelFormat> {
    for i in 0.. {
        // SAFETY: returns null past the end.
        let c = unsafe { ff::avcodec_get_hw_config(codec, i).as_ref()? };
        if c.methods & ff::AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX as i32 != 0 && c.device_type == kind {
            return Some(c.pix_fmt);
        }
    }
    None
}

impl Decoder {
    pub fn open(codec: msg::Codec, hardware: bool) -> Result<Self> {
        w::init();
        if hardware {
            for (kind, label) in DEVICES {
                match Self::open_hardware(codec, *kind, label) {
                    Ok(d) => return Ok(d),
                    Err(e) => log::debug!("{label} can't decode {}: {e:#}", codec.label()),
                }
            }
        }
        Self::open_software(codec)
    }

    fn open_hardware(codec: msg::Codec, kind: ff::AVHWDeviceType, label: &'static str) -> Result<Self> {
        // FFmpeg's own decoders are the ones that can use the GPU.
        let name = match codec {
            msg::Codec::H264 => c"h264",
            msg::Codec::Hevc => c"hevc",
            msg::Codec::Av1 => c"av1",
        };
        // SAFETY: lookup by C string.
        let found = unsafe { ff::avcodec_find_decoder_by_name(name.as_ptr()) };
        let mut c = Codec::new(found)?;
        let format = hardware_format(found, kind).ok_or_else(|| anyhow!("not in this FFmpeg build"))?;
        let device = BufferRef::device(kind, None)?;
        let r = c.raw();
        r.hw_device_ctx = device.share();
        r.opaque = format as i32 as usize as *mut _;
        r.get_format = Some(pick_format);
        // The renderer keeps a couple of pictures while new ones are decoded.
        r.extra_hw_frames = 4;
        Self::finish(c, Some(label))
    }

    fn open_software(codec: msg::Codec) -> Result<Self> {
        let id = match codec {
            msg::Codec::H264 => ff::AVCodecID::AV_CODEC_ID_H264,
            msg::Codec::Hevc => ff::AVCodecID::AV_CODEC_ID_HEVC,
            msg::Codec::Av1 => ff::AVCodecID::AV_CODEC_ID_AV1,
        };
        // SAFETY: lookup by id.
        let mut c = Codec::new(unsafe { ff::avcodec_find_decoder(id) })?;
        let r = c.raw();
        // Frame threads would hold back one frame each.
        r.thread_type = ff::FF_THREAD_SLICE as i32;
        r.thread_count = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) as i32;
        Self::finish(c, None)
    }

    fn finish(mut c: Codec, device: Option<&'static str>) -> Result<Self> {
        let r = c.raw();
        r.flags |= ff::AV_CODEC_FLAG_LOW_DELAY as i32;
        r.flags2 |= ff::AV_CODEC_FLAG2_FAST as i32;
        c.open(&[])?;
        Ok(Self { codec: c, device, used: "CPU" })
    }

    /// Decodes one encoded picture. Pictures come out in system memory.
    pub fn decode(&mut self, data: &[u8], mut out: impl FnMut(Frame)) -> Result<()> {
        let packet = Packet::from_data(data)?;
        let mut frames = vec![];
        self.codec.decode(&packet, |f| frames.push(f))?;
        for f in frames {
            self.used = if f.is_hardware() { self.device.unwrap_or("GPU") } else { "CPU" };
            out(f.download()?);
        }
        Ok(())
    }

    /// What the last picture was decoded with.
    pub fn used(&self) -> &'static str {
        self.used
    }
}

/// Whether this computer has a GPU that decodes video at all.
pub fn has_hardware() -> bool {
    w::init();
    DEVICES.iter().any(|(kind, _)| BufferRef::device(*kind, None).is_ok())
}

const _: () = assert!(size_of::<ff::AVPixelFormat>() == 4);
