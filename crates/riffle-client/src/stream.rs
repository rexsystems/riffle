//! A running stream on the client.

use crate::sound;
use anyhow::{Context, Result};
use riffle_media::{Decoder, Frame};
use riffle_proto::{
    input::{InputEvent, InputSender, MAX_PADS},
    msg::{ClientMsg, HostMsg, Started},
    packet::{Audio, Down, Kind, MAX_DATAGRAM, Opener, Sealer, Up, decode},
    secure::{Receiver, Sender},
    video::{self, Reassembler},
};
use std::{
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Silence from the host that counts as a lost connection.
const GONE: Duration = Duration::from_secs(4);
/// Encoded frames waiting for the decoder before we give up and start fresh.
const MAX_WAITING: usize = 10;
/// The host repeats a rumble every 100 ms while it lasts.
const RUMBLE_STALE: Duration = Duration::from_millis(400);

/// A decoded picture, ready to be shown.
pub struct Picture {
    pub frame: Frame,
    /// When its last packet arrived.
    pub arrived: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Notice(String),
    /// The host ended the stream, or can't go on.
    Ended(Option<String>),
    /// The network connection broke; trying again may help.
    Lost(String),
}

/// Numbers for the overlay, over the last second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub fps: f32,
    pub mbps: f32,
    /// Capture to encoded, on the host.
    pub host_ms: f32,
    /// First to last packet of a frame.
    pub receive_ms: f32,
    pub decode_ms: f32,
    /// To the host and back.
    pub ping_ms: f32,
    pub loss_percent: f32,
    pub width: u32,
    pub height: u32,
    /// Since the start.
    pub lost_frames: u64,
    pub repaired_frames: u64,
    pub decoder: &'static str,
}

impl Stats {
    /// Time from the picture being taken until it can be shown.
    pub fn latency_ms(&self) -> f32 {
        self.host_ms + self.ping_ms / 2.0 + self.receive_ms + self.decode_ms
    }
}

#[derive(Default)]
struct Tally {
    frames: u32,
    bytes: u64,
    host_us: u64,
    receive_us: u64,
    decoded: u32,
    decode_us: u64,
    ping_us: Option<u64>,
    expected: u32,
    received: u32,
}

struct Shared {
    udp: UdpSocket,
    opener: Mutex<Opener>,
    sealer: Mutex<Sealer>,
    input: Mutex<InputSender>,
    frames: Mutex<Reassembler>,
    to_decode: mpsc::SyncSender<video::Frame>,
    sound: Option<mpsc::SyncSender<Audio>>,
    picture: Mutex<Option<Picture>>,
    tally: Mutex<Tally>,
    stats: Mutex<Stats>,
    /// Motor strengths per controller, and when the host last said so.
    rumble: Mutex<[Option<(u8, u8, Instant)>; MAX_PADS as usize]>,
    heard: Mutex<Instant>,
    start: Instant,
    stop: AtomicBool,
    events: Mutex<mpsc::Sender<Event>>,
    wake: Box<dyn Fn() + Send + Sync>,
}

pub struct Stream {
    pub info: Started,
    shared: Arc<Shared>,
    events: Mutex<mpsc::Receiver<Event>>,
    tcp: Mutex<Sender>,
}

