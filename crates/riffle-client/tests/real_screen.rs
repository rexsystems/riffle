//! Streams the screen of the computer the test runs on. Needs a desktop, so it
//! only runs when asked: `cargo test --test real_screen -- --ignored --nocapture`

use riffle_client::{Connection, Event};
use riffle_host::{Host, Options};
use riffle_proto::{
    identity::Identity,
    input::{InputEvent, MouseButton},
    msg::{Codec, StreamRequest},
};
use std::time::{Duration, Instant};

#[test]
#[ignore = "needs a desktop"]
fn stream_this_screen() {
    let dir = std::env::temp_dir().join(format!("riffle-screen-{}", rand::random::<u64>()));
    let host = Host::start(Options { dir: dir.clone(), port: Some(0), capture: None }).unwrap();
    println!("screens: {:?}", riffle_media::displays::list());
    println!("hardware encoders: {:?}", riffle_media::encode::hardware_encoders());
    println!("missing for input: {:?}", host.status().missing);
    let me = Identity::generate().unwrap();
    let addr = ([127, 0, 0, 1], host.port()).into();
    let (key, _) = riffle_client::pair(addr, &me, &host.status().code.unwrap(), "test").unwrap();
    for (width, height) in [(0, 0), (1280, 720)] {
        let request = StreamRequest {
            width,
            height,
            fps: 60,
            bitrate_kbps: 20_000,
            codecs: vec![Codec::Hevc, Codec::H264],
            audio: true,
            shard_size: 0,
            app: None,
        };
        let c = Connection::open(addr, &me, &key).unwrap();
        println!("{:?}", c.welcome);
        let s = c.stream(request, true, || {}).unwrap();
        println!("{:?}", s.info);
        let (start, mut pictures, mut last) = (Instant::now(), 0, None);
        let mut step = 0u16;
        while start.elapsed() < Duration::from_secs(5) {
            if let Some(p) = s.take_picture() {
                pictures += 1;
                last = Some(p.frame);
            }
            while let Some(e) = s.event() {
                println!("{e:?}");
                assert!(matches!(e, Event::Notice(_)));
            }
            // Something has to move, or there is little to encode.
            step = step.wrapping_add(200);
            s.input(InputEvent::MoveTo { x: step, y: 30_000 });
            std::thread::sleep(Duration::from_millis(2));
        }
        s.input(InputEvent::Button { button: MouseButton::Left, down: true });
        let stats = s.stats();
        println!("{pictures} pictures, {:.1} ms, {stats:?}", stats.latency_ms());
        let last = last.expect("no picture at all");
        assert_eq!((last.width(), last.height()), (s.info.width, s.info.height));
        assert!(pictures > 30, "only {pictures} pictures");
        assert_eq!(stats.lost_frames, 0);
        // A picture file anyone can look at, without needing an image library.
        let rgba = riffle_media::to_rgba(&last).unwrap();
        let mut ppm = format!("P6 {} {} 255\n", last.width(), last.height()).into_bytes();
        ppm.extend(rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]));
        let file = std::env::temp_dir().join(format!("riffle-screen-{height}.ppm"));
        std::fs::write(&file, ppm).unwrap();
        println!("saved {}", file.display());
    }
    let _ = std::fs::remove_dir_all(dir);
}
