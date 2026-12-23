//! Byte formats of the gateway's SSL VPN protocol.
//!
//! Everything here is pure: it turns values into bytes and back, so each
//! format can be tested without a network.

use std::net::Ipv4Addr;

use ipnet::Ipv4Net;

use crate::{Failure, Secret};

const MAGIC: [u8; 8] = [0xfe, 0xfc, 0xef, 0xbe, 0xc1, 0x92, 0xa4, 0xd6];
/// Newer firmware starts its frames with the second half of [`MAGIC`].
const NEW_FIRMWARE_MAGIC: [u8; 4] = [0xc1, 0x92, 0xa4, 0xd6];
const LOGIN_MAGIC: [u8; 4] = [0xf0; 4];
const OS_NAME: &str = "Linux64";
const MAX_ROUTES: usize = 0x400;

pub const HEADER_LEN: usize = 16;

const HTTP_HEADERS: &str = "Accept: image/gif, image/x-xbitmap, image/jpeg, image/pjpeg, \
application/msword, application/vnd.ms-excel, application/vnd.ms-powerpoint, */*\r\n\
Accept-Language: zh-cn\r\nAccept-Encoding: gzip, deflate\r\n\
User-Agent: Mozilla/4.0 (compatible; MSIE 6.0; NT 5.1; SV1; .NET CLR 2.0.50727)";

/// What a tunnel frame carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Data,
    Address,
    Access,
    KeepAlive,
    Kick,
    NoAddress,
    Hello,
    Other(u16),
}

impl From<u16> for Command {
    fn from(value: u16) -> Self {
        match value {
            2 => Self::Data,
            3 => Self::Address,
            6 => Self::Access,
            7 => Self::KeepAlive,
            8 => Self::Kick,
            9 => Self::NoAddress,
            0x1d => Self::Hello,
            other => Self::Other(other),
        }
    }
}

impl From<Command> for u16 {
    fn from(value: Command) -> Self {
        match value {
            Command::Data => 2,
            Command::Address => 3,
            Command::Access => 6,
            Command::KeepAlive => 7,
            Command::Kick => 8,
            Command::NoAddress => 9,
            Command::Hello => 0x1d,
            Command::Other(other) => other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub user_id: u32,
    pub command: Command,
    pub payload: Vec<u8>,
}

/// Writes a frame into `out`, replacing what it held.
pub fn encode_frame(out: &mut Vec<u8>, user_id: u32, command: Command, payload: &[u8]) {
    out.clear();
    out.extend_from_slice(&header(user_id, command, payload.len()));
    out.extend_from_slice(payload);
}

/// The header of a frame whose payload is `len` bytes long.
pub fn header(user_id: u32, command: Command, len: usize) -> [u8; HEADER_LEN] {
    let len = u16::try_from(len).expect("frame payloads fit the 16-bit length field");
    let mut out = [0; HEADER_LEN];
    out[..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&user_id.to_be_bytes());
    out[12..14].copy_from_slice(&u16::from(command).to_be_bytes());
    out[14..].copy_from_slice(&len.to_be_bytes());
    out
}

impl Frame {
    /// Reads the frame that fills one TLS record. The record sets its size:
    /// real gateways send a wrong length field in the reply to
    /// [`Command::Access`], and the original client never looks at the field.
    pub fn parse(record: &[u8]) -> Result<Self, Failure> {
        if record.starts_with(&NEW_FIRMWARE_MAGIC) {
            return Err(Failure::Unsupported {
                what: "the newer firmware protocol".into(),
            });
        }
        if record.len() < HEADER_LEN || !record.starts_with(&MAGIC) {
            return Err(Failure::protocol("the frame header is invalid"));
        }
        Ok(Self {
            user_id: u32_at(record, 8),
            command: u16_at(record, 12).into(),
            payload: record[HEADER_LEN..].to_vec(),
        })
    }
}

/// How the gateway wants users to sign in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethod {
    Password,
    /// The certificate alone; no password is asked for.
    Certificate,
    /// The certificate names the user and a password confirms it.
    CertificateChallenge,
    CertificateAndPassword,
}

impl AuthMethod {
    pub fn needs_certificate(self) -> bool {
        self != Self::Password
    }

    pub fn needs_username(self) -> bool {
        matches!(self, Self::Password | Self::CertificateAndPassword)
    }

