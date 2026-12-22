//! Messages on the encrypted control channel (TCP).

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];

    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
            Codec::Av1 => "AV1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StreamRequest {
    /// 0 x 0 means "whatever the host's screen is".
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// Codecs the client can decode, best first.
    pub codecs: Vec<Codec>,
    pub audio: bool,
    /// Bytes of video per UDP packet.
    pub shard_size: u16,
    /// Index into [`Welcome::apps`]; `None` streams the desktop as it is.
    pub app: Option<u32>,
}

/// Biggest payload that fits a normal 1500 byte Ethernet frame.
pub const SHARD_SIZE_LAN: u16 = 1344;
/// Fits inside VPN tunnels such as WireGuard and Tailscale (1280 byte MTU).
pub const SHARD_SIZE_VPN: u16 = 1136;

impl StreamRequest {
    /// The request comes from the network: bring it into a range every part of
    /// the host can handle.
    pub fn sanitized(mut self) -> Self {
        let auto = self.width == 0 || self.height == 0;
        (self.width, self.height) = if auto {
            (0, 0)
        } else {
            (self.width.clamp(320, 7680) & !1, self.height.clamp(200, 4320) & !1)
        };
        self.fps = self.fps.clamp(10, 480);
        self.bitrate_kbps = self.bitrate_kbps.clamp(500, 500_000);
        self.shard_size = self.shard_size.clamp(512, SHARD_SIZE_LAN) & !63;
        self.codecs.truncate(8);
        if self.codecs.is_empty() {
            self.codecs.push(Codec::H264);
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClientMsg {
    Start(StreamRequest),
    Stop,
    /// Put the host to sleep.
    Sleep,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Welcome {
    pub name: String,
    pub os: String,
    pub version: String,
    /// Hardware addresses, remembered by the client for Wake-on-LAN.
    pub macs: Vec<[u8; 6]>,
    pub apps: Vec<String>,
}

/// AES-128 key that stays out of logs.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key(pub [u8; 16]);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(…)")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Started {
    pub session: u32,
    /// For UDP, one per direction, new for every session.
    pub key_to_host: Key,
    pub key_to_client: Key,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub codec: Codec,
    pub encoder: String,
    pub hardware: bool,
    pub audio: bool,
    /// Whether the host can create virtual controllers and pointers.
    pub input: InputSupport,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSupport {
    pub keyboard_mouse: bool,
    pub controllers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    NotPaired,
    Busy,
    Capture,
    Internal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HostMsg {
    Welcome(Welcome),
    Started(Started),
    /// The stream can't go on, or couldn't start.
    Error { code: ErrorCode, message: String },
    /// Something the player should know while the stream keeps running.
    Notice(String),
    Ended,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_requests_are_tamed() {
        let r = StreamRequest {
            width: u32::MAX,
            height: 1,
            fps: 0,
            bitrate_kbps: u32::MAX,
            codecs: vec![],
            audio: true,
            shard_size: 0,
            app: Some(9),
        }
        .sanitized();
        assert_eq!((r.width, r.height, r.fps, r.bitrate_kbps), (7680, 200, 10, 500_000));
        assert_eq!(r.shard_size, 512);
        assert_eq!(r.codecs, [Codec::H264]);
    }

    #[test]
    fn packet_sizes_are_kept() {
        for s in [SHARD_SIZE_LAN, SHARD_SIZE_VPN] {
            let r = StreamRequest { width: 0, height: 0, fps: 60, bitrate_kbps: 1000, codecs: vec![], audio: false, shard_size: s, app: None };
            assert!(r.sanitized().shard_size > s - 64);
        }
    }
}
