//! Saved passwords. Tests keep them in memory instead of the real store.

use univpn_core::{
    Secret,
    secrets::{SecretKind, Secrets, SecretsError},
};
use uuid::Uuid;

#[derive(Clone)]
pub enum Passwords {
    System,
    #[cfg(test)]
    Memory(std::sync::Arc<std::sync::Mutex<Vec<(Uuid, SecretKind, Secret)>>>),
}

impl Passwords {
    /// The saved password. Without a password store there is none.
    pub async fn get(&self, profile: Uuid, kind: SecretKind) -> Option<Secret> {
        match self {
            Self::System => {
                let secrets = Secrets::open().await.ok()?;
                secrets.get(profile, kind).await.ok()?
            }
            #[cfg(test)]
            Self::Memory(saved) => saved
                .lock()
                .unwrap()
                .iter()
                .find(|(id, saved, _)| (*id, *saved) == (profile, kind))
                .map(|(_, _, secret)| secret.clone()),
        }
    }

    /// Saves a password; an empty one removes what was saved.
    pub async fn set(
        &self,
        profile: Uuid,
        kind: SecretKind,
        name: &str,
        secret: &Secret,
    ) -> Result<(), SecretsError> {
        match self {
            Self::System => {
                Secrets::open()
                    .await?
                    .set(profile, kind, name, secret)
                    .await
            }
            #[cfg(test)]
            Self::Memory(saved) => {
                let mut saved = saved.lock().unwrap();
                saved.retain(|(id, saved, _)| (*id, *saved) != (profile, kind));
                if !secret.is_empty() {
                    saved.push((profile, kind, secret.clone()));
                }
                Ok(())
            }
        }
    }

    pub async fn forget(&self, profile: Uuid) -> Result<(), SecretsError> {
        match self {
            Self::System => Secrets::open().await?.forget(profile).await,
            #[cfg(test)]
            Self::Memory(saved) => {
                saved.lock().unwrap().retain(|(id, ..)| *id != profile);
                Ok(())
            }
        }
    }
}