    pub fn needs_password(self) -> bool {
        self != Self::Certificate
    }
}

/// The first request on a new gateway: announces the client and asks how to
/// sign in.
pub fn hello_request(gateway: &str) -> Vec<u8> {
    let mut payload = vec![0; 0x144];
    copy_text(&mut payload[..0x40], OS_NAME);
    copy_text(&mut payload[0x40..0x140], gateway);
    payload[0x141] = 1;
    let mut out = Vec::new();
    encode_frame(&mut out, 0, Command::Hello, &payload);
    out
}

pub fn parse_hello(frame: &Frame) -> Result<AuthMethod, Failure> {
    if frame.command != Command::Hello || !matches!(frame.payload.len(), 0x208 | 0x308) {
        return Err(Failure::protocol("the greeting has an unknown format"));
    }
    Ok(match u32_at(&frame.payload, 0) {
        0 => AuthMethod::Password,
        1 => AuthMethod::Certificate,
        2 => AuthMethod::CertificateChallenge,
        3 => AuthMethod::CertificateAndPassword,
        other => {
            return Err(Failure::Unsupported {
                what: format!("sign-in method {other}"),
            });
        }
    })
}

/// The HTTP request that signs in. `host` leaves out the port, as the original
/// client does.
pub fn login_request(host: &str, username: &str, password: &Secret, mac: [u8; 6]) -> Secret {
    let [a, b, c, d, e, f] = mac;
    let username = Secret::new(escape(username));
    let password = Secret::new(escape(password.expose()));
    Secret::new(format!(
        "GET /netextension/netextensionlogin.html?SelectLanguage=0&UserName={}&Password={}\
         &MacAddress={a:02X}{b:02X}-{c:02X}{d:02X}-{e:02X}{f:02X}&SVN_Seco_AaA=1& HTTP/1.1\r\n\
         {HTTP_HEADERS}OS={OS_NAME}\r\nHost: {host}\r\n\r\n",
        username.expose(),
        password.expose(),
    ))
}

/// A signed-in session, needed to open the tunnel and to sign out.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub user_id: u32,
    pub vt_id: u32,
    pub session_id: u32,
    pub token: Secret,
    pub password_expires_soon: bool,
}

/// The number of reply bytes that hold every field of a [`Login`].
pub const LOGIN_REPLY_LEN: usize = 4 + 0x54 + 0x40;

pub fn parse_login(reply: &[u8]) -> Result<Login, Failure> {
    let body = reply
        .strip_prefix(&LOGIN_MAGIC)
        .ok_or_else(|| Failure::protocol("the sign-in reply is not a UniVPN message"))?;
    if body.len() < 4 {
        return Err(Failure::protocol("the sign-in reply is too short"));
    }
    let code = u32_at(body, 0).cast_signed();
    // −12 signs in but warns that the password is about to expire.
    if code < 0 && code != -12 {
        return Err(Failure::Rejected { code });
    }
    if body.len() < 0x54 {
        return Err(Failure::protocol("the sign-in reply is too short"));
    }
    if u16_at(body, 0x32) == 1 {
        return Err(Failure::Rejected { code: -100 });
    }
    Ok(Login {
        vt_id: u32_at(body, 4),
        session_id: u32_at(body, 8),
        user_id: u32_at(body, 0x28),
        token: Secret::new(text(&body[0x54..])),
        password_expires_soon: code == -12,
    })
}

pub fn logout_request(host: &str, login: &Login) -> Secret {
    let Login {
        user_id,
        vt_id,
        session_id,
        token,
        ..
    } = login;
    let (query, cookie) = match session_id {
        0 => (
            String::new(),
            format!("UserID={user_id}&SVN_SessionID={};", token.expose()),
        ),
        _ => (
            format!("UserID={user_id}&SessionID={session_id}&"),
            format!("SVN_SessionID={}", token.expose()),
        ),
    };
    Secret::new(format!(
        "GET /logout.html?VTID={vt_id}&{query}SelectLanguage=2& HTTP/1.1\r\n\
         {HTTP_HEADERS}OS={OS_NAME}\r\nHost: {host}\r\nCookie: {cookie}\r\n\r\n"
    ))
}

