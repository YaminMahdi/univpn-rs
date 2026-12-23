//! Saved passwords, kept in the desktop's secret store (KWallet, GNOME
//! Keyring or any other Secret Service).

use uuid::Uuid;

use crate::Secret;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretKind {
    /// The account password.
    Account,
    /// The password of the certificate file.
    Certificate,
}

impl SecretKind {
    fn name(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Certificate => "certificate",
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Can’t use the system’s password store: {0}")]
pub struct SecretsError(#[from] oo7::Error);

/// The passwords of all connections.
pub struct Secrets(oo7::Keyring);

impl Secrets {
    /// Opens the store. The desktop may ask the user to unlock it.
    pub async fn open() -> Result<Self, SecretsError> {
        let keyring = oo7::Keyring::new().await?;
        keyring.unlock().await?;
        Ok(Self(keyring))
    }

    pub async fn get(
        &self,
        profile: Uuid,
        kind: SecretKind,
    ) -> Result<Option<Secret>, SecretsError> {
        let id = profile.to_string();
        let items = self.0.search_items(&attributes(&id, kind)).await?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let secret = item.secret().await?;
        Ok(std::str::from_utf8(secret.as_bytes()).ok().map(Secret::new))
    }

    /// Saves `value`, or removes the saved one when it is empty.
    pub async fn set(
        &self,
        profile: Uuid,
        kind: SecretKind,
        label: &str,
        value: &Secret,
    ) -> Result<(), SecretsError> {
        let id = profile.to_string();
        let attributes = attributes(&id, kind);
        if value.is_empty() {
            self.0.delete(&attributes).await?;
        } else {
            let label = format!("univpn-rs: {label} ({} password)", kind.name());
            self.0
                .create_item(&label, &attributes, value.expose(), true)
                .await?;
        }
        Ok(())
    }

    /// Forgets every password of a connection.
    pub async fn forget(&self, profile: Uuid) -> Result<(), SecretsError> {
        let id = profile.to_string();
        for kind in [SecretKind::Account, SecretKind::Certificate] {
            self.0.delete(&attributes(&id, kind)).await?;
        }
        Ok(())
    }
}

fn attributes(profile: &str, kind: SecretKind) -> [(&'static str, &str); 3] {
    [
        ("application", "univpn"),
        ("connection", profile),
        ("kind", kind.name()),
    ]
}
