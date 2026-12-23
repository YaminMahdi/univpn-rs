//! Messages between the background service and its clients: one JSON object
//! per line over a Unix socket.

use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    net::Ipv4Addr,
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
};

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{Failure, Secret, identity::Identity, profile::Profile, tls::Fingerprint};

/// Requests carry a certificate chain at most; anything longer is not ours.
pub const MAX_MESSAGE_LEN: u64 = 256 * 1024;

/// The service's socket. `UNIVPN_SOCKET` replaces it for tests.
pub fn socket_path() -> PathBuf {
    env::var_os("UNIVPN_SOCKET").map_or_else(|| "/run/univpn/service.sock".into(), PathBuf::from)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    /// Starts a connection, replacing the current one.
    Connect(Box<ConnectRequest>),
    Disconnect,
    /// Sends the current status and activity, then every change.
    Watch,
}

/// Everything the service needs to connect and to reconnect on its own. It is
/// held in memory only.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectRequest {
    pub profile: Uuid,
    pub name: String,
    pub gateway: String,
    pub port: u16,
    pub fingerprint: Option<Fingerprint>,
    pub username: String,
    pub password: Secret,
    pub identity: Option<Identity>,
    pub reconnect: bool,
    pub override_local_networks: bool,
}

impl ConnectRequest {
    pub fn new(profile: &Profile, password: Secret, identity: Option<Identity>) -> Self {
        Self {
            profile: profile.id,
            name: profile.name.clone(),
            gateway: profile.gateway.clone(),
            port: profile.port,
            fingerprint: profile.fingerprint,
            username: profile.username.clone(),
            password,
            identity,
            reconnect: profile.reconnect,
            override_local_networks: profile.override_local_networks,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Status(Box<Status>),
    Activity(Activity),
}

/// One line of the activity log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// Grows by one with each entry while the service runs.
    pub id: u64,
    /// Seconds since the Unix epoch.
    pub time: u64,
    pub level: Level,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub phase: Phase,
    /// The connection the phase is about; kept after it ends.
    pub connection: Option<Connection>,
    /// Why the last connection failed or ended on its own.
    pub failure: Option<Failure>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Disconnected,
    Contacting,
    SigningIn,
    Configuring,
    Connected,
    Reconnecting,
    Disconnecting,
}

impl Phase {
    pub fn is_active(self) -> bool {
        self != Self::Disconnected
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Contacting => "Contacting gateway…",
            Self::SigningIn => "Signing in…",
            Self::Configuring => "Setting up network…",
            Self::Connected => "Connected",
            Self::Reconnecting => "Reconnecting…",
            Self::Disconnecting => "Disconnecting…",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub profile: Uuid,
    pub name: String,
    pub gateway: String,
    pub network: Option<ActiveNetwork>,
    pub traffic: Traffic,
}

/// What the tunnel was set up with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveNetwork {
    /// Seconds since the Unix epoch.
    pub since: u64,
    pub interface: String,
    pub address: Ipv4Addr,
    /// `None` when all traffic uses the tunnel.
    pub routes: Option<Vec<Ipv4Net>>,
    pub dns: Vec<Ipv4Addr>,
}

/// Bytes carried since the connection started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub received: u64,
    pub sent: u64,
}

/// A blocking connection to the service.
pub struct Client {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Client {
    pub fn connect() -> io::Result<Self> {
        Self::connect_to(&socket_path())
    }

    pub fn connect_to(socket: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader })
    }

    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        let mut line = zeroize::Zeroizing::new(serde_json::to_vec(request)?);
        line.push(b'\n');
        self.stream.write_all(&line)
    }

    /// Waits for the next event; an error means the service has gone away.
    pub fn next_event(&mut self) -> io::Result<Event> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(serde_json::from_str(&line)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_survive_a_round_trip() {
        let status = Event::Status(Box::new(Status {
            phase: Phase::Connected,
            connection: Some(Connection {
                profile: Uuid::nil(),
                name: "Office".into(),
                gateway: "vpn.example.org".into(),
                network: Some(ActiveNetwork {
                    since: 1,
                    interface: "univpn0".into(),
                    address: Ipv4Addr::new(192, 0, 2, 42),
                    routes: None,
                    dns: vec![],
                }),
                traffic: Traffic {
                    received: 1,
                    sent: 2,
                },
            }),
            failure: Some(Failure::Rejected { code: -1 }),
        }));
        let text = serde_json::to_string(&status).unwrap();
        assert!(!text.contains('\n'));
        assert_eq!(serde_json::from_str::<Event>(&text).unwrap(), status);
        let request = serde_json::to_string(&Request::Watch).unwrap();
        assert_eq!(request, r#"{"request":"watch"}"#);
    }
}
