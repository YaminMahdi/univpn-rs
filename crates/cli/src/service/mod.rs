//! The background service. It runs as root, owns the tunnel and keeps it up
//! while clients come and go.

mod dns;
mod engine;
mod network;
mod routes;
mod server;

pub use server::run;
