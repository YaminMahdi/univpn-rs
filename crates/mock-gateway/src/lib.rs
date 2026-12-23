//! A gateway for tests.
//!
//! It follows the original client's protocol closely enough that the original
//! client connects to it, so a client that passes against it speaks the same
//! language as a real gateway. It accepts any client certificate and answers
//! pings sent through the tunnel; it never touches the host's network.

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result};
use ipnet::Ipv4Net;
use rustls::{
    DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
    client::danger::HandshakeSignatureValid,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::broadcast,
    task::JoinHandle,
    time::timeout,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use univpn_core::{
    tls::Fingerprint,
    wire::{self, Command, Frame},
};

const USER_ID: u32 = 0x0102_0304;
const SESSION_ID: u32 = 77;
const TOKEN: &str = "0123456789abcdef";

/// How the gateway behaves.
#[derive(Clone, Debug)]
pub struct Behavior {
    /// The sign-in method announced to clients, as its number on the wire.
    pub auth_method: u32,
    pub password: String,
    pub address: Ipv4Addr,
    /// 1 sends only `routes` through the tunnel; other values send everything.
    pub route_type: u32,
    pub routes: Vec<Ipv4Net>,
    pub dns: Vec<Ipv4Addr>,
    pub domain: String,
    /// Whether keepalive requests are answered.
    pub answer_keepalive: bool,
    /// Print everything the gateway sees.
    pub print: bool,
}

impl Default for Behavior {
    fn default() -> Self {
        Self {
            auth_method: 2,
            password: "correct horse".into(),
            address: Ipv4Addr::new(192, 0, 2, 42),
            route_type: 1,
            routes: vec!["198.18.0.0/15".parse().expect("a valid network")],
            dns: vec![Ipv4Addr::new(198, 18, 0, 53)],
            domain: "example.org".into(),
            answer_keepalive: true,
            print: false,
        }
    }
}

/// What the gateway saw, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Hello {
        os: String,
        gateway: String,
    },
    /// The request line, and whether a client certificate came with it.
    Request {
        text: String,
        certificate: bool,
    },
    Frame {
        command: Command,
        user_id: u32,
        len: usize,
    },
    Closed,
}

/// Things a test can make the gateway do to open tunnels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    DropConnections,
    Kick,
}

pub struct MockGateway {
    address: SocketAddr,
    fingerprint: Fingerprint,
    state: Arc<State>,
    server: JoinHandle<()>,
}

struct State {
    behavior: Mutex<Behavior>,
    seen: Mutex<Vec<Seen>>,
    triggers: broadcast::Sender<Trigger>,
    tunnels: AtomicU32,
}

impl State {
    fn behavior(&self) -> Behavior {
        self.behavior
            .lock()
            .expect("no panics hold the lock")
            .clone()
    }

    fn record(&self, seen: Seen) {
        if self.behavior().print {
            println!("{seen:?}");
        }
        self.seen
            .lock()
            .expect("no panics hold the lock")
            .push(seen);
    }
}

impl MockGateway {
    pub async fn start(listen: SocketAddr, behavior: Behavior) -> Result<Self> {
        let key =
            rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)?;
        let mut params = rcgen::CertificateParams::new(["gateway.example.org".to_owned()])?;
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Mock gateway");
        let cert = params.self_signed(&key)?.der().clone();
        let fingerprint = Fingerprint::of(&cert);
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])?
            .with_client_cert_verifier(Arc::new(AnyClientCertificate))
            .with_single_cert(
                vec![cert],
                PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
            )?;
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind(listen).await?;
        let address = listener.local_addr()?;
        let state = Arc::new(State {
            behavior: Mutex::new(behavior),
            seen: Mutex::default(),
            triggers: broadcast::channel(16).0,
            tunnels: AtomicU32::new(0),
        });
        let server = tokio::spawn({
            let state = state.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (acceptor, state) = (acceptor.clone(), state.clone());
                    tokio::spawn(async move {
                        if let Ok(stream) = acceptor.accept(stream).await {
                            let _ = serve(stream, &state).await;
                            state.record(Seen::Closed);
                        }
                    });
                }
            }
        });
        Ok(Self {
            address,
            fingerprint,
            state,
            server,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fingerprint
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.state
            .seen
            .lock()
            .expect("no panics hold the lock")
            .clone()
    }

    pub fn update(&self, change: impl FnOnce(&mut Behavior)) {
        change(&mut self.state.behavior.lock().expect("no panics hold the lock"));
    }

    pub fn trigger(&self, trigger: Trigger) {
        let _ = self.state.triggers.send(trigger);
    }

    /// The number of tunnels opened so far.
    pub fn tunnels(&self) -> u32 {
        self.state.tunnels.load(Ordering::SeqCst)
    }
}

