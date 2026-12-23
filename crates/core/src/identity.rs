//! Client certificates from PKCS#12 files (`.p12`, `.pfx`).

use std::{fs, io, path::Path};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use openssl::{
    error::ErrorStack,
    pkey::{PKey, Private},
    x509::X509,
};
use p12_keystore::{KeyStore, Pkcs12ImportPolicy};
use serde::{Deserialize, Serialize};
use x509_parser::prelude::{FromDer, X509Certificate};
use zeroize::Zeroizing;

use crate::{Secret, tls::Fingerprint};

/// Real files are a few kilobytes; the limit avoids loading a wrong pick.
const MAX_FILE_LEN: u64 = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum IdentityError {
    #[error("Can’t read the certificate file: {0}.")]
    Read(#[from] io::Error),
    #[error("This file is too large to be a certificate.")]
    TooLarge,
    #[error("Can’t open the certificate. Check its password and that it’s a .p12 or .pfx file.")]
    Open,
    #[error("The file has no certificate with a private key.")]
    NoKey,
    #[error("The certificate has expired.")]
    Expired,
}

/// A client certificate with its private key, ready to send to the service.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Identity {
    /// Base64 DER.
    certificate: String,
    /// Base64 PKCS#8.
    key: Secret,
}

/// What a person needs to recognise a certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentitySummary {
    pub name: String,
    /// Seconds since the Unix epoch.
    pub expires: i64,
}

impl Identity {
    pub fn load(path: &Path, password: &Secret) -> Result<(Self, IdentitySummary), IdentityError> {
        if fs::metadata(path)?.len() > MAX_FILE_LEN {
            return Err(IdentityError::TooLarge);
        }
        Self::from_pkcs12(&fs::read(path)?, password)
    }

    pub fn from_pkcs12(
        data: &[u8],
        password: &Secret,
    ) -> Result<(Self, IdentitySummary), IdentityError> {
        let store = KeyStore::from_pkcs12(data, password.expose(), Pkcs12ImportPolicy::Relaxed)
            .map_err(|_| IdentityError::Open)?;
        let (_, chain) = store.private_key_chain().ok_or(IdentityError::NoKey)?;
        let leaf = chain.certs().first().ok_or(IdentityError::NoKey)?;
        let (_, parsed) =
            X509Certificate::from_der(leaf.as_der()).map_err(|_| IdentityError::Open)?;
        if parsed.validity().not_after.timestamp() < x509_parser::time::ASN1Time::now().timestamp()
        {
            return Err(IdentityError::Expired);
        }
        let summary = IdentitySummary {
            name: common_name(parsed.subject()),
            expires: parsed.validity().not_after.timestamp(),
        };
        let identity = Self {
            certificate: BASE64.encode(leaf.as_der()),
            key: Secret::new(BASE64.encode(chain.key().as_der())),
        };
        Ok((identity, summary))
    }

    /// The fingerprint of the client's own certificate.
    pub fn fingerprint(&self) -> Option<Fingerprint> {
        let leaf = BASE64.decode(&self.certificate).ok()?;
        Some(Fingerprint::of(&leaf))
    }

    /// The client's own certificate and its private key.
    pub(crate) fn to_openssl(&self) -> Result<(X509, PKey<Private>), ErrorStack> {
        // Text that isn't Base64 gives no certificate, which OpenSSL reports.
        let bytes = |text: &str| Zeroizing::new(BASE64.decode(text).unwrap_or_default());
        let certificate = X509::from_der(&bytes(&self.certificate))?;
        let key = PKey::private_key_from_der(&bytes(self.key.expose()))?;
        Ok((certificate, key))
    }
}

/// The common name, or the whole subject when there is none.
pub(crate) fn common_name(name: &x509_parser::x509::X509Name<'_>) -> String {
    name.iter_common_name()
        .next()
        .and_then(|value| value.as_str().ok())
        .map_or_else(|| name.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use p12_keystore::{Certificate, KeyStoreEntry, PrivateKey, PrivateKeyChain};

    use super::*;

    fn pkcs12(password: &str) -> Vec<u8> {
        let mut params = rcgen::CertificateParams::default();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, "Test user");
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let chain = PrivateKeyChain::new(
            "id",
            PrivateKey::from_der(&key.serialize_der()).unwrap(),
            [Certificate::from_der(cert.der()).unwrap()],
        );
        let mut store = KeyStore::new();
        store.add_entry("user", KeyStoreEntry::PrivateKeyChain(chain));
        store.writer(password).write().unwrap()
    }

    #[test]
    fn loads_a_certificate_with_and_without_a_password() {
        for password in ["", "correct horse"] {
            let (identity, summary) =
                Identity::from_pkcs12(&pkcs12(password), &Secret::new(password)).unwrap();
            assert_eq!(summary.name, "Test user");
            assert!(identity.to_openssl().is_ok());
        }
    }

    #[test]
    fn a_wrong_password_is_reported() {
        let error = Identity::from_pkcs12(&pkcs12("right"), &Secret::new("wrong")).unwrap_err();
        assert!(matches!(error, IdentityError::Open));
        assert!(matches!(
            Identity::from_pkcs12(b"not a certificate", &Secret::default()),
            Err(IdentityError::Open)
        ));
    }
}
