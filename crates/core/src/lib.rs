//! The parts of univpn-rs shared by the background service, the command line and
//! the desktop application.
//!
//! - [`wire`] and [`session`] speak the gateway's SSL VPN protocol.
//! - [`identity`] and [`tls`] handle client certificates and gateway pinning.
//! - [`profile`] stores connections; [`secrets`] stores their passwords.
//! - [`ipc`] is the message format between the service and its clients.

pub mod failure;
pub mod identity;
pub mod ipc;
pub mod profile;
pub mod secret;
pub mod secrets;
pub mod session;
pub mod tls;
pub mod wire;

pub use failure::Failure;
pub use secret::Secret;
