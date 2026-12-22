//! Real pictures through a real encoder and decoder.

use riffle_media::{
    Decoder, Pipeline,
    capture::{Method, Options},
};
use riffle_proto::msg::{Codec, SHARD_SIZE_LAN, StreamRequest};

fn request(width: u32, height: u32) -> StreamRequest {
    StreamRequest { width, height, fps: 120, bitrate_kbps: 20_000, codecs: vec![Codec::H264], audio: false, shard_size: SHARD_SIZE_LAN, app: None }
}

#[test]
fn test_picture_survives() {
    let options = Options { method: Method::Test, ..Default::default() };
    let mut p = Pipeline::open(&options, &request(0, 0)).unwrap();
    assert_eq!(p.size(), (1280, 720));
    let mut d = Decoder::open(p.codec(), false).unwrap();
    let mut pictures = 0;
    let mut last = None;
    for i in 0..40 {
        if i == 20 {
            p.set_bitrate(5000).unwrap();
        }
        p.step(i == 25, |e| {
            assert_eq!(e.key, i == 0 || i == 25, "frame {i}");
            let before = pictures;
            d.decode(e.data, |f| {
                assert_eq!((f.width(), f.height()), (1280, 720));
                pictures += 1;
                last = Some(f);
            })
            .unwrap();
            assert_eq!(pictures, before + 1, "the codec holds back a frame");
        })
        .unwrap();
    }
    assert_eq!(pictures, 40);
    // The test picture has saturated bars on top: colors must come out right.
    let rgba = riffle_media::to_rgba(&last.unwrap()).unwrap();
    let colorful = rgba.chunks(4).filter(|p| p[..3].iter().max().unwrap() - p[..3].iter().min().unwrap() > 200).count();
    assert!(colorful > 100_000, "{colorful} colorful pixels");
}

#[test]
fn scales_down_and_keeps_the_shape() {
    let options = Options { method: Method::Test, ..Default::default() };
    let p = Pipeline::open(&options, &request(1000, 480)).unwrap();
    assert_eq!(p.size(), (854, 480));
}

#[test]
fn starts_with_a_decodable_keyframe_only() {
    let options = Options { method: Method::Test, ..Default::default() };
    let mut p = Pipeline::open(&options, &request(640, 360)).unwrap();
    p.step(false, |e| assert!(e.key)).unwrap();
    let mut d = Decoder::open(Codec::H264, false).unwrap();
    let mut shown = 0;
    p.step(false, |e| drop(d.decode(e.data, |_| shown += 1))).unwrap();
    assert_eq!(shown, 0);
}
