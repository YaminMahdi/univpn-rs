//! `univpn`: manage and use connections from a terminal, and run the
//! background service.

mod commands;
mod install;
mod service;

use std::{path::PathBuf, process::ExitCode};

use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use univpn_core::tls::Fingerprint;

#[derive(Parser)]
#[command(name = "univpn", version, about = "Connect to UniVPN gateways")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect and keep running in the background
    Connect {
        /// The connection's name; optional when there is only one
        name: Option<String>,
        /// Read the account password from the first line of standard input
        #[arg(long)]
        password_stdin: bool,
        /// Save the entered passwords in the system's password store
        #[arg(long)]
        save: bool,
    },
    /// End the current connection
    Disconnect,
    /// Show the current connection
    Status {
        /// Print the status as JSON
        #[arg(long)]
        json: bool,
    },
    /// List saved connections
    List,
    /// Save a new connection
    Add(AddArgs),
    /// Delete a saved connection and its passwords
    Remove { name: String },
    /// Copy connections from the original UniVPN client
    Import,
    /// Show a gateway's certificate and sign-in method without signing in
    Check { name: Option<String> },
    /// Install the programs, the service and the menu entry (needs root)
    Install,
    /// Remove what `install` added; saved connections are kept (needs root)
    Uninstall,
    /// Run the background service; systemd starts this
    #[command(hide = true)]
    Service {
        /// A user id that may control the service, besides root
        #[arg(long = "allow-user")]
        allow_users: Vec<u32>,
    },
}

#[derive(Args)]
struct AddArgs {
    /// A name of your choice
    name: String,
    /// The gateway's host name or IPv4 address
    #[arg(long)]
    gateway: String,
    #[arg(long, default_value_t = univpn_core::profile::DEFAULT_PORT)]
    port: u16,
    /// The client certificate, a .p12 or .pfx file
    #[arg(long)]
    certificate: Option<PathBuf>,
    /// Leave out when the certificate identifies you
    #[arg(long, default_value = "")]
    username: String,
    /// The SHA-256 fingerprint your administrator gave you for the gateway
    #[arg(long)]
    fingerprint: Option<Fingerprint>,
    /// Use the tunnel even for networks that overlap a local one
    #[arg(long)]
    override_local_networks: bool,
}

fn main() -> ExitCode {
    match run(Cli::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    match command {
        Command::Connect {
            name,
            password_stdin,
            save,
        } => commands::connect(&runtime, name.as_deref(), password_stdin, save),
        Command::Disconnect => commands::disconnect(),
        Command::Status { json } => commands::status(json),
        Command::List => commands::list(),
        Command::Add(args) => commands::add(args),
        Command::Remove { name } => commands::remove(&runtime, &name),
        Command::Import => commands::import(),
        Command::Check { name } => commands::check(&runtime, name.as_deref()),
        Command::Install => install::install(),
        Command::Uninstall => install::uninstall(),
        Command::Service { allow_users } => {
            runtime.block_on(service::run(allow_users.into_iter().collect()))
        }
    }
}