impl Drop for MockGateway {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn serve(mut stream: TlsStream<TcpStream>, state: &State) -> Result<()> {
    let certificate = stream.get_ref().1.peer_certificates().is_some();
    let mut buffer = Vec::new();
    loop {
        if stream.read_buf(&mut buffer).await? == 0 {
            return Ok(());
        }
        if buffer.starts_with(b"GET ") {
            if buffer.ends_with(b"\r\n\r\n") {
                let text = String::from_utf8_lossy(&buffer).into_owned();
                return answer_request(stream, state, text, certificate).await;
            }
        } else if let Some(frame) = take_frame(&mut buffer)? {
            return if frame.command == Command::Hello {
                answer_hello(stream, state, &frame).await
            } else {
                serve_tunnel(stream, state, buffer, frame).await
            };
        }
    }
}

async fn answer_hello(
    mut stream: TlsStream<TcpStream>,
    state: &State,
    frame: &Frame,
) -> Result<()> {
    state.record(Seen::Hello {
        os: text(&frame.payload[..0x40]),
        gateway: text(&frame.payload[0x40..0x140]),
    });
    let mut payload = vec![0; 0x308];
    payload[..4].copy_from_slice(&state.behavior().auth_method.to_be_bytes());
    send(&mut stream, 0, Command::Hello, &payload).await?;
    // The client closes; wait so the reply isn't cut off.
    let _ = timeout(Duration::from_secs(5), stream.read(&mut [0; 16])).await;
    Ok(())
}

async fn answer_request(
    mut stream: TlsStream<TcpStream>,
    state: &State,
    text: String,
    certificate: bool,
) -> Result<()> {
    let behavior = state.behavior();
    if text.starts_with("GET /netextension/") {
        let password = behavior
            .password
            .replace('%', "%25")
            .replace('&', "%26")
            .replace('+', "%2B");
        let certificate_ok = behavior.auth_method == 0 || certificate;
        // Certificate-only sign-in ignores the password.
        let password_ok =
            behavior.auth_method == 1 || text.contains(&format!("&Password={password}&"));
        let accepted = certificate_ok && password_ok;
        let mut reply = vec![0; 4 + 0x474];
        reply[..4].fill(0xf0);
        let body = &mut reply[4..];
        let code: i32 = if accepted { 0 } else { -1 };
        body[..4].copy_from_slice(&code.to_be_bytes());
        body[4..8].copy_from_slice(&1_u32.to_be_bytes());
        body[8..12].copy_from_slice(&SESSION_ID.to_be_bytes());
        body[0x28..0x2c].copy_from_slice(&USER_ID.to_be_bytes());
        body[0x54..0x54 + TOKEN.len()].copy_from_slice(TOKEN.as_bytes());
        stream.write_all(&reply).await?;
    } else {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .await?;
    }
    stream.flush().await?;
    state.record(Seen::Request { text, certificate });
    let _ = timeout(Duration::from_secs(5), stream.read(&mut [0; 16])).await;
    Ok(())
}

async fn serve_tunnel(
    mut stream: TlsStream<TcpStream>,
    state: &State,
    mut buffer: Vec<u8>,
    first: Frame,
) -> Result<()> {
    state.tunnels.fetch_add(1, Ordering::SeqCst);
    let mut triggers = state.triggers.subscribe();
    let mut next = Some(first);
    loop {
        while let Some(frame) = next {
            state.record(Seen::Frame {
                command: frame.command,
                user_id: frame.user_id,
                len: frame.payload.len(),
            });
            match frame.command {
                Command::Access => {
                    // Real gateways write this length with its bytes swapped.
                    let mut reply = Vec::new();
                    wire::encode_frame(&mut reply, USER_ID, Command::Access, &[0; 20]);
                    reply[14..16].reverse();
                    stream.write_all(&reply).await?;
                    stream.flush().await?;
                }
                Command::Address => {
                    let payload = network(&state.behavior());
                    send(&mut stream, USER_ID, Command::Address, &payload).await?;
                }
                Command::KeepAlive if state.behavior().answer_keepalive => {
                    send(&mut stream, USER_ID, Command::KeepAlive, &[]).await?;
                }
                Command::Data => {
                    if let Some(reply) = echo_reply(&frame.payload) {
                        send(&mut stream, USER_ID, Command::Data, &reply).await?;
                    }
                }
                _ => {}
            }
            next = take_frame(&mut buffer)?;
        }
        tokio::select! {
            read = stream.read_buf(&mut buffer) => {
                if read? == 0 {
                    return Ok(());
                }
                next = take_frame(&mut buffer)?;
            }
            trigger = triggers.recv() => match trigger? {
                Trigger::DropConnections => return Ok(()),
                Trigger::Kick => send(&mut stream, USER_ID, Command::Kick, &[]).await?,
            },
        }
    }
}

async fn send(
    stream: &mut TlsStream<TcpStream>,
    user_id: u32,
    command: Command,
    payload: &[u8],
) -> Result<()> {
    let mut frame = Vec::new();
    wire::encode_frame(&mut frame, user_id, command, payload);
    stream.write_all(&frame).await?;
    stream.flush().await.context("send a frame")
}

/// Removes the first complete frame from `buffer`; `None` asks for more bytes.
/// A read here can return several TLS records, so this goes by the length
/// field, which clients set correctly.
fn take_frame(buffer: &mut Vec<u8>) -> Result<Option<Frame>> {
    let Some(header) = buffer.first_chunk::<{ wire::HEADER_LEN }>() else {
        return Ok(None);
    };
    let end = header.len() + usize::from(u16::from_be_bytes([header[14], header[15]]));
    if buffer.len() < end {
        return Ok(None);
    }
    let frame = Frame::parse(&buffer[..end])?;
    buffer.drain(..end);
    Ok(Some(frame))
}

fn network(behavior: &Behavior) -> Vec<u8> {
    // Real gateways leave room for 64 routes, used or not.
    let mut out = vec![0; 0xbc + behavior.routes.len().max(64) * 12];
    out[..4].copy_from_slice(&behavior.address.octets());
    out[4..8].copy_from_slice(&[255; 4]);
    out[8..12].copy_from_slice(&2_u32.to_be_bytes());
    out[0x14..0x18].copy_from_slice(&behavior.route_type.to_be_bytes());
    let domain = behavior.domain.as_bytes();
    out[0x20..0x20 + domain.len()].copy_from_slice(domain);
    for (field, server) in out[0xa0..0xac]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&behavior.dns)
    {
        field.copy_from_slice(&server.octets());
    }
    if behavior.route_type != 1 {
        return out;
    }
    out[0xb8..0xbc].copy_from_slice(&(behavior.routes.len() as u32).to_be_bytes());
    for (field, route) in out[0xbc..]
        .as_chunks_mut::<12>()
        .0
        .iter_mut()
        .zip(&behavior.routes)
    {
        field[..4].copy_from_slice(&route.network().octets());
        field[4..8].copy_from_slice(&route.netmask().octets());
    }
    out
}

