//! TLS to the gateway, trusted by certificate fingerprint.
//!
//! Gateways use certificates signed by their own private authority, so no
//! public root can vouch for them. The user confirms the fingerprint once and
//! every later connection must present the same certificate. The check runs
//! inside the handshake: an unknown gateway never sees the client certificate
//! or a password.

use std::{
    fmt,
    net::IpAddr,
    pin::Pin,
    str::FromStr,
    sync::{Arc, Mutex},
    time::Duration,
};

use openssl::{
    error::ErrorStack,
    ssl::{SslConnector, SslMethod, SslOptions, SslSessionCacheMode, SslVerifyMode, SslVersion},
    x509::X509Ref,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{net::TcpStream, time::timeout};
use x509_parser::prelude::{FromDer, X509Certificate};

use crate::{
    Failure,
    identity::{Identity, common_name},
};

pub type TlsStream = tokio_openssl::SslStream<TcpStream>;

const CLOSED: &str = "the gateway closed the connection";
const TIMEOUT: Duration = Duration::from_secs(12);

/// The SHA-256 fingerprint of a certificate, written as 64 hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn of(der: &[u8]) -> Self {
        Self(Sha256::digest(der).into())
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (ix, byte) in self.0.iter().enumerate() {
            let separator = if ix == 0 { "" } else { ":" };
            write!(f, "{separator}{byte:02X}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("A fingerprint is 64 hexadecimal digits, with or without colons.")]
pub struct InvalidFingerprint;

impl FromStr for Fingerprint {
    type Err = InvalidFingerprint;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let digits: Vec<u8> = value
            .chars()
            .filter(|character| *character != ':' && !character.is_whitespace())
            .map(|character| character.to_digit(16).map(|digit| digit as u8))
            .collect::<Option<_>>()
            .ok_or(InvalidFingerprint)?;
        let mut out = [0; 32];
        if digits.len() != 64 {
            return Err(InvalidFingerprint);
        }
        for (byte, pair) in out.iter_mut().zip(digits.as_chunks().0) {
            let [high, low] = pair;
            *byte = high << 4 | low;
        }
        Ok(Self(out))
    }
}

impl TryFrom<String> for Fingerprint {
    type Error = InvalidFingerprint;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<Fingerprint> for String {
    fn from(value: Fingerprint) -> Self {
        value.to_string()
    }
}

/// What a person needs to decide whether to trust a gateway.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCertificate {
    pub fingerprint: Fingerprint,
    pub name: String,
    pub issuer: String,
    /// Seconds since the Unix epoch.
    pub expires: i64,
}

impl ServerCertificate {
    fn read(der: &[u8]) -> Self {
        let parsed = X509Certificate::from_der(der).ok().map(|(_, cert)| cert);
        Self {
            fingerprint: Fingerprint::of(der),
            name: parsed
                .as_ref()
                .map_or_else(String::new, |cert| common_name(cert.subject())),
            issuer: parsed
                .as_ref()
                .map_or_else(String::new, |cert| common_name(cert.issuer())),
            expires: parsed.map_or(0, |cert| cert.validity().not_after.timestamp()),
        }
    }
}

/// Opens a TLS connection to `gateway`, which must present the pinned
/// certificate. Without a pin the call always fails and reports the
/// certificate, so the user can decide.
pub async fn connect(
    gateway: &str,
    port: u16,
    pin: Option<Fingerprint>,
    identity: Option<&Identity>,
) -> Result<TlsStream, Failure> {
    let unreachable = |reason: String| Failure::Unreachable { reason };
    let refused = Arc::new(Mutex::new(None));
    let context = context(pin, refused.clone(), identity).map_err(Failure::system)?;
    let ssl = context
        .configure()
        .and_then(|configuration| {
            configuration
                // An address isn't a name, and the pin replaces the name check.
                .use_server_name_indication(gateway.parse::<IpAddr>().is_err())
                .verify_hostname(false)
                .into_ssl(gateway)
        })
        .map_err(Failure::system)?;
    let tcp = timeout(TIMEOUT, TcpStream::connect((gateway, port)))
        .await
        .map_err(|_| unreachable("no answer in time".into()))?
        .map_err(|error| unreachable(plain(&error)))?;
    tcp.set_nodelay(true).map_err(Failure::system)?;
    let mut stream = TlsStream::new(ssl, tcp).map_err(Failure::system)?;
    let result = timeout(TIMEOUT, Pin::new(&mut stream).connect())
        .await
        .map_err(|_| unreachable("the secure connection timed out".into()))?;
    if let Err(error) = result {
        let certificate = refused.lock().ok().and_then(|mut refused| refused.take());
        return Err(match (certificate, pin) {
            (Some(certificate), None) => Failure::UntrustedGateway { certificate },
            (Some(certificate), Some(_)) => Failure::GatewayChanged { certificate },
            (None, _) => unreachable(match error.into_io_error() {
                Ok(error) => plain(&error),
                Err(error) => describe(&error.to_string()),
            }),
        });
    }
    // The handshake checked this already; never go on without it.
    let presented = stream.ssl().peer_certificate();
    let presented = presented.and_then(|certificate| fingerprint(&certificate));
    if presented.is_none() || presented != pin {
        return Err(Failure::protocol(
            "the gateway’s certificate wasn’t checked",
        ));
    }
    Ok(stream)
}

fn fingerprint(certificate: &X509Ref) -> Option<Fingerprint> {
    Some(Fingerprint::of(&certificate.to_der().ok()?))
}

/// OpenSSL instead of rustls, because many gateways ask for the client
/// certificate only after they have read the sign-in request. They do so with
/// a second handshake inside the first, which rustls refuses on principle.
fn context(
    pin: Option<Fingerprint>,
    refused: Arc<Mutex<Option<ServerCertificate>>>,
    identity: Option<&Identity>,
) -> Result<SslConnector, ErrorStack> {
    let mut builder = SslConnector::builder(SslMethod::tls_client())?;
    builder.set_min_proto_version(Some(SslVersion::TLS1_2))?;
    // The level judges certificates, and private authorities often fall short
    // of it. The pin decides about those; the lists keep the rest strong.
    builder.set_security_level(0);
    builder.set_cipher_list("ECDHE+AESGCM:ECDHE+CHACHA20:!aNULL")?;
    builder.set_sigalgs_list(
        "ecdsa_secp256r1_sha256:ecdsa_secp384r1_sha384:ed25519:rsa_pss_rsae_sha256:\
         rsa_pss_rsae_sha384:rsa_pss_rsae_sha512:RSA+SHA256:RSA+SHA384:RSA+SHA512",
    )?;
    // Without post-quantum key exchange: these gateways predate it, and its
    // long first message can stall older ones.
    builder.set_groups_list("X25519:P-256:P-384")?;
    // Runs for every step of the check and in every handshake. The signature
    // of the handshake itself is checked in full besides: a fingerprint alone
    // would accept anyone who copied the public certificate.
    builder.set_verify_callback(SslVerifyMode::PEER, move |_, context| {
        let Some(der) = context
            .chain()
            .and_then(|chain| chain.get(0)?.to_der().ok())
        else {
            return false;
        };
        if pin == Some(Fingerprint::of(&der)) {
            return true;
        }
        if let Ok(mut refused) = refused.lock() {
            *refused = Some(ServerCertificate::read(&der));
        }
        false
    });
    // With a ticket the second handshake would only resume the first one and
    // leave out the certificate it was started for.
    builder.set_options(SslOptions::NO_TICKET);
    if let Some(identity) = identity {
        // Without its issuers, which the gateway knows and the original client
        // doesn't send either.
        let (certificate, key) = identity.to_openssl()?;
        builder.set_certificate(&certificate)?;
        builder.set_private_key(&key)?;
        builder.check_private_key()?;
    }
    // Sessions are never resumed: a resumed session would skip the client
    // certificate of the sign-in or carry it into the tunnel.
    builder.set_session_cache_mode(SslSessionCacheMode::OFF);
    Ok(builder.build())
}

/// An I/O error for the end of a sentence: lower case, without `(os error N)`.
pub fn plain(error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::UnexpectedEof {
        return CLOSED.into();
    }
    describe(&error.to_string())
}

/// The same for an error's text. OpenSSL's are written for programmers, as in
/// `error:0A000412:SSL routines:ssl3_read_bytes:handshake failure:file.c:1`.
fn describe(message: &str) -> String {
    if message.contains("unexpected eof") {
        return CLOSED.into();
    }
    if message.starts_with("error:") {
        let reason = message.split(':').nth(4).unwrap_or("unknown error");
        return format!("the secure connection failed: {reason}");
    }
    let message = message
        .split_once(" (os error")
        .map_or(message, |(start, _)| start);
    let mut characters = message.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(characters).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprints_parse_with_and_without_colons() {
        let fingerprint = Fingerprint::of(b"certificate");
        let text = fingerprint.to_string();
        assert_eq!(text.len(), 95);
        assert_eq!(text.parse::<Fingerprint>().unwrap(), fingerprint);
        let bare = text.replace(':', "").to_lowercase();
        assert_eq!(bare.parse::<Fingerprint>().unwrap(), fingerprint);
        for invalid in [
            "",
            "abc",
            &bare[1..],
            &format!("{bare}00"),
            &bare.replace('a', "g"),
        ] {
            if invalid != bare {
                assert!(invalid.parse::<Fingerprint>().is_err(), "{invalid}");
            }
        }
    }
}
