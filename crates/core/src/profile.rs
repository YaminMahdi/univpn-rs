//! Saved connections.

use std::{
    fs, io,
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
};

use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::tls::Fingerprint;

pub const DEFAULT_PORT: u16 = 443;

/// One saved connection. Passwords are never part of it; see
/// [`secrets`](crate::secrets).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: Uuid,
    pub name: String,
    pub gateway: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// Empty when the certificate names the user.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<PathBuf>,
    /// The gateway certificate the user has trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<Fingerprint>,
    #[serde(default = "yes")]
    pub reconnect: bool,
    /// Send traffic for the gateway's networks through the tunnel even where
    /// they overlap a local network.
    #[serde(default)]
    pub override_local_networks: bool,
    /// Whether the password store has something for this connection. Looking
    /// for nothing could still make the desktop ask to unlock the store.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_saved_passwords: bool,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn yes() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("Enter a name for this connection.")]
    Name,
    #[error("Enter the gateway as a host name or IPv4 address, without https:// or a path.")]
    Gateway,
    #[error("Enter a port from 1 to 65535.")]
    Port,
}

impl Profile {
    pub fn new(name: impl Into<String>, gateway: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            gateway: gateway.into(),
            port: DEFAULT_PORT,
            username: String::new(),
            certificate: None,
            fingerprint: None,
            reconnect: true,
            override_local_networks: false,
            has_saved_passwords: false,
        }
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(ProfileError::Name);
        }
        if !is_valid_gateway(&self.gateway) {
            return Err(ProfileError::Gateway);
        }
        if self.port == 0 {
            return Err(ProfileError::Port);
        }
        Ok(())
    }

    /// The address as shown to people: the port only when it is unusual.
    pub fn address(&self) -> String {
        if self.port == DEFAULT_PORT {
            self.gateway.clone()
        } else {
            format!("{}:{}", self.gateway, self.port)
        }
    }
}

pub fn is_valid_gateway(value: &str) -> bool {
    value.len() <= 253
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("Can’t find your home folder.")]
    NoHome,
    #[error("Can’t read or save {}: {source}.", path.display())]
    File { path: PathBuf, source: io::Error },
    #[error("Can’t understand {}: {reason}", path.display())]
    Format { path: PathBuf, reason: String },
}

/// The connections file, `~/.config/univpn/connections.toml`.
#[derive(Clone, Debug)]
pub struct ProfileStore {
    path: PathBuf,
}

#[derive(Default, Serialize, Deserialize)]
struct Document {
    #[serde(default, rename = "connection")]
    connections: Vec<Profile>,
}

impl ProfileStore {
    pub fn open_default() -> Result<Self, StoreError> {
        let dirs = ProjectDirs::from("", "", "univpn").ok_or(StoreError::NoHome)?;
        Ok(Self::at(dirs.config_dir().join("connections.toml")))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// Whether anything has been saved yet.
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    pub fn load(&self) -> Result<Vec<Profile>, StoreError> {
        let text = match fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => return Err(self.file_error(source)),
        };
        let document: Document = toml::from_str(&text).map_err(|error| StoreError::Format {
            path: self.path.clone(),
            reason: error.message().to_owned(),
        })?;
        Ok(document.connections)
    }

    /// Replaces the file in one step, so a crash can't leave half of it.
    pub fn save(&self, profiles: &[Profile]) -> Result<(), StoreError> {
        let document = Document {
            connections: profiles.to_vec(),
        };
        let text = toml::to_string_pretty(&document).map_err(|error| StoreError::Format {
            path: self.path.clone(),
            reason: error.to_string(),
        })?;
        replace(&self.path, text.as_bytes()).map_err(|source| self.file_error(source))
    }

    /// Copies a certificate file into the store's folder, for this user only.
    fn keep_certificate(&self, source: &Path) -> io::Result<PathBuf> {
        let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let target = self.path.with_file_name("certificates").join(name);
        replace(&target, &fs::read(source)?)?;
        Ok(target)
    }

    fn file_error(&self, source: io::Error) -> StoreError {
        StoreError::File {
            path: self.path.clone(),
            source,
        }
    }
}

