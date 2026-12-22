//! Wake-on-LAN and the addresses it needs.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
};

fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut p = [0xFF; 102];
    for chunk in p[6..].chunks_exact_mut(6) {
        chunk.copy_from_slice(&mac);
    }
    p
}

/// Broadcast addresses of every IPv4 network this computer is on.
pub fn broadcasts() -> Vec<Ipv4Addr> {
    let mut all = vec![Ipv4Addr::BROADCAST];
    for i in if_addrs::get_if_addrs().unwrap_or_default() {
        if let if_addrs::IfAddr::V4(v4) = i.addr
            && let Some(b) = v4.broadcast
            && !all.contains(&b)
        {
            all.push(b);
        }
    }
    all
}

/// Wakes a computer. Sent on every network, since a sleeping computer can't say
/// which one it is on.
pub fn wake(macs: &[[u8; 6]], last_ip: Option<IpAddr>) -> io::Result<()> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.set_broadcast(true)?;
    let mut targets: Vec<IpAddr> = broadcasts().into_iter().map(IpAddr::V4).collect();
    targets.extend(last_ip.filter(IpAddr::is_ipv4));
    let mut sent = false;
    for mac in macs {
        for ip in &targets {
            for port in [9, 7] {
                sent |= s.send_to(&magic_packet(*mac), SocketAddr::new(*ip, port)).is_ok();
            }
        }
    }
    if sent { Ok(()) } else { Err(io::Error::other("no network to send the wake-up packet on")) }
}

pub fn format_mac(mac: [u8; 6]) -> String {
    mac.map(|b| format!("{b:02x}")).join(":")
}

pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0; 6];
    let mut parts = s.trim().split([':', '-']);
    for b in &mut out {
        let p = parts.next()?;
        *b = (p.len() == 2).then(|| u8::from_str_radix(p, 16).ok())??;
    }
    (parts.next().is_none() && out != [0; 6]).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_shape() {
        let p = magic_packet([1, 2, 3, 4, 5, 6]);
        assert_eq!(p[..6], [0xFF; 6]);
        assert!(p[6..].chunks(6).all(|c| c == [1, 2, 3, 4, 5, 6]) && p.len() == 102);
    }

    #[test]
    fn macs() {
        let m = [0xaa, 0, 1, 2, 3, 0xff];
        assert_eq!(parse_mac(&format_mac(m)), Some(m));
        assert_eq!(parse_mac("AA-00-01-02-03-FF"), Some(m));
        assert_eq!(parse_mac("00:00:00:00:00:00"), None);
        assert_eq!(parse_mac("aa:bb"), None);
    }
}
