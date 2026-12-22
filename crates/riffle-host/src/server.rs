//! Listens for clients, pairs them and starts streams.

use crate::{
    config::{Config, Paired},
    local::{self, Command, Device, Status, Streaming},
    session::{Session, Setup},
    system,
};
use anyhow::{Context, Result, bail};
use rand::Rng;
use riffle_media::capture;
use riffle_proto::{
    discovery::{self, Beacon},
    identity::{Identity, PublicKey},
    msg::{ClientMsg, ErrorCode, HostMsg, InputSupport, Welcome},
    packet::{MAX_DATAGRAM, PACKET_MAGIC},
    secure::{self, Card, Purpose, Receiver, Sender},
};
use std::{
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::Duration,
};

/// Wrong codes in a row before pairing pauses until someone at the host asks
/// for a new code. A guesser gets 10 tries at a million possibilities.
const MAX_WRONG: u32 = 10;
/// Codes change after this many wrong ones.
const WRONG_PER_CODE: u32 = 3;
const MAX_CONNECTIONS: usize = 24;

pub struct Options {
    /// Where settings and keys are kept.
    pub dir: PathBuf,
    /// Replaces the configured port for this run; 0 picks a free one.
    pub port: Option<u16>,
    /// Replaces the configured capture method for this run.
    pub capture: Option<capture::Method>,
}

struct Pairing {
    code: String,
    wrong: u32,
}

impl Pairing {
    fn new() -> Self {
        Self { code: new_code(), wrong: 0 }
    }

    fn code(&self) -> Option<&str> {
        (self.wrong < MAX_WRONG).then_some(&self.code)
    }

    fn failed(&mut self) {
        self.wrong += 1;
        if self.wrong.is_multiple_of(WRONG_PER_CODE) {
            self.code = new_code();
        }
    }
}

fn new_code() -> String {
    format!("{:06}", rand::rng().random_range(0..1_000_000))
}

struct Shared {
    dir: PathBuf,
    port: u16,
    identity: Identity,
    capture: Option<capture::Method>,
    config: Mutex<Config>,
    pairing: Mutex<Pairing>,
    /// Held during a pairing attempt: one guess at a time.
    pair_gate: Mutex<()>,
    session: Mutex<Option<Arc<Session>>>,
    /// Serializes starting streams.
    starting: Mutex<()>,
    connections: AtomicUsize,
    udp: Arc<UdpSocket>,
    quit: (Mutex<bool>, Condvar),
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A running host.
pub struct Host(Arc<Shared>);

impl Host {
    pub fn start(o: Options) -> Result<Self> {
        let config = Config::load(&o.dir)?;
        let identity = Identity::load_or_create(&o.dir.join("identity.json"))?;
        let port = o.port.unwrap_or(config.settings.port);
        let (tcp, udp) = listen(port)?;
        let port = tcp.local_addr()?.port();
        let shared = Arc::new(Shared {
            dir: o.dir,
            port,
            identity,
            capture: o.capture,
            config: Mutex::new(config),
            pairing: Mutex::new(Pairing::new()),
            pair_gate: Mutex::new(()),
            session: Mutex::new(None),
            starting: Mutex::new(()),
            connections: AtomicUsize::new(0),
            udp: Arc::new(udp),
            quit: (Mutex::new(false), Condvar::new()),
        });
        let s = shared.clone();
        thread::Builder::new().name("udp".into()).spawn(move || s.udp_loop())?;
        let s = shared.clone();
        thread::Builder::new().name("tcp".into()).spawn(move || s.tcp_loop(&tcp))?;
        let s = shared.clone();
        local::serve(&shared.dir, move |c| s.command(c))?;
        // Finding out which encoders work takes a moment; do it before anyone
        // waits for a stream.
        thread::spawn(|| {
            for (name, codecs) in riffle_media::encode::hardware_encoders() {
                log::info!("{name}: {}", codecs.iter().map(|c| c.label()).collect::<Vec<_>>().join(", "));
            }
        });
        log::info!("{} is ready on port {port}", lock(&shared.config).settings.name);
        Ok(Self(shared))
    }

    pub fn port(&self) -> u16 {
        self.0.port
    }

    pub fn key(&self) -> PublicKey {
        self.0.identity.public
    }

    pub fn status(&self) -> Status {
        self.0.status()
    }

    /// Runs until the app asks the host to quit.
    pub fn wait(&self) {
        let (flag, changed) = &self.0.quit;
        let guard = lock(flag);
        drop(changed.wait_while(guard, |q| !*q));
        self.0.stop_session();
        local::clean_up(&self.0.dir);
    }
}

fn listen(port: u16) -> Result<(TcpListener, UdpSocket)> {
    let any = Ipv4Addr::UNSPECIFIED;
    for _ in 0..20 {
        let tcp = TcpListener::bind((any, port))
            .with_context(|| format!("port {port} is taken; is Riffle already running?"))?;
        let chosen = tcp.local_addr()?.port();
        match UdpSocket::bind((any, chosen)) {
            Ok(udp) => {
                // Room for a whole keyframe.
                let _ = socket2::SockRef::from(&udp).set_send_buffer_size(4 << 20);
                return Ok((tcp, udp));
            }
            Err(_) if port == 0 => continue,
            Err(e) => return Err(e).with_context(|| format!("UDP port {port} is taken")),
        }
    }
    bail!("no free port")
}

impl Shared {
    fn running(&self) -> Option<Arc<Session>> {
        lock(&self.session).clone().filter(|s| !s.is_over())
    }

