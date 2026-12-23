use serde::{Deserialize, Serialize};

use crate::tls::ServerCertificate;

/// Why a connection could not be made or did not last.
///
/// The desktop application and the command line both show the [`Display`]
/// text, so each message names the problem and, where there is one, the fix.
///
/// [`Display`]: std::fmt::Display
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    #[error("Can’t reach the gateway: {reason}.")]
    Unreachable { reason: String },

    #[error("The gateway’s certificate isn’t trusted yet.")]
    UntrustedGateway { certificate: ServerCertificate },

    #[error("The gateway’s certificate has changed since you trusted it.")]
    GatewayChanged { certificate: ServerCertificate },

    #[error("The gateway rejected the sign-in. {}", rejection(*code))]
    Rejected { code: i32 },

    #[error("This gateway needs a client certificate. Add a .p12 or .pfx file to the connection.")]
    CertificateRequired,

    #[error("This gateway needs a username. Add it to the connection.")]
    UsernameRequired,

    #[error("This gateway needs a password.")]
    PasswordRequired,

    #[error("The gateway asks for {what}, which univpn-rs doesn’t support.")]
    Unsupported { what: String },

    #[error("The gateway ended the session. Another device may have signed in to this account.")]
    Kicked,

    #[error("The gateway has no free address for this device.")]
    NoAddress,

    #[error("The gateway sent an unexpected reply: {reason}.")]
    Protocol { reason: String },

    #[error("The connection to the gateway was lost: {reason}.")]
    Lost { reason: String },

    #[error("Can’t set up the network on this computer: {reason}.")]
    System { reason: String },
}

impl Failure {
    pub fn protocol(reason: impl Into<String>) -> Self {
        Self::Protocol {
            reason: reason.into(),
        }
    }

    pub fn lost(reason: impl ToString) -> Self {
        Self::Lost {
            reason: reason.to_string(),
        }
    }

    pub fn system(reason: impl ToString) -> Self {
        Self::System {
            reason: reason.to_string(),
        }
    }

    /// Whether the user only has to answer something for the connection to
    /// go on, which is a normal step and no fault.
    pub fn is_question(&self) -> bool {
        matches!(self, Self::UntrustedGateway { .. } | Self::PasswordRequired)
    }

    /// Whether trying again without the user's help can succeed.
    ///
    /// A rejected sign-in is never retried: repeating a wrong password locks
    /// the account on many gateways.
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Unreachable { .. } | Self::Lost { .. } | Self::NoAddress
        )
    }
}

/// Meanings confirmed from the original client's result handling. Any other
/// code is shown as a number instead of a guess.
fn rejection(code: i32) -> String {
    match code {
        -1 => "Check the username, password and certificate.".into(),
        -11 | -13 => "The password has expired and must be changed.".into(),
        -100 => "It wants a code sent by text message, which univpn-rs doesn’t support.".into(),
        other => format!("It gave the code {other}."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejected_sign_in_is_not_retried() {
        assert!(!Failure::Rejected { code: -1 }.is_transient());
        assert!(!Failure::Kicked.is_transient());
        assert!(Failure::lost("timed out").is_transient());
    }
}
