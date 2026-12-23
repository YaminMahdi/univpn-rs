//! The steps of a connection: greet, sign in, open the tunnel, sign out.

use std::time::Duration;

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf, split},
    time::{Instant, timeout, timeout_at},
};

use crate::{
    Failure, Secret,
    identity::Identity,
    tls::{self, Fingerprint, TlsStream, plain},
    wire::{self, AuthMethod, Command, Frame, Login, Network},
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a sign-in reply may pause before it counts as complete.
const LOGIN_REPLY_PAUSE: Duration = Duration::from_millis(500);

/// The most data one TLS record can carry.
const MAX_RECORD: usize = 16 * 1024;

/// A gateway and the certificate it must present.
#[derive(Clone, Debug)]
pub struct Gateway {
    pub host: String,
    pub port: u16,
    pub fingerprint: Option<Fingerprint>,
}

impl Gateway {
    async fn open(&self, identity: Option<&Identity>) -> Result<TlsStream, Failure> {
        tls::connect(&self.host, self.port, self.fingerprint, identity).await
    }

    /// Asks how users sign in. This sends no account details.
    pub async fn greet(&self) -> Result<AuthMethod, Failure> {
        let mut tunnel = Tunnel::over(self.open(None).await?, 0);
        tunnel
            .writer
            .send_raw(&wire::hello_request(&self.host))
            .await?;
        wire::parse_hello(&tunnel.reader.reply().await?)
    }

    /// Signs in and returns the session the tunnel belongs to.
    pub async fn sign_in(
        &self,
        method: AuthMethod,
        username: &str,
        password: &Secret,
        identity: Option<&Identity>,
    ) -> Result<Login, Failure> {
        if method.needs_certificate() && identity.is_none() {
            return Err(Failure::CertificateRequired);
        }
        // An empty value can only be rejected, and rejections can lock the
        // account, so ask for it instead of sending it.
        if method.needs_username() && username.is_empty() {
            return Err(Failure::UsernameRequired);
        }
        if method.needs_password() && password.is_empty() {
            return Err(Failure::PasswordRequired);
        }
        let identity = identity.filter(|_| method.needs_certificate());
        // The gateway looks the user up by certificate unless a name is given.
        let certificate_name = identity
            .filter(|_| username.is_empty())
            .and_then(Identity::fingerprint)
            .map(|fingerprint| fingerprint.to_string().replace(':', ""));
        let username = certificate_name.as_deref().unwrap_or(username);
        let mut stream = self.open(identity).await?;
        let local = stream.get_ref().local_addr().map_err(Failure::system)?;
        let request = wire::login_request(&self.host, username, password, mac_address(local.ip()));
        write(&mut stream, request.expose().as_bytes()).await?;
        let reply = read_login_reply(&mut stream).await?;
        close(stream).await;
        wire::parse_login(&reply)
    }

    /// Opens the tunnel for a signed-in session and fetches its settings.
    pub async fn open_tunnel(&self, login: &Login) -> Result<(Tunnel, Network), Failure> {
        let mut tunnel = Tunnel::over(self.open(None).await?, login.user_id);
        tunnel.writer.send(Command::Access, &[0; 4]).await?;
        tunnel.expect(Command::Access).await?;
        tunnel.writer.send(Command::Address, &[]).await?;
        let settings = tunnel.expect(Command::Address).await?;
        Ok((tunnel, wire::parse_network(&settings.payload)?))
    }

    /// Ends the session on the gateway.
    pub async fn sign_out(&self, login: &Login) -> Result<(), Failure> {
        let mut stream = self.open(None).await?;
        let request = wire::logout_request(&self.host, login);
        write(&mut stream, request.expose().as_bytes()).await?;
        // The gateway acts on the request before it answers; the reply itself
        // carries nothing, so only wait for it briefly.
        let _ = timeout(Duration::from_secs(3), stream.read(&mut [0; 512])).await;
        close(stream).await;
        Ok(())
    }
}

/// An open tunnel. Split it to send and receive at the same time.
pub struct Tunnel {
    pub reader: TunnelReader,
    pub writer: TunnelWriter,
}

impl Tunnel {
    fn over(stream: TlsStream, user_id: u32) -> Self {
        let (reader, writer) = split(stream);
        Self {
            reader: TunnelReader {
                stream: reader,
                record: vec![0; MAX_RECORD],
            },
            writer: TunnelWriter {
                stream: writer,
                user_id,
                frame: Vec::with_capacity(2048),
            },
        }
    }

    async fn expect(&mut self, command: Command) -> Result<Frame, Failure> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            let frame = timeout_at(deadline, self.reader.next())
                .await
                .map_err(|_| Failure::lost("the gateway stopped answering"))??;
            match frame.command {
                received if received == command => return Ok(frame),
                Command::Kick => return Err(Failure::Kicked),
                Command::NoAddress => return Err(Failure::NoAddress),
                _ => {}
            }
        }
    }
}

pub struct TunnelReader {
    stream: ReadHalf<TlsStream>,
    record: Vec<u8>,
}