impl Stream {
    pub(crate) fn start(
        host: SocketAddr,
        info: Started,
        tx: Sender,
        rx: Receiver,
        hardware: bool,
        wake: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Self> {
        let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        udp.connect(host).context("no route to the host")?;
        // Room for a whole keyframe while this thread isn't scheduled.
        let _ = socket2::SockRef::from(&udp).set_recv_buffer_size(4 << 20);
        udp.set_read_timeout(Some(Duration::from_millis(100)))?;
        let decoder = Decoder::open(info.codec, hardware)?;
        let (to_decode, decode_rx) = mpsc::sync_channel(MAX_WAITING);
        let (events_tx, events) = mpsc::channel();
        let shared = Arc::new(Shared {
            udp,
            opener: Mutex::new(Opener::new(&info.key_to_client.0, info.session)),
            sealer: Mutex::new(Sealer::new(&info.key_to_host.0, info.session)),
            input: Mutex::default(),
            frames: Mutex::new(Reassembler::new()),
            to_decode,
            sound: if info.audio { sound::spawn().ok() } else { None },
            picture: Mutex::new(None),
            tally: Mutex::default(),
            stats: Mutex::default(),
            rumble: Mutex::default(),
            heard: Mutex::new(Instant::now()),
            start: Instant::now(),
            stop: AtomicBool::new(false),
            events: Mutex::new(events_tx),
            wake,
        });
        let run = |name: &str, f: Box<dyn FnOnce(&Shared) + Send>| {
            let s = shared.clone();
            thread::Builder::new().name(name.into()).spawn(move || f(&s))
        };
        run("receive", Box::new(Shared::receive))?;
        run("decode", Box::new(move |s| s.decode(decoder, &decode_rx)))?;
        run("tick", Box::new(Shared::tick))?;
        run("control", Box::new(move |s| s.control(rx)))?;
        Ok(Self { info, shared, events: Mutex::new(events), tcp: Mutex::new(tx) })
    }

    /// Newest picture nobody has taken yet.
    pub fn take_picture(&self) -> Option<Picture> {
        lock(&self.shared.picture).take()
    }

    /// Next thing that happened, if any.
    pub fn event(&self) -> Option<Event> {
        lock(&self.events).try_recv().ok()
    }

    pub fn stats(&self) -> Stats {
        *lock(&self.shared.stats)
    }

    /// How strongly the heavy and the light motor of a controller should run.
    pub fn rumble(&self, pad: u8) -> (u8, u8) {
        let all = lock(&self.shared.rumble);
        match all.get(pad as usize).copied().flatten() {
            Some((strong, weak, at)) if at.elapsed() < RUMBLE_STALE => (strong, weak),
            _ => (0, 0),
        }
    }

    /// Sends right away, on the calling thread.
    pub fn input(&self, e: InputEvent) {
        lock(&self.shared.input).push(e);
        self.shared.send_input();
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Every input is on its way before the socket goes quiet.
        self.input(InputEvent::ReleaseAll);
        self.shared.stop.store(true, Relaxed);
        let mut tcp = lock(&self.tcp);
        let _ = tcp.send(&ClientMsg::Stop);
        tcp.close();
    }
}

impl Shared {
    fn over(&self) -> bool {
        self.stop.load(Relaxed)
    }

    fn emit(&self, e: Event) {
        let _ = lock(&self.events).send(e);
        (self.wake)();
    }

    fn send(&self, m: &Up) {
        let mut out = Vec::with_capacity(256);
        lock(&self.sealer).seal_msg(Kind::ToHost, m, &mut out);
        let _ = self.udp.send(&out);
    }

    fn send_input(&self) {
        let due = lock(&self.input).due(Instant::now());
        if let Some((first, events)) = due {
            self.send(&Up::Input { first, events });
        }
    }

    fn receive(&self) {
        let mut buf = [0; MAX_DATAGRAM + 64];
        while !self.over() {
            let Ok(n) = self.udp.recv(&mut buf) else {
                // Nothing for a while, or the host's port is closed for now.
                thread::sleep(Duration::from_micros(200));
                continue;
            };
            let now = Instant::now();
            let mut opener = lock(&self.opener);
            let Some((kind, body)) = opener.open(&mut buf[..n]) else { continue };
            drop(opener);
            *lock(&self.heard) = now;
            lock(&self.tally).bytes += n as u64;
            match kind {
                Kind::Video => {
                    lock(&self.frames).push(body, now);
                    self.collect(now);
                }
                Kind::Audio => {
                    if let (Some(s), Ok(p)) = (&self.sound, decode::<Audio>(body)) {
                        let _ = s.try_send(p);
                    }
                }
                Kind::ToClient => match decode(body) {
                    Ok(Down::Pong { time_us }) => {
                        let us = (self.start.elapsed().as_micros() as u64).saturating_sub(time_us);
                        let mut t = lock(&self.tally);
                        // The best of a second: the others waited behind video.
                        t.ping_us = Some(t.ping_us.map_or(us, |p| p.min(us)));
                    }
                    Ok(Down::InputAck { next }) => {
                        lock(&self.input).ack(next);
                        self.send_input();
                    }
                    Ok(Down::Rumble { pad, strong, weak }) => {
                        if let Some(r) = lock(&self.rumble).get_mut(pad as usize) {
                            *r = Some((strong, weak, now));
                        }
                    }
                    // Newer hosts may say things we don't know.
                    Err(_) => {}
                },
                Kind::ToHost => {}
            }
        }
    }

    /// Moves complete frames to the decoder and asks for what is missing.
    fn collect(&self, now: Instant) {
        loop {
            let event = lock(&self.frames).poll(now);
            match event {
                Some(video::Event::Frame(f)) => {
                    {
                        let mut t = lock(&self.tally);
                        t.frames += 1;
                        t.host_us += f.host_us as u64;
                        t.receive_us += f.spread.as_micros() as u64;
                    }
                    if self.to_decode.try_send(f).is_err() {
                        log::debug!("the decoder can't keep up");
                        lock(&self.frames).restart();
                    }
                }
                Some(video::Event::Lost(lost)) => self.send(&Up::Keyframe { lost }),
                None => return,
            }
        }
    }

