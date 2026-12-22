//! Screen capture on Wayland: the desktop portal grants access, PipeWire
//! delivers the pictures.

use crate::{
    capture::{Next, Options, Source},
    ff::Frame,
};
use anyhow::{Context, Result, anyhow, bail};
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use ffmpeg_sys_next::AVPixelFormat;
use pipewire as pw;
use pw::spa::{self, param::video::VideoFormat, pod::Pod};
use std::{
    os::fd::OwnedFd,
    path::Path,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// Mailbox with room for one picture: a new one replaces one nobody took.
#[derive(Default)]
struct Slot {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    frame: Option<(Frame, Instant)>,
    over: Option<String>,
}

impl Slot {
    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
        self.changed.notify_one();
    }
}

pub(crate) struct Portal {
    slot: Arc<Slot>,
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

/// How long the user has to answer the system's screen picker.
const ANSWER: Duration = Duration::from_secs(120);

impl Portal {
    pub fn open(o: &Options) -> Result<Self> {
        let slot = Arc::new(Slot::default());
        let (quit, quit_rx) = pw::channel::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (s, o) = (slot.clone(), o.clone());
        let thread = std::thread::Builder::new().name("portal".into()).spawn(move || {
            let result = run(&s, &o, quit_rx, &ready_tx);
            let why = result.err().map_or("the desktop ended screen sharing".into(), |e| format!("{e:#}"));
            s.update(|st| st.over = Some(why.clone()));
            let _ = ready_tx.send(Err(anyhow!(why)));
        })?;
        let me = Self { slot, quit, thread: Some(thread) };
        match ready_rx.recv_timeout(ANSWER) {
            Ok(r) => r.map(|()| me),
            Err(_) => {
                // The thread waits for the picker and can't be interrupted.
                let mut me = me;
                me.thread = None;
                bail!("nobody answered the screen sharing question on the host")
            }
        }
    }
}

impl Source for Portal {
    fn next(&mut self) -> Result<Next> {
        let state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        let wait = Duration::from_millis(50);
        let (mut state, _) = self
            .slot
            .changed
            .wait_timeout_while(state, wait, |s| s.frame.is_none() && s.over.is_none())
            .unwrap_or_else(|e| e.into_inner());
        if let Some((frame, at)) = state.frame.take() {
            return Ok(Next::Frame { frame, at });
        }
        match &state.over {
            Some(why) => bail!("{why}"),
            None => Ok(Next::Idle),
        }
    }

    fn name(&self) -> &'static str {
        "Wayland"
    }
}

impl Drop for Portal {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

async fn ask(token_file: Option<&Path>) -> Result<(OwnedFd, u32, Screencast, impl Sized)> {
    let portal = Screencast::new().await.context("no desktop portal; install xdg-desktop-portal for your desktop")?;
    let session = portal.create_session(Default::default()).await?;
    let token = token_file.and_then(|p| std::fs::read_to_string(p).ok());
    let cursors = portal.available_cursor_modes().await.unwrap_or(CursorMode::HIDDEN);
    let cursor = if cursors.contains(CursorMode::EMBEDDED) { CursorMode::EMBEDDED } else { CursorMode::HIDDEN };
    portal
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(cursor)
                .set_sources(SourceType::MONITOR)
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(token.as_deref()),
        )
        .await?;
    let answer = portal.start(&session, None, Default::default()).await?.response().context("screen sharing was refused")?;
    if let (Some(path), Some(token)) = (token_file, answer.restore_token())
        && let Err(e) = riffle_proto::identity::write_private(path, token.as_bytes())
    {
        log::warn!("the screen sharing permission can't be remembered: {e:#}");
    }
    let node = answer.streams().first().context("no screen was chosen")?.pipe_wire_node_id();
    let fd = portal.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok((fd, node, portal, session))
}

fn av_format(f: VideoFormat) -> Option<AVPixelFormat> {
    Some(match f {
        VideoFormat::BGRx => AVPixelFormat::AV_PIX_FMT_BGR0,
        VideoFormat::BGRA => AVPixelFormat::AV_PIX_FMT_BGRA,
        VideoFormat::RGBx => AVPixelFormat::AV_PIX_FMT_RGB0,
        VideoFormat::RGBA => AVPixelFormat::AV_PIX_FMT_RGBA,
        _ => return None,
    })
}

struct Data {
    info: spa::param::video::VideoInfoRaw,
    slot: Arc<Slot>,
    ready: Option<mpsc::Sender<Result<()>>>,
    next_due: Instant,
    interval: Duration,
}

