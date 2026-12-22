//! A real host and a real client on this computer, talking through a network
//! that loses packets.

use riffle_client::{Connection, Event, Stream};
use riffle_host::{Host, Options};
use riffle_media::capture::Method;
use riffle_proto::{
    identity::Identity,
    msg::{Codec, SHARD_SIZE_LAN, StreamRequest},
};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("riffle-test-{}", rand::random::<u64>())))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn host(dir: &Folder) -> Host {
    Host::start(Options { dir: dir.0.clone(), port: Some(0), capture: Some(Method::Test) }).unwrap()
}

fn local(port: u16) -> SocketAddr {
    ([127, 0, 0, 1], port).into()
}

fn request() -> StreamRequest {
    StreamRequest {
        width: 0,
        height: 0,
        fps: 60,
        bitrate_kbps: 15_000,
        codecs: vec![Codec::H264],
        audio: false,
        shard_size: SHARD_SIZE_LAN,
        app: None,
    }
}

/// Forwards TCP and UDP on one port to the host, dropping some UDP packets.
fn bad_network(to: SocketAddr, loss_permille: Arc<AtomicU32>) -> SocketAddr {
    let (tcp, udp) = loop {
        let tcp = TcpListener::bind("127.0.0.1:0").unwrap();
        if let Ok(udp) = UdpSocket::bind(tcp.local_addr().unwrap()) {
            break (tcp, udp);
        }
    };
    let addr = tcp.local_addr().unwrap();
    thread::spawn(move || {
        for a in tcp.incoming().flatten() {
            let b = TcpStream::connect(to).unwrap();
            for (mut from, mut into) in [(a.try_clone().unwrap(), b.try_clone().unwrap()), (b, a)] {
                thread::spawn(move || {
                    let _ = io::copy(&mut from, &mut into);
                    let _ = into.shutdown(std::net::Shutdown::Both);
                });
            }
        }
    });
    let udp = Arc::new(udp);
    thread::spawn(move || {
        let routes: Arc<Mutex<HashMap<SocketAddr, Arc<UdpSocket>>>> = Arc::default();
        let mut buf = [0; 2000];
        while let Ok((n, from)) = udp.recv_from(&mut buf) {
            let route = routes
                .lock()
                .unwrap()
                .entry(from)
                .or_insert_with(|| {
                    let s = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
                    s.connect(to).unwrap();
                    let (back, out, loss) = (s.clone(), udp.clone(), loss_permille.clone());
                    thread::spawn(move || {
                        let mut buf = [0; 2000];
                        while let Ok(n) = back.recv(&mut buf) {
                            if rand::random_range(0..1000) >= loss.load(Relaxed) {
                                let _ = out.send_to(&buf[..n], from);
                            }
                        }
                    });
                    s
                })
                .clone();
            if rand::random_range(0..1000) >= loss_permille.load(Relaxed) {
                let _ = route.send(&buf[..n]);
            }
        }
    });
    addr
}

/// Pictures shown and longest pause between two of them.
fn watch(s: &Stream, time: Duration) -> (u32, Duration) {
    let (start, mut last) = (Instant::now(), Instant::now());
    let (mut n, mut pause) = (0, Duration::ZERO);
    while start.elapsed() < time {
        if s.take_picture().is_some() {
            n += 1;
            pause = pause.max(last.elapsed());
            last = Instant::now();
        }
        if let Some(e) = s.event() {
            assert!(matches!(e, Event::Notice(_)), "{e:?}");
        }
        thread::sleep(Duration::from_millis(1));
    }
    (n, pause)
}

#[test]
fn pair_stream_lose_packets_and_come_back() {
    let dir = Folder::new();
    let host = host(&dir);
    let me = Identity::generate().unwrap();
    let loss = Arc::new(AtomicU32::new(0));
    let addr = bad_network(local(host.port()), loss.clone());

    // Strangers get nothing.
    let e = Connection::open(addr, &me, &host.key()).err().unwrap();
    assert!(e.is::<riffle_client::NotPaired>(), "{e:#}");
    assert!(riffle_client::pair(addr, &me, "000000", "x").is_err() || host.status().code.as_deref() == Some("000000"));

    let code = host.status().code.unwrap();
    let (key, _) = riffle_client::pair(addr, &me, &code, "Test laptop").unwrap();
    assert_eq!(key, host.key());
    assert_ne!(host.status().code.unwrap(), code, "a code works once");
    assert_eq!(host.status().paired[0].name, "Test laptop");

    let c = Connection::open(addr, &me, &key).unwrap();
    let s = c.stream(request(), false, || {}).unwrap();
    assert_eq!((s.info.width, s.info.height), (1280, 720));
    watch(&s, Duration::from_millis(700));
    let (n, _) = watch(&s, Duration::from_secs(3));
    let clean = s.stats();
    println!("clean:   {n} pictures in 3 s, {:.1} ms latency, {clean:?}", clean.latency_ms());
    assert!(n > 150, "only {n} pictures in 3 s");
    assert_eq!(clean.lost_frames, 0);
    assert_eq!(host.status().streaming.unwrap().client, "Test laptop");

    // Someone else has to wait.
    let other = Identity::generate().unwrap();
    let code = host.status().code.unwrap();
    riffle_client::pair(addr, &other, &code, "Test laptop").unwrap();
    let busy = Connection::open(addr, &other, &key).unwrap().stream(request(), false, || {}).err().unwrap();
    assert!(busy.to_string().contains("is playing"), "{busy:#}");

    loss.store(20, Relaxed);
    watch(&s, Duration::from_secs(1));
    let (n, pause) = watch(&s, Duration::from_secs(4));
    let bad = s.stats();
    println!("2% loss: {n} pictures in 4 s, longest pause {pause:?}, {bad:?}");
    assert!(n > 160, "only {n} pictures in 4 s with 2% loss");
    assert!(bad.repaired_frames > 5);
    assert!(pause < Duration::from_millis(700), "stuck for {pause:?}");

    // The same computer may take over its own stream after a crash.
    loss.store(0, Relaxed);
    let s2 = Connection::open(addr, &me, &key).unwrap().stream(request(), false, || {}).unwrap();
    assert!(watch(&s2, Duration::from_secs(2)).0 > 60);
    drop(s);
    assert!(watch(&s2, Duration::from_secs(1)).0 > 30, "the old window ended the new stream");
    drop(s2);
    let start = Instant::now();
    while host.status().streaming.is_some() {
        assert!(start.elapsed() < Duration::from_secs(2), "the host didn't notice");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn silence_is_reported_as_lost() {
    let dir = Folder::new();
    let host = host(&dir);
    let me = Identity::generate().unwrap();
    let loss = Arc::new(AtomicU32::new(0));
    let addr = bad_network(local(host.port()), loss.clone());
    let (key, _) = riffle_client::pair(addr, &me, &host.status().code.unwrap(), "x").unwrap();
    let s = Connection::open(addr, &me, &key).unwrap().stream(request(), false, || {}).unwrap();
    watch(&s, Duration::from_millis(500));
    loss.store(1000, Relaxed);
    let start = Instant::now();
    loop {
        if let Some(Event::Lost(_)) = s.event() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8));
        thread::sleep(Duration::from_millis(10));
    }
}
