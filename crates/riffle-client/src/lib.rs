//! The side of Riffle you play on: connecting, receiving, decoding, sending
//! input. The window lives in the `riffle` crate.

mod sound;
mod stream;

use anyhow::{Context, Result, bail};
use riffle_proto::{
    identity::{Identity, PublicKey},
    msg::{ClientMsg, HostMsg, SHARD_SIZE_LAN, SHARD_SIZE_VPN, StreamRequest, Welcome},
    secure::{self, Card, Receiver, Sender},
};
use std::{
    net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs},
    time::Duration,
};
pub use stream::{Event, Picture, Stats, Stream};

const CONNECT: Duration = Duration::from_secs(3);

/// Turns what a person types ("192.168.1.5", "desktop", "desktop:4000") into an
/// address.
pub fn resolve(text: &str) -> Result<SocketAddr> {
    let text = text.trim();
    let all: Vec<SocketAddr> = match text.to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => (text, riffle_proto::DEFAULT_PORT)
            .to_socket_addrs()
            .with_context(|| format!("\"{text}\" can't be found on the network"))?
            .collect(),
    };
    // The host listens on IPv4.
    all.into_iter().find(SocketAddr::is_ipv4).with_context(|| format!("\"{text}\" has no IPv4 address"))
}

fn dial(addr: SocketAddr) -> Result<TcpStream> {
    TcpStream::connect_timeout(&addr, CONNECT).with_context(|| format!("{addr} doesn't answer"))
}

/// Pairs with a host using the code it shows. Returns its key and name.
pub fn pair(addr: SocketAddr, me: &Identity, code: &str, my_name: &str) -> Result<(PublicKey, String)> {
    let (key, card) = secure::pair_client(&mut dial(addr)?, me, code, Card { name: my_name.into() })?;
    Ok((key, card.name))
}

/// A connection to a paired host, before anything is streamed.
pub struct Connection {
    pub welcome: Welcome,
    pub addr: SocketAddr,
    tx: Sender,
    rx: Receiver,
}

/// Why connecting failed in a way the user can fix.
#[derive(Debug)]
pub struct NotPaired;

impl std::fmt::Display for NotPaired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host doesn't know this computer; pair again")
    }
}

impl std::error::Error for NotPaired {}

impl Connection {
    pub fn open(addr: SocketAddr, me: &Identity, host: &PublicKey) -> Result<Self> {
        let (tx, mut rx) = secure::session_client(dial(addr)?, me, host)?;
        rx.set_timeout(Some(Duration::from_secs(5)))?;
        match rx.recv()? {
            HostMsg::Welcome(welcome) => Ok(Self { welcome, addr, tx, rx }),
            HostMsg::Error { code: riffle_proto::msg::ErrorCode::NotPaired, .. } => Err(NotPaired.into()),
            HostMsg::Error { message, .. } => bail!(message),
            other => bail!("unexpected answer {other:?}"),
        }
    }

    pub fn sleep_host(mut self) -> Result<()> {
        self.tx.send(&ClientMsg::Sleep)
    }

    /// Starts streaming. `wake` is called from another thread whenever
    /// [`Stream::take_picture`] or [`Stream::events`] have something new.
    pub fn stream(mut self, mut request: StreamRequest, hardware: bool, wake: impl Fn() + Send + Sync + 'static) -> Result<Stream> {
        request.shard_size = shard_size(self.addr.ip());
        self.tx.send(&ClientMsg::Start(request))?;
        // The host may have to ask its user for permission to share the screen.
        self.rx.set_timeout(Some(Duration::from_secs(130)))?;
        loop {
            match self.rx.recv()? {
                HostMsg::Started(s) => {
                    self.rx.set_timeout(None)?;
                    return Stream::start(self.addr, s, self.tx, self.rx, hardware, Box::new(wake));
                }
                HostMsg::Error { message, .. } => bail!(message),
                HostMsg::Notice(n) => log::info!("host: {n}"),
                HostMsg::Ended | HostMsg::Welcome(_) => {}
            }
        }
    }
}

/// Tailscale and other carrier-grade ranges mean a tunnel with small packets.
fn shard_size(ip: IpAddr) -> u16 {
    match ip {
        IpAddr::V4(v4) if v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]) => SHARD_SIZE_VPN,
        _ => SHARD_SIZE_LAN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(resolve(" 10.0.0.5 ").unwrap(), "10.0.0.5:48710".parse().unwrap());
        assert_eq!(resolve("10.0.0.5:99").unwrap(), "10.0.0.5:99".parse().unwrap());
        assert_eq!(resolve("localhost").unwrap(), "127.0.0.1:48710".parse().unwrap());
        assert!(resolve("no such host!").is_err());
    }

    #[test]
    fn tunnels_get_small_packets() {
        assert_eq!(shard_size("192.168.0.2".parse().unwrap()), SHARD_SIZE_LAN);
        assert_eq!(shard_size("100.101.2.3".parse().unwrap()), SHARD_SIZE_VPN);
        assert_eq!(shard_size("100.1.2.3".parse().unwrap()), SHARD_SIZE_LAN);
    }
}
