//! Finding hosts: the client shouts on the local network, hosts answer.

use crate::{DEFAULT_PORT, PROTOCOL_VERSION, identity::PublicKey, wol};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

const QUESTION: &[u8; 8] = b"RIFFLE?\0";
const ANSWER: &[u8; 8] = b"RIFFLE!\0";
/// Questions are padded to at least the size of the answer, so a host can't be
/// used to amplify traffic towards somebody else.
const QUESTION_LEN: usize = 256;

/// What a host says about itself to anyone on the network. Nothing here is
/// secret and nothing here is trusted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beacon {
    pub version: u8,
    /// [`PublicKey::id`] of the host.
    pub id: String,
    pub name: String,
    pub port: u16,
    pub busy: bool,
}

impl Beacon {
    pub fn new(key: &PublicKey, name: &str, port: u16, busy: bool) -> Self {
        Self { version: PROTOCOL_VERSION, id: key.id(), name: name.chars().take(48).collect(), port, busy }
    }
}

pub fn is_question(packet: &[u8]) -> bool {
    packet.len() >= QUESTION_LEN && packet.starts_with(QUESTION)
}

pub fn answer(beacon: &Beacon) -> Vec<u8> {
    let mut out = ANSWER.to_vec();
    out.extend(postcard::to_stdvec(beacon).unwrap_or_default());
    out.truncate(QUESTION_LEN);
    out
}

fn parse_answer(packet: &[u8]) -> Option<Beacon> {
    let mut b: Beacon = postcard::from_bytes(packet.strip_prefix(ANSWER)?).ok()?;
    b.name = b.name.chars().filter(|c| !c.is_control()).take(48).collect();
    Some(b)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub beacon: Beacon,
    pub addr: SocketAddr,
}

/// Asks the network, plus any addresses already known, and collects answers for
/// `wait`. Known addresses make this work across VPNs and routed networks.
pub fn scan(known: &[SocketAddr], wait: Duration) -> Result<Vec<Found>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    socket.set_broadcast(true)?;
    let mut question = QUESTION.to_vec();
    question.resize(QUESTION_LEN, 0);
    let mut targets: Vec<SocketAddr> = known.iter().copied().filter(SocketAddr::is_ipv4).collect();
    targets.extend(wol::broadcasts().into_iter().map(|b| SocketAddr::new(IpAddr::V4(b), DEFAULT_PORT)));

    let start = Instant::now();
    let mut found: HashMap<String, Found> = HashMap::new();
    let mut asked = 0;
    let mut buf = [0; 1500];
    while start.elapsed() < wait {
        // Ask twice: one lost broadcast shouldn't hide a computer.
        if asked == 0 || (asked == 1 && start.elapsed() > wait / 3) {
            asked += 1;
            for t in &targets {
                let _ = socket.send_to(&question, t);
            }
        }
        socket.set_read_timeout(Some(Duration::from_millis(40)))?;
        if let Ok((n, from)) = socket.recv_from(&mut buf)
            && let Some(beacon) = parse_answer(&buf[..n])
        {
            let addr = SocketAddr::new(from.ip(), beacon.port);
            found.entry(beacon.id.clone()).or_insert(Found { beacon, addr });
        }
    }
    let mut all: Vec<_> = found.into_values().collect();
    all.sort_by(|a, b| (&a.beacon.name, &a.beacon.id).cmp(&(&b.beacon.name, &b.beacon.id)));
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn asks_and_answers() {
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = host.local_addr().unwrap();
        let beacon = Beacon::new(&PublicKey([4; 32]), "Living room", addr.port(), false);
        let reply = answer(&beacon);
        assert!(reply.len() <= QUESTION_LEN);
        thread::spawn(move || {
            let mut buf = [0; 1500];
            while let Ok((n, from)) = host.recv_from(&mut buf) {
                assert!(is_question(&buf[..n]));
                host.send_to(&reply, from).unwrap();
            }
        });
        let found = scan(&[addr], Duration::from_millis(250)).unwrap();
        assert!(found.contains(&Found { beacon, addr }), "{found:?}");
    }

    #[test]
    fn longest_name_still_fits() {
        let b = Beacon::new(&PublicKey([255; 32]), &"🎮".repeat(99), u16::MAX, true);
        assert_eq!(parse_answer(&answer(&b)), Some(b));
    }

    #[test]
    fn ignores_junk() {
        assert_eq!(parse_answer(b"RIFFLE!\0\xff\xff\xff"), None);
        assert!(!is_question(QUESTION));
    }
}