/// The address, routes and name servers the gateway assigned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub address: Ipv4Net,
    /// Networks reached through the tunnel; `None` sends everything through it.
    pub routes: Option<Vec<Ipv4Net>>,
    pub dns: Vec<Ipv4Addr>,
    pub domain: String,
}

pub fn parse_network(payload: &[u8]) -> Result<Network, Failure> {
    const FULL: usize = 0x30bc;
    const WITHOUT_COUNT: usize = 0x30b8;
    if payload.len() < 0xb8 {
        return Err(Failure::protocol("the network settings are too short"));
    }
    let address = Ipv4Addr::from(u32_at(payload, 0));
    if address.is_unspecified() || address.is_broadcast() {
        return Err(Failure::NoAddress);
    }
    if u32_at(payload, 8) == 1 {
        return Err(Failure::Unsupported {
            what: "DHCP addressing".into(),
        });
    }
    let entries = if payload.len() == WITHOUT_COUNT {
        &payload[0xb8..]
    } else {
        if payload.len() < 0xbc || payload.len() > FULL {
            return Err(Failure::protocol(
                "the network settings have an unknown size",
            ));
        }
        let count = u32_at(payload, 0xb8) as usize;
        if count > MAX_ROUTES || payload.len() < 0xbc + count * 12 {
            return Err(Failure::protocol("the route list is incomplete"));
        }
        &payload[0xbc..0xbc + count * 12]
    };
    let mut routes = Vec::new();
    for entry in entries.as_chunks::<12>().0 {
        let (network, mask) = (u32_at(entry, 0), u32_at(entry, 4));
        if network == 0 && mask == 0 {
            continue;
        }
        let net = Ipv4Net::with_netmask(network.into(), mask.into())
            .map_err(|_| Failure::protocol("a route has an invalid mask"))?
            .trunc();
        if !routes.contains(&net) {
            routes.push(net);
        }
    }
    let address = Ipv4Net::with_netmask(address, u32_at(payload, 4).into())
        .map_err(|_| Failure::protocol("the address has an invalid mask"))?;
    let dns = (0..3)
        .map(|ix| Ipv4Addr::from(u32_at(payload, 0xa0 + ix * 4)))
        .filter(|server| !server.is_unspecified() && !server.is_broadcast())
        .collect();
    Ok(Network {
        address,
        routes: (u32_at(payload, 0x14) == 1).then_some(routes),
        dns,
        domain: text(&payload[0x20..0xa0]),
    })
}

/// The gateway decodes only these three escapes.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for character in value.chars() {
        match character {
            '%' => out.push_str("%25"),
            '&' => out.push_str("%26"),
            '+' => out.push_str("%2B"),
            other => out.push(other),
        }
    }
    out
}

/// Copies `value` into a fixed field, always leaving a final zero byte.
fn copy_text(field: &mut [u8], value: &str) {
    let len = value.len().min(field.len() - 1);
    field[..len].copy_from_slice(&value.as_bytes()[..len]);
}