    fn decode(&self, mut decoder: Decoder, rx: &mpsc::Receiver<video::Frame>) {
        while !self.over() {
            let Ok(f) = rx.recv_timeout(Duration::from_millis(100)) else { continue };
            let start = Instant::now();
            let mut newest = None;
            if let Err(e) = decoder.decode(&f.data, |p| newest = Some(p)) {
                log::debug!("frame {}: {e:#}", f.number);
                lock(&self.frames).restart();
            }
            let mut t = lock(&self.tally);
            t.decoded += 1;
            t.decode_us += start.elapsed().as_micros() as u64;
            drop(t);
            if let Some(frame) = newest {
                let mut s = lock(&self.stats);
                (s.width, s.height, s.decoder) = (frame.width(), frame.height(), decoder.used());
                drop(s);
                // An older picture that wasn't shown yet is outdated now.
                *lock(&self.picture) = Some(Picture { frame, arrived: start });
                (self.wake)();
            }
        }
    }

    /// Everything that happens by the clock.
    fn tick(&self) {
        let _precise = PreciseTimer::new();
        let (mut ping, mut report, mut second) = (None::<Instant>, Instant::now(), Instant::now());
        while !self.over() {
            let now = Instant::now();
            // Often at first: the host starts sending after the first ping.
            let pause = if now - self.start < Duration::from_secs(2) { 50 } else { 250 };
            if ping.is_none_or(|t| now - t >= Duration::from_millis(pause)) {
                ping = Some(now);
                self.send(&Up::Ping { time_us: self.start.elapsed().as_micros() as u64 });
            }
            self.send_input();
            self.collect(now);
            if now - report >= Duration::from_millis(250) {
                report = now;
                let (expected, received) = lock(&self.opener).take_report();
                self.send(&Up::Report { expected, received });
                let mut t = lock(&self.tally);
                t.expected += expected;
                t.received += received;
            }
            if now - second >= Duration::from_secs(1) {
                self.summarize((now - second).as_secs_f32());
                second = now;
            }
            let silent = now - *lock(&self.heard);
            if silent > GONE {
                self.stop.store(true, Relaxed);
                self.emit(Event::Lost("The host went silent.".into()));
            }
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn summarize(&self, seconds: f32) {
        let t = std::mem::take(&mut *lock(&self.tally));
        let (lost, repaired) = {
            let f = lock(&self.frames);
            (f.lost_frames, f.repaired_frames)
        };
        let mean = |us: u64, n: u32| us as f32 / n.max(1) as f32 / 1000.0;
        let mut s = lock(&self.stats);
        s.fps = t.frames as f32 / seconds;
        s.mbps = t.bytes as f32 * 8.0 / 1e6 / seconds;
        s.host_ms = mean(t.host_us, t.frames);
        s.receive_ms = mean(t.receive_us, t.frames);
        s.decode_ms = mean(t.decode_us, t.decoded);
        if let Some(p) = t.ping_us {
            s.ping_ms = p as f32 / 1000.0;
        }
        s.loss_percent = t.expected.saturating_sub(t.received) as f32 * 100.0 / t.expected.max(1) as f32;
        (s.lost_frames, s.repaired_frames) = (lost, repaired);
    }

    fn control(&self, mut rx: Receiver) {
        let mut reason = None;
        loop {
            match rx.recv::<HostMsg>() {
                Ok(HostMsg::Notice(n)) => self.emit(Event::Notice(n)),
                Ok(HostMsg::Error { message, .. }) => reason = Some(message),
                Ok(HostMsg::Ended) => {
                    self.stop.store(true, Relaxed);
                    return self.emit(Event::Ended(reason));
                }
                Ok(HostMsg::Started(_) | HostMsg::Welcome(_)) => {}
                Err(e) => {
                    if !self.stop.swap(true, Relaxed) {
                        log::debug!("control channel: {e:#}");
                        self.emit(Event::Lost("The connection to the host broke.".into()));
                    }
                    return;
                }
            }
        }
    }
}

/// Windows sleeps in steps of 15 ms unless somebody asks for better.
struct PreciseTimer;

impl PreciseTimer {
    fn new() -> Self {
        #[cfg(windows)]
        // SAFETY: no pointers involved.
        unsafe {
            windows::Win32::Media::timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for PreciseTimer {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: undoes new().
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}