impl TunnelReader {
    /// The next frame. Dropping the returned future loses no data, so it can
    /// be used in `select!`.
    pub async fn next(&mut self) -> Result<Frame, Failure> {
        // One read returns one TLS record, and each record is one frame.
        match self.stream.read(&mut self.record).await {
            Ok(0) => Err(Failure::lost("the gateway closed the connection")),
            Ok(len) => Frame::parse(&self.record[..len]),
            Err(error) => Err(Failure::lost(plain(&error))),
        }
    }

    async fn reply(&mut self) -> Result<Frame, Failure> {
        timeout(REPLY_TIMEOUT, self.next())
            .await
            .map_err(|_| Failure::lost("the gateway stopped answering"))?
    }
}

pub struct TunnelWriter {
    stream: WriteHalf<TlsStream>,
    user_id: u32,
    frame: Vec<u8>,
}

impl TunnelWriter {
    pub async fn send(&mut self, command: Command, payload: &[u8]) -> Result<(), Failure> {
        let mut frame = std::mem::take(&mut self.frame);
        wire::encode_frame(&mut frame, self.user_id, command, payload);
        let result = self.send_raw(&frame).await;
        self.frame = frame;
        result
    }

    async fn send_raw(&mut self, bytes: &[u8]) -> Result<(), Failure> {
        write(&mut self.stream, bytes).await
    }
}

async fn write(stream: &mut (impl AsyncWriteExt + Unpin), bytes: &[u8]) -> Result<(), Failure> {
    timeout(REPLY_TIMEOUT, async {
        stream.write_all(bytes).await?;
        stream.flush().await
    })
    .await
    .map_err(|_| Failure::lost("the gateway stopped answering"))?
    .map_err(|error| Failure::lost(plain(&error)))
}

/// The reply has no length field: read until every known field is there, the
/// gateway closes the connection, or it goes quiet.
async fn read_login_reply(stream: &mut TlsStream) -> Result<Vec<u8>, Failure> {
    let mut reply = Vec::with_capacity(1024);
    let mut wait = REPLY_TIMEOUT;
    while reply.len() < wire::LOGIN_REPLY_LEN {
        match timeout(wait, stream.read_buf(&mut reply)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(_)) => wait = LOGIN_REPLY_PAUSE,
            // Many gateways drop the connection without a TLS goodbye.
            Ok(Err(_)) if !reply.is_empty() => break,
            Ok(Err(error)) => return Err(Failure::lost(plain(&error))),
            Err(_) if !reply.is_empty() => break,
            Err(_) => return Err(Failure::lost("the gateway didn’t answer the sign-in")),
        }
    }
    Ok(reply)
}

async fn close(mut stream: TlsStream) {
    let _ = timeout(Duration::from_secs(1), AsyncWriteExt::shutdown(&mut stream)).await;
}

/// The hardware address of the interface that owns `local`. The gateway only
/// records it, so an unknown one is sent as zeros.
fn mac_address(local: std::net::IpAddr) -> [u8; 6] {
    interface_of(local)
        .and_then(|name| std::fs::read_to_string(format!("/sys/class/net/{name}/address")).ok())
        .and_then(|text| {
            let mut out = [0; 6];
            let mut parts = text.trim().split(':');
            for byte in &mut out {
                *byte = u8::from_str_radix(parts.next()?, 16).ok()?;
            }
            Some(out)
        })
        .unwrap_or_default()
}

/// The interface whose connected network contains `local`, from the kernel's
/// routing table.
fn interface_of(local: std::net::IpAddr) -> Option<String> {
    let std::net::IpAddr::V4(local) = local else {
        return None;
    };
    let table = std::fs::read_to_string("/proc/net/route").ok()?;
    interface_in(&table, local)
}

fn interface_in(table: &str, local: std::net::Ipv4Addr) -> Option<String> {
    let native = |text: &str| u32::from_str_radix(text, 16).ok().map(u32::to_ne_bytes);
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let (name, network) = (fields.next()?, fields.next()?);
            let gateway = fields.next()?;
            let mask = u32::from_be_bytes(native(fields.nth(4)?)?);
            let network = u32::from_be_bytes(native(network)?);
            let connected = gateway == "00000000" && mask != 0;
            (connected && u32::from(local) & mask == network).then(|| (mask, name.to_owned()))
        })
        .max_by_key(|(mask, _)| *mask)
        .map(|(_, name)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_endian = "little")]
    #[test]
    fn finds_the_interface_that_owns_an_address() {
        let table = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n\
                     eth0\t00000000\t010200C0\t0003\t0\t0\t100\t00000000\n\
                     docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\n\
                     eth0\t000200C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n";
        let find = |ip: [u8; 4]| interface_in(table, ip.into());
        assert_eq!(find([192, 0, 2, 7]).as_deref(), Some("eth0"));
        assert_eq!(find([172, 17, 0, 1]).as_deref(), Some("docker0"));
        assert_eq!(find([203, 0, 113, 1]), None);
    }
}
