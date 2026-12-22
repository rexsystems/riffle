//! What the app remembers: settings and computers it has paired with.

use anyhow::{Context, Result};
use riffle_proto::{
    identity::{PublicKey, write_private},
    msg::{Codec, StreamRequest},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    /// As big as the screen in front of the player.
    #[default]
    Screen,
    /// Whatever the host shows.
    Host,
    Fixed(u32, u32),
}

impl Resolution {
    pub const CHOICES: [Resolution; 6] = [
        Resolution::Screen,
        Resolution::Host,
        Resolution::Fixed(1280, 720),
        Resolution::Fixed(1920, 1080),
        Resolution::Fixed(2560, 1440),
        Resolution::Fixed(3840, 2160),
    ];

    pub fn label(self) -> String {
        match self {
            Resolution::Screen => "Match this screen".into(),
            Resolution::Host => "Same as the other computer".into(),
            Resolution::Fixed(3840, 2160) => "4K".into(),
            Resolution::Fixed(_, h) => format!("{h}p"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mouse {
    /// Relative motion, for games that turn a camera.
    #[default]
    Game,
    /// The pointer goes where this computer's pointer is.
    Desktop,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub resolution: Resolution,
    pub fps: u32,
    /// `None` picks one that suits resolution and frame rate.
    pub mbps: Option<u32>,
    /// `None` lets both computers find the best one they share.
    pub codec: Option<Codec>,
    pub hardware_decoding: bool,
    pub vsync: bool,
    pub audio: bool,
    pub fullscreen: bool,
    pub mouse: Mouse,
    /// Alt+Tab, the Windows key and the like go to the other computer.
    pub system_keys: bool,
    pub stats: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            resolution: Resolution::Screen,
            fps: 60,
            mbps: None,
            codec: None,
            hardware_decoding: true,
            vsync: false,
            audio: true,
            fullscreen: true,
            mouse: Mouse::Game,
            system_keys: true,
            stats: false,
        }
    }
}

/// Local networks have room to spare, so this aims for "looks like the real
/// thing", not for "just good enough".
pub fn suggested_mbps(width: u32, height: u32, fps: u32) -> u32 {
    let pixels = (width as f64 * height as f64 / (1920.0 * 1080.0)).powf(0.8);
    let rate = (fps as f64 / 60.0).powf(0.6);
    ((40.0 * pixels * rate).round() as u32).clamp(10, 250)
}

impl Settings {
    /// `screen` is the size of the monitor the window is on.
    pub fn request(&self, screen: (u32, u32), can_decode_in_hardware: bool, app: Option<u32>) -> StreamRequest {
        let (width, height) = match self.resolution {
            Resolution::Screen => screen,
            Resolution::Host => (0, 0),
            Resolution::Fixed(w, h) => (w, h),
        };
        let for_rate = if width == 0 { screen } else { (width, height) };
        let mbps = self.mbps.unwrap_or_else(|| suggested_mbps(for_rate.0, for_rate.1, self.fps));
        let codecs = match self.codec {
            // H.264 is always possible, so nobody ends up without a picture.
            Some(c) if c != Codec::H264 => vec![c, Codec::H264],
            Some(c) => vec![c],
            // HEVC looks better at the same rate but is slow without a GPU.
            None if self.hardware_decoding && can_decode_in_hardware => vec![Codec::Hevc, Codec::H264],
            None => vec![Codec::H264],
        };
        StreamRequest { width, height, fps: self.fps, bitrate_kbps: mbps * 1000, codecs, audio: self.audio, shard_size: 0, app }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    pub name: String,
    pub key: PublicKey,
    /// Where it was last seen.
    pub address: String,
    #[serde(default)]
    pub macs: Vec<String>,
    /// Connect as soon as the app starts.
    #[serde(default)]
    pub connect_on_start: bool,
    /// Names of what can be started there.
    #[serde(default)]
    pub apps: Vec<String>,
}

impl Computer {
    pub fn mac_bytes(&self) -> Vec<[u8; 6]> {
        self.macs.iter().filter_map(|m| riffle_proto::wol::parse_mac(m)).collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub settings: Settings,
    pub computers: Vec<Computer>,
}

fn path() -> PathBuf {
    riffle_host::config::dir().join("client.json")
}

impl Store {
    pub fn load() -> Result<Self> {
        let path = path();
        match std::fs::read_to_string(&path) {
            Ok(t) => serde_json::from_str(&t).with_context(|| format!("{} has a mistake in it", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn save(&self) -> Result<()> {
        write_private(&path(), serde_json::to_string_pretty(self)?.as_bytes())
    }

    pub fn by_id(&self, id: &str) -> Option<&Computer> {
        self.computers.iter().find(|c| c.key.id() == id)
    }

    pub fn by_id_mut(&mut self, id: &str) -> Option<&mut Computer> {
        self.computers.iter_mut().find(|c| c.key.id() == id)
    }

    /// Finds a computer by what a person would type: name, id or address. The
    /// newest pairing wins, since a reinstalled computer has a new key.
    pub fn find(&self, text: &str) -> Option<&Computer> {
        self.computers.iter().rev().find(|c| {
            c.name.eq_ignore_ascii_case(text) || c.key.id() == text || c.address == text || c.address.split(':').next() == Some(text)
        })
    }

    pub fn add(&mut self, c: Computer) {
        self.computers.retain(|o| o.key != c.key);
        self.computers.push(c);
    }
}

pub fn identity() -> Result<riffle_proto::identity::Identity> {
    riffle_proto::identity::Identity::load_or_create(&riffle_host::config::dir().join("identity.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_grow_with_the_picture() {
        assert_eq!(suggested_mbps(1920, 1080, 60), 40);
        assert!((60..80).contains(&suggested_mbps(2560, 1440, 60)));
        assert!((110..130).contains(&suggested_mbps(3840, 2160, 60)));
        assert!((50..70).contains(&suggested_mbps(1920, 1080, 120)));
    }

    #[test]
    fn a_picture_is_always_possible() {
        let s = Settings { codec: Some(Codec::Av1), ..Default::default() };
        assert_eq!(s.request((1920, 1080), true, None).codecs, [Codec::Av1, Codec::H264]);
        assert_eq!(Settings::default().request((1920, 1080), false, None).codecs, [Codec::H264]);
        let r = Settings { resolution: Resolution::Host, ..Default::default() }.request((2560, 1440), true, Some(1));
        assert_eq!((r.width, r.height, r.app), (0, 0, Some(1)));
        assert!(r.bitrate_kbps > 60_000);
    }

    #[test]
    fn a_reinstalled_computer_is_found() {
        let c = |n| Computer {
            name: "PC".into(),
            key: PublicKey([n; 32]),
            address: "10.0.0.2:48710".into(),
            macs: vec![],
            connect_on_start: false,
            apps: vec![],
        };
        let mut s = Store::default();
        s.add(c(1));
        s.add(c(2));
        for text in ["pc", "10.0.0.2", "10.0.0.2:48710"] {
            assert_eq!(s.find(text).unwrap().key, PublicKey([2; 32]));
        }
    }

    #[test]
    fn old_files_still_load() {
        let s: Store = serde_json::from_str(r#"{ "settings": { "fps": 120, "resolution": { "fixed": [1920, 1080] } } }"#).unwrap();
        assert_eq!((s.settings.fps, s.settings.resolution, s.settings.audio), (120, Resolution::Fixed(1920, 1080), true));
    }
}