    fn stop_session(&self) {
        let old = lock(&self.session).take();
        if let Some(s) = old {
            s.stop();
        }
    }

    fn udp_loop(&self) {
        let mut buf = [0; MAX_DATAGRAM + 64];
        loop {
            let (n, from) = match self.udp.recv_from(&mut buf) {
                Ok(r) => r,
                Err(e) => {
                    // Windows reports clients that went away here.
                    log::trace!("udp: {e}");
                    thread::sleep(Duration::from_micros(200));
                    continue;
                }
            };
            let packet = &mut buf[..n];
            if packet.first() == Some(&PACKET_MAGIC) {
                let session = lock(&self.session).clone();
                if let Some(s) = session {
                    s.packet(packet, from);
                }
            } else if discovery::is_question(packet) {
                let name = lock(&self.config).settings.name.clone();
                let beacon = Beacon::new(&self.identity.public, &name, self.port, self.running().is_some());
                let _ = self.udp.send_to(&discovery::answer(&beacon), from);
            }
        }
    }

    fn tcp_loop(self: &Arc<Self>, tcp: &TcpListener) {
        for s in tcp.incoming() {
            let Ok(stream) = s else {
                thread::sleep(Duration::from_millis(50));
                continue;
            };
            if self.connections.fetch_add(1, SeqCst) >= MAX_CONNECTIONS {
                self.connections.fetch_sub(1, SeqCst);
                continue;
            }
            let me = self.clone();
            let spawned = thread::Builder::new().name("client".into()).spawn(move || {
                let from = stream.peer_addr();
                if let Err(e) = me.connection(stream) {
                    log::debug!("connection from {from:?}: {e:#}");
                }
                me.connections.fetch_sub(1, SeqCst);
            });
            if spawned.is_err() {
                self.connections.fetch_sub(1, SeqCst);
            }
        }
    }

    fn connection(self: &Arc<Self>, mut stream: TcpStream) -> Result<()> {
        match secure::accept(&mut stream)? {
            Purpose::Pair => self.pair(stream),
            Purpose::Session => {
                let (key, tx, rx) = secure::session_host(stream, &self.identity)?;
                let known = lock(&self.config).find(&key).cloned();
                self.client(known, tx, rx)
            }
        }
    }

    fn pair(&self, mut stream: TcpStream) -> Result<()> {
        let Ok(_gate) = self.pair_gate.try_lock() else { bail!("somebody else is pairing") };
        let Some(code) = lock(&self.pairing).code().map(str::to_string) else { bail!("pairing is paused") };
        let card = Card { name: lock(&self.config).settings.name.clone() };
        let save = |key, client: Card| {
            *lock(&self.pairing) = Pairing::new();
            let name = if client.name.trim().is_empty() { "Unnamed device".into() } else { client.name };
            log::info!("paired with {name}");
            let mut c = lock(&self.config);
            c.add(name, key);
            c.save(&self.dir)
        };
        match secure::pair_host(&mut stream, &self.identity, &code, card, save) {
            Ok(()) => Ok(()),
            Err(e) => {
                let wrong = {
                    let mut p = lock(&self.pairing);
                    p.failed();
                    p.wrong
                };
                log::warn!("somebody at {:?} failed to pair ({wrong} in a row): {e:#}", stream.peer_addr());
                // Slows guessing down further, and costs a person nothing.
                thread::sleep(Duration::from_millis(500));
                Err(e)
            }
        }
    }

    fn client(self: &Arc<Self>, known: Option<Paired>, mut tx: Sender, mut rx: Receiver) -> Result<()> {
        let Some(client) = known else {
            tx.send(&HostMsg::Error { code: ErrorCode::NotPaired, message: "This computer isn't paired with the host any more.".into() })?;
            bail!("unknown device");
        };
        let apps = self.apps();
        tx.send(&HostMsg::Welcome(Welcome {
            name: lock(&self.config).settings.name.clone(),
            os: system::os_name(),
            version: env!("CARGO_PKG_VERSION").into(),
            macs: system::macs(),
            apps: apps.iter().map(|a| a.name.clone()).collect(),
        }))?;
        let tx = Arc::new(Mutex::new(tx));
        let mut mine: Option<Arc<Session>> = None;
        let result = loop {
            let msg = match rx.recv::<ClientMsg>() {
                Ok(m) => m,
                Err(e) => break Err(e),
            };
            match msg {
                ClientMsg::Start(request) => {
                    let request = request.sanitized();
                    let app = request.app.and_then(|i| apps.get(i as usize)).cloned();
                    match self.start_stream(&client, request, &tx) {
                        Ok(s) => mine = Some(s),
                        Err((code, message)) => {
                            log::warn!("can't stream to {}: {message}", client.name);
                            lock(&tx).send(&HostMsg::Error { code, message })?;
                            continue;
                        }
                    }
                    if let Some(a) = app
                        && let Err(e) = system::launch(&a)
                    {
                        lock(&tx).send(&HostMsg::Notice(format!("{e:#}")))?;
                    }
                }
                ClientMsg::Stop => {
                    if let Some(s) = mine.take() {
                        s.stop();
                    }
                }
                ClientMsg::Sleep => {
                    self.stop_session();
                    if let Err(e) = system::sleep() {
                        lock(&tx).send(&HostMsg::Notice(format!("The host can't sleep: {e:#}")))?;
                    }
                }
            }
        };
        if let Some(s) = mine {
            s.stop();
        }
        result
    }