/// Writes a private file in one step, creating its folder.
fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temporary)?;
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temporary, path));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// SSL connections saved by the original client in `~/UniVPN/config`, with
/// their certificate copied next to `store`.
///
/// Saved passwords are encrypted for that client and can't be carried over.
/// The certificate is picked only when there is exactly one, because the old
/// files don't record which one a connection used.
pub fn import_legacy(store: &ProfileStore) -> Vec<Profile> {
    let Some(home) = BaseDirs::new().map(|dirs| dirs.home_dir().join("UniVPN")) else {
        return Vec::new();
    };
    let mut profiles = read_legacy(&home.join("config"), Path::new("/opt/UniVPN/certificate"));
    for profile in &mut profiles {
        // Without a copy, uninstalling the old client would break these.
        if let Some(copy) = profile
            .certificate
            .as_deref()
            .and_then(|path| store.keep_certificate(path).ok())
        {
            profile.certificate = Some(copy);
        }
    }
    profiles
}

fn read_legacy(config: &Path, certificates: &Path) -> Vec<Profile> {
    let certificate = match files_with(certificates, &["p12", "pfx"]).as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    };
    files_with(config, &["ini"])
        .into_iter()
        .filter_map(|path| {
            let text = String::from_utf8_lossy(&fs::read(&path).ok()?).into_owned();
            let value = |key: &str| {
                text.lines()
                    .filter_map(|line| line.split_once('='))
                    .find(|(name, _)| name.trim() == key)
                    .map(|(_, value)| value.trim().to_owned())
            };
            if value("iConnectionType")? != "1" {
                return None;
            }
            let mut profile = Profile::new(
                path.file_stem()?.to_string_lossy(),
                value("GatewayAddress")?,
            );
            profile.port = value("GatewayPort")?.parse().ok()?;
            profile.override_local_networks = value("iroutecoverEnable").as_deref() == Some("1");
            profile.certificate.clone_from(&certificate);
            profile.validate().ok()?;
            Some(profile)
        })
        .collect()
}

fn files_with(folder: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension().is_some_and(|extension| {
                extensions
                    .iter()
                    .any(|wanted| extension.eq_ignore_ascii_case(wanted))
            })
        })
        .collect();
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn saved_profiles_load_unchanged_and_stay_private() {
        let folder = tempfile::tempdir().unwrap();
        let store = ProfileStore::at(folder.path().join("new/connections.toml"));
        assert_eq!(store.load().unwrap(), []);

        let mut profile = Profile::new("Office", "vpn.example.org");
        profile.certificate = Some("/home/user/cert.p12".into());
        profile.fingerprint = Some(Fingerprint::of(b"gateway"));
        store.save(std::slice::from_ref(&profile)).unwrap();

        assert_eq!(store.load().unwrap(), [profile]);
        let mode = fs::metadata(&store.path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read_dir(folder.path().join("new")).unwrap().count(), 1);
    }

    #[test]
    fn a_damaged_file_is_an_error_and_not_an_empty_list() {
        let folder = tempfile::tempdir().unwrap();
        let store = ProfileStore::at(folder.path().join("connections.toml"));
        fs::write(&store.path, "[[connection]\nname=").unwrap();
        assert!(matches!(store.load(), Err(StoreError::Format { .. })));
    }

    #[test]
    fn gateways_must_be_plain_hosts() {
        for valid in ["vpn.example.org", "192.0.2.1", "vpn-1"] {
            assert!(is_valid_gateway(valid), "{valid}");
        }
        for invalid in [
            "",
            "https://vpn.example.org",
            "a b",
            "vpn/",
            "-a",
            "a..b",
            "a\r\nb",
        ] {
            assert!(!is_valid_gateway(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn imports_ssl_connections_of_the_original_client() {
        let folder = tempfile::tempdir().unwrap();
        let (config, certificates) = (folder.path().join("c"), folder.path().join("p"));
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&certificates).unwrap();
        fs::write(certificates.join("user.P12"), "").unwrap();
        fs::write(
            config.join("Office.ini"),
            "[GLOBAL]\r\niConnectionType = 1\r\nGatewayAddress = vpn.example.org\r\n\
             GatewayPort = 8443\r\niroutecoverEnable = 1\r\n",
        )
        .unwrap();
        fs::write(config.join("Ipsec.ini"), "[GLOBAL]\niConnectionType = 0\n").unwrap();

        let profiles = read_legacy(&config, &certificates);

        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "Office");
        assert_eq!(profiles[0].address(), "vpn.example.org:8443");
        assert!(profiles[0].override_local_networks);
        assert_eq!(profiles[0].certificate, Some(certificates.join("user.P12")));

        let store = ProfileStore::at(folder.path().join("new/connections.toml"));
        let copy = store
            .keep_certificate(&certificates.join("user.P12"))
            .unwrap();
        assert_eq!(copy, folder.path().join("new/certificates/user.P12"));
        assert_eq!(
            fs::metadata(copy).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