fn text(field: &[u8]) -> String {
    let end = field
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(route_type: u32, routes: &[(Ipv4Addr, Ipv4Addr)]) -> Vec<u8> {
        let mut out = vec![0; 0x30bc];
        out[..4].copy_from_slice(&Ipv4Addr::new(192, 0, 2, 42).octets());
        out[4..8].copy_from_slice(&[255; 4]);
        out[8..12].copy_from_slice(&2_u32.to_be_bytes());
        out[0x14..0x18].copy_from_slice(&route_type.to_be_bytes());
        out[0x20..0x2b].copy_from_slice(b"example.org");
        out[0xa0..0xa4].copy_from_slice(&Ipv4Addr::new(198, 51, 100, 53).octets());
        out[0xb8..0xbc].copy_from_slice(&(routes.len() as u32).to_be_bytes());
        for (entry, (net, mask)) in out[0xbc..].as_chunks_mut::<12>().0.iter_mut().zip(routes) {
            entry[..4].copy_from_slice(&net.octets());
            entry[4..8].copy_from_slice(&mask.octets());
        }
        out
    }

    #[test]
    fn a_wrong_length_field_is_ignored() {
        let mut record = Vec::new();
        encode_frame(&mut record, 7, Command::Access, &[1; 20]);
        record[14..16].reverse();

        let frame = Frame::parse(&record).unwrap();

        assert_eq!((frame.user_id, frame.command), (7, Command::Access));
        assert_eq!(frame.payload, [1; 20]);
    }

    #[test]
    fn foreign_and_newer_headers_are_told_apart() {
        for foreign in [&b"HTTP/1.1 200 OK\r\n"[..], &MAGIC, b""] {
            assert!(matches!(
                Frame::parse(foreign),
                Err(Failure::Protocol { .. })
            ));
        }
        let newer = [NEW_FIRMWARE_MAGIC.as_slice(), &[1, 0, 0, 0]].concat();
        assert!(matches!(
            Frame::parse(&newer),
            Err(Failure::Unsupported { .. })
        ));
    }

    #[test]
    fn login_request_escapes_only_reserved_characters() {
        let request = login_request(
            "vpn.example.org",
            "a&b",
            &Secret::new("1+1=100% é"),
            [0, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f],
        );
        let request = request.expose();
        assert!(
            request.contains("UserName=a%26b&Password=1%2B1=100%25 é&MacAddress=001B-2C3D-4E5F&")
        );
        assert!(request.ends_with("OS=Linux64\r\nHost: vpn.example.org\r\n\r\n"));
    }

    #[test]
    fn login_replies() {
        let mut reply = vec![0; 0x100];
        reply[..4].copy_from_slice(&LOGIN_MAGIC);
        reply[8..12].copy_from_slice(&3_u32.to_be_bytes());
        reply[12..16].copy_from_slice(&99_u32.to_be_bytes());
        reply[4 + 0x28..4 + 0x2c].copy_from_slice(&1234_u32.to_be_bytes());
        reply[4 + 0x54..4 + 0x57].copy_from_slice(b"abc");
        let login = parse_login(&reply).unwrap();
        assert_eq!(
            (login.vt_id, login.session_id, login.user_id),
            (3, 99, 1234)
        );
        assert_eq!(login.token.expose(), "abc");
        let logout = logout_request("gw", &login);
        assert!(logout.expose().starts_with(
            "GET /logout.html?VTID=3&UserID=1234&SessionID=99&SelectLanguage=2& HTTP/1.1\r\n"
        ));
        assert!(
            logout
                .expose()
                .ends_with("Host: gw\r\nCookie: SVN_SessionID=abc\r\n\r\n")
        );

        reply[4..8].copy_from_slice(&(-12_i32).to_be_bytes());
        assert!(parse_login(&reply).unwrap().password_expires_soon);
        reply[4..8].copy_from_slice(&(-1_i32).to_be_bytes());
        assert!(matches!(
            parse_login(&reply),
            Err(Failure::Rejected { code: -1 })
        ));
        assert!(matches!(
            parse_login(&reply[..6]),
            Err(Failure::Protocol { .. })
        ));
        assert!(matches!(
            parse_login(b"HTTP/1.1"),
            Err(Failure::Protocol { .. })
        ));
    }

    #[test]
    fn network_settings_are_decoded() {
        let routes = [
            (Ipv4Addr::new(198, 18, 5, 9), Ipv4Addr::new(255, 254, 0, 0)),
            (Ipv4Addr::new(198, 18, 0, 0), Ipv4Addr::new(255, 254, 0, 0)),
        ];
        let split = parse_network(&network(1, &routes)).unwrap();
        assert_eq!(split.address.to_string(), "192.0.2.42/32");
        assert_eq!(split.routes, Some(vec!["198.18.0.0/15".parse().unwrap()]));
        assert_eq!(split.dns, [Ipv4Addr::new(198, 51, 100, 53)]);
        assert_eq!(split.domain, "example.org");
        assert_eq!(parse_network(&network(0, &[])).unwrap().routes, None);
    }

    #[test]
    fn invalid_network_settings_are_refused() {
        let good = network(1, &[]);
        let mut no_address = good.clone();
        no_address[..4].fill(0);
        assert_eq!(parse_network(&no_address), Err(Failure::NoAddress));
        let mut endless = good.clone();
        endless[0xb8..0xbc].fill(0xff);
        assert!(parse_network(&endless).is_err());
        let holes = network(
            1,
            &[(Ipv4Addr::new(10, 0, 0, 0), Ipv4Addr::new(255, 0, 255, 0))],
        );
        assert!(parse_network(&holes).is_err());
        for len in 0..0xbc {
            assert!(parse_network(&good[..len]).is_err());
        }
    }
}
