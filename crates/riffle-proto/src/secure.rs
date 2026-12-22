//! Pairing and the encrypted control channel.
//!
//! * Pairing: SPAKE2 turns the six digit code into a strong shared secret
//!   without letting anyone test guesses offline. That secret authenticates a
//!   Noise XX handshake in which both computers learn each other's public key.
//! * Sessions: Noise IK between two keys that already know each other.

use crate::{
    PROTOCOL_VERSION,
    identity::{Identity, PublicKey},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use snow::{HandshakeState, StatelessTransportState};
use spake2::{Ed25519Group, Identity as PakeId, Password, Spake2};
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::Arc,
    time::Duration,
};

pub(crate) const SESSION_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const PAIR_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
const MAGIC: [u8; 4] = *b"RFL\0";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_FRAME: usize = 65_535;
const TAG: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Pair,
    Session,
}

/// What each side tells the other when pairing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub name: String,
}

impl Card {
    /// Names end up in lists and logs on the other computer.
    fn tidy(mut self) -> Self {
        self.name = self.name.chars().filter(|c| !c.is_control()).take(64).collect();
        self
    }
}

fn write_frame(s: &mut impl Write, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= MAX_FRAME, "message too long");
    let mut buf = Vec::with_capacity(data.len() + 2);
    buf.extend_from_slice(&(data.len() as u16).to_be_bytes());
    buf.extend_from_slice(data);
    s.write_all(&buf)?;
    Ok(())
}

fn read_frame(s: &mut impl Read) -> Result<Vec<u8>> {
    let mut len = [0; 2];
    s.read_exact(&mut len)?;
    let mut data = vec![0; u16::from_be_bytes(len) as usize];
    s.read_exact(&mut data)?;
    Ok(data)
}

fn prologue(p: Purpose) -> [u8; 6] {
    let [a, b, c, d] = MAGIC;
    [a, b, c, d, PROTOCOL_VERSION, p as u8]
}

/// Opens a connection for `purpose`. The host answers with its version, so a
/// mismatch gives a sentence instead of a failed handshake.
fn greet(s: &mut TcpStream, p: Purpose) -> Result<()> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.write_all(&prologue(p))?;
    let mut reply = [0; 5];
    s.read_exact(&mut reply).context("no answer from the other computer")?;
    ensure!(reply[..4] == MAGIC, "that port belongs to another program");
    ensure!(
        reply[4] == PROTOCOL_VERSION,
        "the two computers run different Riffle versions; update both"
    );
    Ok(())
}

/// Host side of [`greet`].
pub fn accept(s: &mut TcpStream) -> Result<Purpose> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    s.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let mut hello = [0; 6];
    s.read_exact(&mut hello)?;
    ensure!(hello[..4] == MAGIC, "not a Riffle client");
    let mut reply = [0; 5];
    reply[..4].copy_from_slice(&MAGIC);
    reply[4] = PROTOCOL_VERSION;
    s.write_all(&reply)?;
    ensure!(hello[4] == PROTOCOL_VERSION, "client speaks protocol {}", hello[4]);
    match hello[5] {
        0 => Ok(Purpose::Pair),
        1 => Ok(Purpose::Session),
        n => bail!("unknown purpose {n}"),
    }
}

// ---- pairing ---------------------------------------------------------------

