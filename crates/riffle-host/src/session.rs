//! One running stream: capture, encoding, sound, input and the UDP packets that
//! carry them.

use crate::{config::Paired, inject::Injector, rumble::Motors, system::Awake};
use anyhow::Result;
use riffle_media::{Pipeline, audio, capture};
use riffle_proto::{
    input::{InputReceiver, MAX_PADS},
    msg::{ErrorCode, HostMsg, Key, Started, StreamRequest},
    packet::{Audio, Down, Kind, MAX_DATAGRAM, Opener, Sealer, Up},
    secure::Sender,
    video::Packetizer,
};
use std::{
    net::{SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Silence from the client that ends the stream.
const GONE: Duration = Duration::from_secs(8);
/// How long to keep trying after the screen went away, e.g. during a
/// resolution change, a UAC prompt or a driver restart.
const PATIENCE: Duration = Duration::from_secs(30);

/// Pause between repeated rumble messages; clients stop after a few without.
const RUMBLE_AGAIN: Duration = Duration::from_millis(100);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Peer {
    addr: Option<SocketAddr>,
    heard: Instant,
}

/// Loss recovery and quality, steered by the client's reports.
struct Control {
    /// Highest frame the client reported as lost.
    lost: u32,
    parity_permille: u32,
    kbps: u32,
    max_kbps: u32,
    last_loss: Option<Instant>,
    last_change: Instant,
}

const MIN_PARITY: u32 = 20;
const MAX_PARITY: u32 = 400;

impl Control {
    fn new(kbps: u32) -> Self {
        Self { lost: 0, parity_permille: MIN_PARITY, kbps, max_kbps: kbps, last_loss: None, last_change: Instant::now() }
    }

    fn report(&mut self, expected: u32, received: u32, now: Instant) {
        if expected < 20 {
            return;
        }
        let loss = expected.saturating_sub(received) * 1000 / expected;
        if loss > 0 {
            self.last_loss = Some(now);
            self.parity_permille = self.parity_permille.max(MIN_PARITY + loss * 3).min(MAX_PARITY);
        }
        // More than parity should have to fix: the network is full. A little
        // loss is normal on Wi-Fi and says nothing about the rate.
        if loss > 50 && now - self.last_change > Duration::from_secs(1) {
            self.kbps = (self.kbps * 3 / 4).max(self.max_kbps / 10).max(1000);
            self.last_change = now;
        }
        let calm = self.last_loss.is_none_or(|t| now - t > Duration::from_secs(5));
        if calm && now - self.last_change > Duration::from_secs(3) {
            self.parity_permille = (self.parity_permille * 3 / 4).max(MIN_PARITY);
            if self.kbps < self.max_kbps {
                self.kbps = (self.kbps * 6 / 5).min(self.max_kbps);
            }
            self.last_change = now;
        }
    }
}

pub struct Session {
    pub client: Paired,
    pub since: Instant,
    pub started: Started,
    udp: Arc<UdpSocket>,
    opener: Mutex<Opener>,
    sealer: Mutex<Sealer>,
    peer: Mutex<Peer>,
    input: Mutex<(InputReceiver, Injector)>,
    control: Mutex<Control>,
    pub kbps: AtomicU32,
    stop: AtomicBool,
    tcp: Arc<Mutex<Sender>>,
}

pub struct Setup {
    pub client: Paired,
    pub request: StreamRequest,
    pub options: capture::Options,
    pub udp: Arc<UdpSocket>,
    pub tcp: Arc<Mutex<Sender>>,
}

impl Session {
    /// Opens the screen, tells the client and starts streaming.
    pub fn start(s: Setup) -> Result<Arc<Self>> {
        let awake = Awake::new();
        let pipeline = Pipeline::open(&s.options, &s.request)?;
        let motors = Arc::new(Motors::default());
        let injector = Injector::new(s.options.display, motors.clone());
        let (width, height) = pipeline.size();
        let started = Started {
            session: rand::random(),
            key_to_host: Key(rand::random()),
            key_to_client: Key(rand::random()),
            width,
            height,
            fps: s.request.fps,
            codec: pipeline.codec(),
            encoder: pipeline.describe(),
            hardware: pipeline.is_hardware(),
            audio: s.request.audio,
            input: injector.support(),
        };
        log::info!(
            "streaming to {}: {width}x{height} at {} fps, {} with {}",
            s.client.name, started.fps, started.codec.label(), started.encoder
        );
        let me = Arc::new(Self {
            client: s.client,
            since: Instant::now(),
            udp: s.udp,
            opener: Mutex::new(Opener::new(&started.key_to_host.0, started.session)),
            sealer: Mutex::new(Sealer::new(&started.key_to_client.0, started.session)),
            peer: Mutex::new(Peer { addr: None, heard: Instant::now() }),
            input: Mutex::new((InputReceiver::default(), injector)),
            control: Mutex::new(Control::new(s.request.bitrate_kbps)),
            kbps: AtomicU32::new(s.request.bitrate_kbps),
            stop: AtomicBool::new(false),
            tcp: s.tcp,
            started,
        });
        lock(&me.tcp).send(&HostMsg::Started(me.started.clone()))?;
        let (v, options, request) = (me.clone(), s.options, s.request);
        let with_audio = request.audio;
        thread::Builder::new().name("video".into()).spawn(move || {
            v.video(pipeline, options, request);
            v.stop();
            drop(awake);
        })?;
        if me.started.input.controllers {
            let r = me.clone();
            thread::Builder::new().name("rumble-out".into()).spawn(move || r.rumble(&motors))?;
        }
        if with_audio {
            let a = me.clone();
            thread::Builder::new().name("audio".into()).spawn(move || a.audio())?;
        }
        Ok(me)
    }

    pub fn is_over(&self) -> bool {
        self.stop.load(Relaxed)
    }

    pub fn stop(&self) {
        if !self.stop.swap(true, Relaxed) {
            log::info!("stream to {} ended after {} s", self.client.name, self.since.elapsed().as_secs());
            self.input_release();
            let _ = lock(&self.tcp).send(&HostMsg::Ended);
        }
    }

    fn input_release(&self) {
        lock(&self.input).1.apply(riffle_proto::input::InputEvent::ReleaseAll);
    }

    fn tell(&self, m: HostMsg) {
        let _ = lock(&self.tcp).send(&m);
    }

    /// Handles one UDP packet for this session. Runs on the socket's thread, so
    /// input reaches the game without another hand-over.
    pub fn packet(&self, data: &mut [u8], from: SocketAddr) {
        let mut opener = lock(&self.opener);
        let Some((Kind::ToHost, body)) = opener.open(data) else { return };
        let Ok(msg) = riffle_proto::packet::decode::<Up>(body) else { return };
        drop(opener);
        {
            let mut p = lock(&self.peer);
            p.heard = Instant::now();
            // Follows the client when its address changes, e.g. to Wi-Fi.
            if p.addr != Some(from) {
                log::debug!("client is at {from}");
                p.addr = Some(from);
            }
        }
        match msg {
            Up::Ping { time_us } => self.reply(&Down::Pong { time_us }),
            Up::Input { first, events } => {
                if self.is_over() {
                    return;
                }
                let mut input = lock(&self.input);
                let (receiver, injector) = &mut *input;
                for e in receiver.accept(first, &events) {
                    injector.apply(*e);
                }
                let next = receiver.next();
                drop(input);
                self.reply(&Down::InputAck { next });
            }
            Up::Keyframe { lost } => {
                let mut c = lock(&self.control);
                c.lost = c.lost.max(lost);
            }
            Up::Report { expected, received } => lock(&self.control).report(expected, received, Instant::now()),
        }
    }

    fn reply(&self, m: &Down) {
        let mut out = Vec::with_capacity(128);
        lock(&self.sealer).seal_msg(Kind::ToClient, m, &mut out);
        self.send(&out);
    }

    fn send(&self, packet: &[u8]) {
        let addr = lock(&self.peer).addr;
        if let Some(a) = addr {
            // A full buffer or a missing route is just another lost packet.
            let _ = self.udp.send_to(packet, a);
        }
    }

    fn client_is_gone(&self) -> bool {
        lock(&self.peer).heard.elapsed() > GONE
    }

    fn wait_for_client(&self) -> bool {
        while !self.is_over() && !self.client_is_gone() {
            if lock(&self.peer).addr.is_some() {
                return true;
            }
            thread::sleep(Duration::from_millis(2));
        }
        false
    }

    fn video(self: &Arc<Self>, pipeline: Pipeline, options: capture::Options, request: StreamRequest) {
        if !self.wait_for_client() {
            self.tell(HostMsg::Error {
                code: ErrorCode::Internal,
                message: "No packets from your computer reach the host. Allow Riffle in the host's firewall (UDP).".into(),
            });
            return;
        }
        // Two frames of room: a slow network slows the capture down instead of
        // filling a queue with old pictures.
        let (tx, rx) = mpsc::sync_channel::<Picture>(2);
        let me = self.clone();
        let sender = thread::Builder::new().name("video-send".into()).spawn(move || me.send_pictures(&rx, request.shard_size));
        let mut pipeline = Some(pipeline);
        // Number the packetizer will give the most recent keyframe.
        let (mut sent, mut last_key) = (0u32, 0u32);
        let mut trouble: Option<Instant> = None;
        while !self.is_over() {
            if self.client_is_gone() {
                log::info!("nothing heard from {} for {} s", self.client.name, GONE.as_secs());
                break;
            }
            let Some(p) = &mut pipeline else {
                let since = *trouble.get_or_insert_with(Instant::now);
                match Pipeline::open(&options, &request) {
                    Ok(p) => {
                        let (w, h) = p.size();
                        log::info!("the screen is back: {w}x{h}, {}", p.describe());
                        pipeline = Some(p);
                    }
                    Err(e) if since.elapsed() > PATIENCE => {
                        self.tell(HostMsg::Error { code: ErrorCode::Capture, message: format!("The host lost its screen: {e:#}") });
                        break;
                    }
                    Err(e) => {
                        log::debug!("no screen yet: {e:#}");
                        thread::sleep(Duration::from_millis(250));
                    }
                }
                continue;
            };
            let (want_key, kbps) = {
                let c = lock(&self.control);
                // A request naming an older frame is answered by the keyframe
                // that is already on its way.
                (last_key != 0 && c.lost >= last_key, c.kbps)
            };
            let mut closed = false;
            let r = p.set_bitrate(kbps).and_then(|()| {
                p.step(want_key, |e| {
                    sent += 1;
                    if e.key {
                        last_key = sent;
                    }
                    let pic = Picture { data: e.data.to_vec(), key: e.key, host_us: e.at.elapsed().as_micros() as u32 };
                    closed = tx.send(pic).is_err();
                })
            });
            self.kbps.store(kbps, Relaxed);
            match r {
                Ok(()) => trouble = None,
                Err(e) => {
                    log::info!("the screen changed: {e:#}");
                    pipeline = None;
                }
            }
            if closed {
                break;
            }
        }
        drop(tx);
        if let Ok(t) = sender {
            let _ = t.join();
        }
    }

    /// Tells the client how its controllers should shake.
    fn rumble(&self, motors: &Motors) {
        // What was sent, how often in a row, and when.
        let mut sent = [((0, 0), 3u8, Instant::now()); MAX_PADS as usize];
        while !self.is_over() {
            for (pad, (last, times, at)) in sent.iter_mut().enumerate() {
                let now = motors.get(pad as u8);
                if now != *last {
                    (*last, *times) = (now, 0);
                } else if at.elapsed() < RUMBLE_AGAIN || (now == (0, 0) && *times >= 3) {
                    continue;
                }
                *times = times.saturating_add(1);
                *at = Instant::now();
                self.reply(&Down::Rumble { pad: pad as u8, strong: now.0, weak: now.1 });
            }
            thread::sleep(Duration::from_millis(4));
        }
    }

    fn send_pictures(&self, rx: &mpsc::Receiver<Picture>, shard_size: u16) {
        let mut packetizer = Packetizer::new();
        let mut out = Vec::with_capacity(MAX_DATAGRAM);
        while let Ok(p) = rx.recv() {
            let parity = lock(&self.control).parity_permille;
            let shards = packetizer.split(&p.data, p.key, p.host_us, shard_size, parity);
            // A keyframe in one burst overflows the buffers of switches and
            // access points. Stay below gigabit speed.
            const BURST: usize = 32;
            let gap = Duration::from_nanos((BURST * (shard_size as usize + 100) * 8) as u64 * 1_000_000_000 / 800_000_000);
            let start = Instant::now();
            for (i, (header, body)) in shards.iter().enumerate() {
                if i > 0 && i % BURST == 0 {
                    let due = start + gap * (i / BURST) as u32;
                    let now = Instant::now();
                    if due > now {
                        thread::sleep(due - now);
                    }
                }
                lock(&self.sealer).seal(Kind::Video, &[&header, body], &mut out);
                self.send(&out);
            }
        }
    }

    fn audio(self: Arc<Self>) {
        if !self.wait_for_client() {
            return;
        }
        // Goes on across device changes, so the client never sees it jump back.
        let seq = Arc::new(AtomicU32::new(0));
        let mut told = false;
        while !self.is_over() {
            let r = audio::Encoder::new(160).and_then(|encoder| self.record(encoder, seq.clone()));
            if let Err(e) = r {
                log::info!("sound: {e:#}");
                if !std::mem::replace(&mut told, true) {
                    self.tell(HostMsg::Notice(format!("Sound isn't available right now: {e:#}")));
                }
                thread::sleep(Duration::from_secs(1));
            }
        }
    }

    fn record(self: &Arc<Self>, mut encoder: audio::Encoder, seq: Arc<AtomicU32>) -> Result<()> {
        let me = self.clone();
        let mut previous = vec![];
        let mut out = Vec::with_capacity(MAX_DATAGRAM);
        audio::record_speakers(move |samples| {
            if let Ok(data) = encoder.encode(samples)
                && !data.is_empty()
            {
                let packet = Audio { seq: seq.fetch_add(1, Relaxed) + 1, data, previous: std::mem::take(&mut previous) };
                lock(&me.sealer).seal_msg(Kind::Audio, &packet, &mut out);
                me.send(&out);
                previous = packet.data;
            }
            !me.is_over()
        })
    }
}

struct Picture {
    data: Vec<u8>,
    key: bool,
    host_us: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_follows_the_network() {
        let mut c = Control::new(50_000);
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        c.report(1000, 990, at(100));
        assert_eq!((c.kbps, c.parity_permille), (50_000, 50), "a little loss only adds parity");
        for i in 0..40 {
            c.report(1000, 800, at(2000 + i * 250));
        }
        assert!(c.kbps < 10_000 && c.kbps >= 5000, "{}", c.kbps);
        assert_eq!(c.parity_permille, MAX_PARITY);
        for i in 0..400 {
            c.report(1000, 1000, at(12_000 + i * 250));
        }
        assert_eq!((c.kbps, c.parity_permille), (50_000, MIN_PARITY));
    }

    #[test]
    fn tiny_reports_say_nothing() {
        let mut c = Control::new(50_000);
        c.report(3, 1, Instant::now() + Duration::from_secs(9));
        assert_eq!((c.kbps, c.parity_permille), (50_000, MIN_PARITY));
    }
}