    fn apps(&self) -> Vec<crate::config::App> {
        let mut all = system::known_apps();
        all.extend(lock(&self.config).settings.apps.clone());
        all
    }

    fn capture_options(&self) -> capture::Options {
        let c = lock(&self.config);
        capture::Options {
            method: self.capture.unwrap_or(c.settings.capture),
            display: c.settings.display,
            fps: 0,
            token_file: Some(self.dir.join("wayland-screen")),
        }
    }

    fn start_stream(
        &self,
        client: &Paired,
        request: riffle_proto::msg::StreamRequest,
        tcp: &Arc<Mutex<Sender>>,
    ) -> Result<Arc<Session>, (ErrorCode, String)> {
        let _one = lock(&self.starting);
        if let Some(s) = self.running() {
            // The same device coming back, e.g. after its Wi-Fi dropped, takes
            // its old stream over.
            if s.client.key != client.key {
                return Err((ErrorCode::Busy, format!("{} is playing on this host right now.", s.client.name)));
            }
        }
        self.stop_session();
        let options = self.capture_options();
        // The old stream may need a moment to let go of the screen.
        let mut tries = 0;
        let session = loop {
            let setup = Setup {
                client: client.clone(),
                request: request.clone(),
                options: options.clone(),
                udp: self.udp.clone(),
                tcp: tcp.clone(),
            };
            match Session::start(setup) {
                Ok(s) => break s,
                Err(e) if tries < 3 && cfg!(windows) => {
                    log::debug!("trying again: {e:#}");
                    tries += 1;
                    thread::sleep(Duration::from_millis(300));
                }
                Err(e) => return Err((ErrorCode::Capture, format!("The host can't show its screen: {e:#}"))),
            }
        };
        *lock(&self.session) = Some(session.clone());
        Ok(session)
    }

    fn status(&self) -> Status {
        let c = lock(&self.config);
        let session = self.running();
        let mut problems = vec![];
        if self.capture.unwrap_or(c.settings.capture) != c.settings.capture {
            problems.push("Started with a capture method from the command line.".into());
        }
        if self.port != c.settings.port {
            problems.push(format!("Listening on port {} until the host is restarted.", self.port));
        }
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            settings: c.settings.clone(),
            code: lock(&self.pairing).code().map(str::to_string),
            paired: c.paired.iter().map(|p| Device { id: p.key.id(), name: p.name.clone() }).collect(),
            streaming: session.as_ref().map(|s| Streaming {
                client: s.client.name.clone(),
                width: s.started.width,
                height: s.started.height,
                fps: s.started.fps,
                codec: s.started.codec.label().into(),
                encoder: s.started.encoder.clone(),
                kbps: s.kbps.load(SeqCst),
                seconds: s.since.elapsed().as_secs(),
            }),
            input: session.map_or(InputSupport::default(), |s| s.input_support()),
            problems,
        }
    }

    fn command(&self, c: Command) -> Result<Status> {
        match c {
            Command::Status => {}
            Command::NewCode => *lock(&self.pairing) = Pairing::new(),
            Command::Unpair(id) => {
                {
                    let mut c = lock(&self.config);
                    c.paired.retain(|p| p.key.id() != id);
                    c.save(&self.dir)?;
                }
                if self.running().is_some_and(|s| s.client.key.id() == id) {
                    self.stop_session();
                }
            }
            Command::Disconnect => self.stop_session(),
            Command::Settings(s) => {
                let mut c = lock(&self.config);
                c.settings = s;
                c.save(&self.dir)?;
            }
            Command::Quit => {
                *lock(&self.quit.0) = true;
                self.quit.1.notify_all();
            }
        }
        Ok(self.status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guessing_stops() {
        let mut p = Pairing::new();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..MAX_WRONG {
            seen.insert(p.code().expect("still open").to_string());
            p.failed();
        }
        assert!(p.code().is_none());
        assert!(seen.len() >= 3, "the code has to change");
        assert!(secure::normalize_code(&new_code()).is_some());
    }
}
