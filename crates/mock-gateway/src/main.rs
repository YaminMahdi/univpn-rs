//! Runs the test gateway on its own, for trying clients by hand.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
};

use anyhow::Result;
use clap::Parser;
use ipnet::Ipv4Net;
use univpn_mock_gateway::{Behavior, MockGateway, client_certificate};

#[derive(Parser)]
#[command(about = "A UniVPN gateway for tests")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:8443")]
    listen: SocketAddr,
    /// 0 password, 1 certificate, 2 certificate challenge, 3 both.
    #[arg(long, default_value_t = 2)]
    auth_method: u32,
    #[arg(long, default_value = "correct horse")]
    password: String,
    /// 1 sends only the routes through the tunnel; others send everything.
    #[arg(long, default_value_t = 1)]
    route_type: u32,
    #[arg(long = "route", default_value = "198.18.0.0/15")]
    routes: Vec<Ipv4Net>,
    #[arg(long, default_value = "198.18.0.53")]
    dns: Vec<Ipv4Addr>,
    /// Write a client certificate without a password to this file.
    #[arg(long)]
    write_certificate: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(path) = args.write_certificate {
        std::fs::write(path, client_certificate("")?)?;
    }
    let behavior = Behavior {
        auth_method: args.auth_method,
        password: args.password,
        route_type: args.route_type,
        routes: args.routes,
        dns: args.dns,
        print: true,
        ..Behavior::default()
    };
    let gateway = MockGateway::start(args.listen, behavior).await?;
    println!("Listening on {}", gateway.address());
    println!("Fingerprint {}", gateway.fingerprint());
    std::future::pending().await
}