fn run(slot: &Arc<Slot>, o: &Options, quit: pw::channel::Receiver<()>, ready: &mpsc::Sender<Result<()>>) -> Result<()> {
    // `_portal` and `_session` keep the permission alive while we stream.
    let (fd, node, _portal, _session) = pollster::block_on(ask(o.token_file.as_deref()))?;
    pw::init();
    let main = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let _quit = quit.attach(main.loop_(), {
        let main = main.clone();
        move |()| main.quit()
    });
    let stream = pw::stream::StreamBox::new(
        &core,
        "riffle",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let interval = Duration::from_secs(1) / o.fps.max(1);
    let data = Data { info: Default::default(), slot: slot.clone(), ready: Some(ready.clone()), next_due: Instant::now(), interval };
    let _listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed({
            let main = main.clone();
            move |_, d, _, new| {
                log::debug!("screen stream: {new:?}");
                match new {
                    pw::stream::StreamState::Error(e) => {
                        d.slot.update(|s| s.over = Some(format!("PipeWire: {e}")));
                        main.quit();
                    }
                    pw::stream::StreamState::Unconnected => main.quit(),
                    _ => {}
                }
            }
        })
        .param_changed(|_, d, id, param| {
            if id == spa::param::ParamType::Format.as_raw()
                && let Some(p) = param
                && d.info.parse(p).is_ok()
            {
                log::info!("Wayland capture: {}x{} {:?}", d.info.size().width, d.info.size().height, d.info.format());
            }
        })
        .process(|stream, d| {
            // Only the newest picture matters.
            let mut newest = None;
            while let Some(b) = stream.dequeue_buffer() {
                newest = Some(b);
            }
            let Some(mut buffer) = newest else { return };
            let now = Instant::now();
            // Screens faster than the stream: skip, with some slack for jitter.
            if now + d.interval / 4 < d.next_due {
                return;
            }
            d.next_due = (d.next_due + d.interval).max(now);
            if let Some(frame) = buffer.datas_mut().first_mut().and_then(|b| copy(b, &d.info)) {
                d.slot.update(|s| s.frame = Some((frame, now)));
                if let Some(r) = d.ready.take() {
                    let _ = r.send(Ok(()));
                }
            }
        })
        .register()?;

    let params = format_params(o.fps);
    let mut params = [Pod::from_bytes(&params).context("building the format list")?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    main.run();
    Ok(())
}

fn copy(data: &mut spa::buffer::Data, info: &spa::param::video::VideoInfoRaw) -> Option<Frame> {
    let format = av_format(info.format())?;
    let (w, h) = (info.size().width as usize, info.size().height as usize);
    let (stride, offset, size) = (data.chunk().stride(), data.chunk().offset() as usize, data.chunk().size());
    if size == 0 || w == 0 || h == 0 {
        // Some compositors send empty buffers for cursor-only updates.
        return None;
    }
    let stride = if stride > 0 { stride as usize } else { w * 4 };
    let bytes = data.data()?.get(offset..)?;
    if stride < w * 4 || bytes.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let mut frame = Frame::picture(format, w as u32, h as u32).ok()?;
    let to = frame.stride(0);
    let r = frame.raw_mut();
    // SAFETY: the picture was just allocated with h lines of `to` bytes.
    let out = unsafe { std::slice::from_raw_parts_mut(r.data[0], to * h) };
    for (dst, src) in out.chunks_mut(to).zip(bytes.chunks(stride)) {
        dst[..w * 4].copy_from_slice(&src[..w * 4]);
    }
    Some(frame)
}

fn format_params(fps: u32) -> Vec<u8> {
    use spa::param::format::{FormatProperties as F, MediaSubtype, MediaType};
    use spa::utils::{Fraction, Rectangle};
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(F::MediaType, Id, MediaType::Video),
        spa::pod::property!(F::MediaSubtype, Id, MediaSubtype::Raw),
        spa::pod::property!(
            F::VideoFormat, Choice, Enum, Id,
            VideoFormat::BGRx, VideoFormat::BGRx, VideoFormat::BGRA, VideoFormat::RGBx, VideoFormat::RGBA,
        ),
        spa::pod::property!(
            F::VideoSize, Choice, Range, Rectangle,
            Rectangle { width: 1920, height: 1080 },
            Rectangle { width: 1, height: 1 },
            Rectangle { width: 16384, height: 16384 }
        ),
        spa::pod::property!(
            F::VideoFramerate, Choice, Range, Fraction,
            Fraction { num: fps, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 1000, denom: 1 }
        ),
    );
    spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &spa::pod::Value::Object(obj))
        .map(|r| r.0.into_inner())
        .unwrap_or_default()
}