/// The answer to an IPv4 ping, or `None` for any other packet.
fn echo_reply(packet: &[u8]) -> Option<Vec<u8>> {
    let header = usize::from(packet.first()? & 0x0f) * 4;
    let is_ping = packet[0] >> 4 == 4
        && packet.get(9) == Some(&1)
        && packet.get(header..header + 8)?.first() == Some(&8);
    if !is_ping {
        return None;
    }
    let mut out = packet.to_vec();
    out[12..16].copy_from_slice(&packet[16..20]);
    out[16..20].copy_from_slice(&packet[12..16]);
    out[header] = 0;
    out[header + 2..header + 4].fill(0);
    let sum = checksum(&out[header..]);
    out[header + 2..header + 4].copy_from_slice(&sum.to_be_bytes());
    Some(out)
}

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum: u32 = bytes
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn text(field: &[u8]) -> String {
    let end = field.iter().position(|byte| *byte == 0);
    String::from_utf8_lossy(&field[..end.unwrap_or(field.len())]).into_owned()
}

/// A `.p12` file for a made-up user.
pub fn client_certificate(password: &str) -> Result<Vec<u8>> {
    use p12_keystore::{Certificate, KeyStore, KeyStoreEntry, PrivateKey, PrivateKeyChain};
    let key = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)?;
    let mut params = rcgen::CertificateParams::default();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "test.user");
    // The original client can't read the library's default, the year 4096.
    params.not_before = rcgen::date_time_ymd(2025, 1, 1);
    params.not_after = rcgen::date_time_ymd(2035, 1, 1);
    // The original client lists only certificates meant for signing.
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    let cert = params.self_signed(&key)?;
    let chain = PrivateKeyChain::new(
        "id",
        PrivateKey::from_der(&key.serialize_der())?,
        [Certificate::from_der(cert.der())?],
    );
    let mut store = KeyStore::new();
    store.add_entry("test.user", KeyStoreEntry::PrivateKeyChain(chain));
    Ok(store
        .writer(password)
        .encryption_algorithm(p12_keystore::EncryptionAlgorithm::PbeWithShaAnd3KeyTripleDesCbc)
        .mac_algorithm(p12_keystore::MacAlgorithm::HmacSha1)
        .write()?)
}

#[derive(Debug)]
struct AnyClientCertificate;

impl ClientCertVerifier for AnyClientCertificate {
    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _leaf: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            signature,
            &aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.3 is not offered".into()))
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