/// Codes are shown as "123 456"; accept any spacing.
pub fn normalize_code(code: &str) -> Option<String> {
    let digits: String = code.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    (digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn pake_ids() -> (PakeId, PakeId) {
    (PakeId::new(b"riffle client"), PakeId::new(b"riffle host"))
}

fn psk(key: Vec<u8>) -> Result<[u8; 32]> {
    key.try_into().map_err(|_| anyhow!("unexpected key length"))
}

fn remote_key(hs: &HandshakeState) -> Result<PublicKey> {
    Ok(PublicKey(hs.get_remote_static().context("no remote key")?.try_into()?))
}

/// Client side of pairing. Returns the host's key and name.
pub fn pair_client(s: &mut TcpStream, me: &Identity, code: &str, card: Card) -> Result<(PublicKey, Card)> {
    let code = normalize_code(code).context("the code has six digits")?;
    greet(s, Purpose::Pair)?;
    let (a, b) = pake_ids();
    let (state, out) = Spake2::<Ed25519Group>::start_a(&Password::new(code.as_bytes()), &a, &b);
    write_frame(s, &out)?;
    let theirs = read_frame(s).context("the host isn't accepting new devices right now")?;
    let key = psk(state.finish(&theirs).map_err(|e| anyhow!("pairing failed: {e:?}"))?)?;

    let prologue = prologue(Purpose::Pair);
    let mut hs = snow::Builder::new(PAIR_PATTERN.parse()?)
        .prologue(&prologue)?
        .local_private_key(&me.private)?
        .psk(3, &key)?
        .build_initiator()?;
    let mut buf = vec![0; MAX_FRAME];
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(s, &buf[..n])?;
    hs.read_message(&read_frame(s)?, &mut buf)?;
    let n = hs.write_message(&postcard::to_stdvec(&card)?, &mut buf)?;
    write_frame(s, &buf[..n])?;

    // The host only answers if the code was right, and only the real host can
    // answer in a way that decrypts here.
    let host = remote_key(&hs)?;
    let mut t = hs.into_transport_mode()?;
    let reply = read_frame(s).context("wrong code")?;
    let n = t.read_message(&reply, &mut buf).map_err(|_| anyhow!("wrong code"))?;
    Ok((host, postcard::from_bytes::<Card>(&buf[..n])?.tidy()))
}

/// Host side of pairing, after [`accept`] returned [`Purpose::Pair`].
///
/// `save` runs before the client hears that it worked, so it can connect right
/// away. Any error must count as a wrong guess: a client that hangs up halfway
/// may have been guessing too.
pub fn pair_host(
    s: &mut TcpStream,
    me: &Identity,
    code: &str,
    card: Card,
    save: impl FnOnce(PublicKey, Card) -> Result<()>,
) -> Result<()> {
    let (a, b) = pake_ids();
    let (state, out) = Spake2::<Ed25519Group>::start_b(&Password::new(code.as_bytes()), &a, &b);
    let theirs = read_frame(s)?;
    write_frame(s, &out)?;
    let key = psk(state.finish(&theirs).map_err(|e| anyhow!("pairing failed: {e:?}"))?)?;

    let prologue = prologue(Purpose::Pair);
    let mut hs = snow::Builder::new(PAIR_PATTERN.parse()?)
        .prologue(&prologue)?
        .local_private_key(&me.private)?
        .psk(3, &key)?
        .build_responder()?;
    let mut buf = vec![0; MAX_FRAME];
    hs.read_message(&read_frame(s)?, &mut buf)?;
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(s, &buf[..n])?;
    let n = hs.read_message(&read_frame(s)?, &mut buf).map_err(|_| anyhow!("wrong code"))?;
    let client_card: Card = postcard::from_bytes(&buf[..n])?;
    save(remote_key(&hs)?, client_card.tidy())?;
    let mut t = hs.into_transport_mode()?;
    let n = t.write_message(&postcard::to_stdvec(&card)?, &mut buf)?;
    write_frame(s, &buf[..n])
}

// ---- sessions --------------------------------------------------------------

/// Sending half of a control channel.
pub struct Sender {
    stream: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
}

/// Receiving half of a control channel.
pub struct Receiver {
    stream: TcpStream,
    noise: Arc<StatelessTransportState>,
    nonce: u64,
}

fn channel(stream: TcpStream, hs: HandshakeState) -> Result<(Sender, Receiver)> {
    let noise = Arc::new(hs.into_stateless_transport_mode()?);
    stream.set_read_timeout(None)?;
    let tx = Sender { stream: stream.try_clone()?, noise: noise.clone(), nonce: 0 };
    Ok((tx, Receiver { stream, noise, nonce: 0 }))
}

pub fn session_client(mut s: TcpStream, me: &Identity, host: &PublicKey) -> Result<(Sender, Receiver)> {
    greet(&mut s, Purpose::Session)?;
    let prologue = prologue(Purpose::Session);
    let mut hs = snow::Builder::new(SESSION_PATTERN.parse()?)
        .prologue(&prologue)?
        .local_private_key(&me.private)?
        .remote_public_key(&host.0)?
        .build_initiator()?;
    let mut buf = vec![0; MAX_FRAME];
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut s, &buf[..n])?;
    let reply = read_frame(&mut s).context("this address answers, but it isn't the computer you paired with")?;
    hs.read_message(&reply, &mut buf)?;
    channel(s, hs)
}

/// Host side, after [`accept`] returned [`Purpose::Session`]. The caller decides
/// whether the returned key is allowed in.
pub fn session_host(mut s: TcpStream, me: &Identity) -> Result<(PublicKey, Sender, Receiver)> {
    let prologue = prologue(Purpose::Session);
    let mut hs = snow::Builder::new(SESSION_PATTERN.parse()?)
        .prologue(&prologue)?
        .local_private_key(&me.private)?
        .build_responder()?;
    let mut buf = vec![0; MAX_FRAME];
    hs.read_message(&read_frame(&mut s)?, &mut buf)?;
    let client = remote_key(&hs)?;
    let n = hs.write_message(&[], &mut buf)?;
    write_frame(&mut s, &buf[..n])?;
    let (tx, rx) = channel(s, hs)?;
    Ok((client, tx, rx))
}

impl Sender {
    pub fn send<T: Serialize>(&mut self, msg: &T) -> Result<()> {
        let plain = postcard::to_stdvec(msg)?;
        ensure!(plain.len() + TAG <= MAX_FRAME, "message too long");
        let mut buf = vec![0; plain.len() + TAG];
        let n = self.noise.write_message(self.nonce, &plain, &mut buf)?;
        self.nonce += 1;
        write_frame(&mut self.stream, &buf[..n])
    }

    /// Ends the connection for both halves, on both computers.
    pub fn close(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

impl Receiver {
    /// Waits for the next message; an error means the connection is over.
    pub fn recv<T: DeserializeOwned>(&mut self) -> Result<T> {
        let data = read_frame(&mut self.stream)?;
        let mut buf = vec![0; data.len()];
        let n = self.noise.read_message(self.nonce, &data, &mut buf)?;
        self.nonce += 1;
        Ok(postcard::from_bytes(&buf[..n])?)
    }

    pub fn set_timeout(&self, t: Option<Duration>) -> Result<()> {
        Ok(self.stream.set_read_timeout(t)?)
    }

    pub fn peer(&self) -> Result<std::net::SocketAddr> {
        Ok(self.stream.peer_addr()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::ClientMsg;
    use std::{net::TcpListener, thread};

    fn card(n: &str) -> Card {
        Card { name: n.into() }
    }

    type Met = Result<(PublicKey, Card)>;

    fn pair(host_code: &'static str, client_code: &str) -> (Met, Met, Identity, Identity) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (host, client) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let h = host.clone();
        let t = thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            assert_eq!(accept(&mut s).unwrap(), Purpose::Pair);
            let mut got = None;
            pair_host(&mut s, &h, host_code, card("desk\u{7}top"), |k, c| {
                got = Some((k, c));
                Ok(())
            })
            .map(|()| got.unwrap())
        });
        let mut s = TcpStream::connect(addr).unwrap();
        let c = pair_client(&mut s, &client, client_code, card("laptop"));
        drop(s);
        (t.join().unwrap(), c, host, client)
    }

    #[test]
    fn right_code_swaps_keys() {
        let (h, c, host, client) = pair("123456", "123 456");
        let (h, c) = (h.unwrap(), c.unwrap());
        assert_eq!((h.0, h.1.name.as_str()), (client.public, "laptop"));
        assert_eq!((c.0, c.1.name.as_str()), (host.public, "desktop"));
    }

    #[test]
    fn wrong_code_tells_nobody_anything() {
        let (h, c, ..) = pair("123456", "123457");
        assert!(h.unwrap_err().to_string().contains("wrong code"));
        assert!(c.unwrap_err().to_string().contains("wrong code"));
    }

    #[test]
    fn session_both_ways() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (host, client) = (Identity::generate().unwrap(), Identity::generate().unwrap());
        let (h, cpub) = (host.clone(), client.public);
        let t = thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            accept(&mut s).unwrap();
            let (who, mut tx, mut rx) = session_host(s, &h).unwrap();
            assert_eq!(who, cpub);
            for _ in 0..3 {
                let m: ClientMsg = rx.recv().unwrap();
                tx.send(&m).unwrap();
            }
        });
        let (mut tx, mut rx) = session_client(TcpStream::connect(addr).unwrap(), &client, &host.public).unwrap();
        for m in [ClientMsg::Stop, ClientMsg::Sleep, ClientMsg::Stop] {
            tx.send(&m).unwrap();
            assert_eq!(rx.recv::<ClientMsg>().unwrap(), m);
        }
        t.join().unwrap();
    }

    #[test]
    fn impostor_host_is_refused() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let real = Identity::generate().unwrap();
        let t = thread::spawn(move || {
            let mut s = l.accept().unwrap().0;
            accept(&mut s).unwrap();
            session_host(s, &Identity::generate().unwrap()).map(|_| ())
        });
        let r = session_client(TcpStream::connect(addr).unwrap(), &Identity::generate().unwrap(), &real.public);
        assert!(r.is_err());
        assert!(t.join().unwrap().is_err());
    }

    #[test]
    fn codes() {
        assert_eq!(normalize_code(" 12-34 56").as_deref(), Some("123456"));
        assert_eq!(normalize_code("12345"), None);
        assert_eq!(normalize_code("12345a"), None);
    }
}
