//! Talking to the background service without blocking the interface.

use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

use async_channel::{Receiver, Sender};
use univpn_core::ipc::{Client, Event, Request};

const RETRY: Duration = Duration::from_secs(2);

/// Whether the service can be used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    /// Not known yet.
    #[default]
    Unknown,
    Online,
    /// Nothing answers at the socket.
    Stopped,
    /// As `Stopped`, and there is no system service that could be started.
    NotInstalled,
    /// The service runs for another user of this computer.
    Refused,
}

pub enum Update {
    Availability(Availability),
    Event(Event),
}

/// Follows the service from a thread of its own, coming back whenever the
/// service does. It ends when the receiver is dropped.
pub fn watch(socket: PathBuf) -> Receiver<Update> {
    let (sender, receiver) = async_channel::unbounded();
    thread::spawn(move || {
        while !sender.is_closed() {
            let availability = follow(&socket, &sender);
            if sender
                .send_blocking(Update::Availability(availability))
                .is_err()
            {
                break;
            }
            thread::sleep(RETRY);
        }
    });
    receiver
}

/// Forwards events until the connection ends, and says what that means.
fn follow(socket: &Path, sender: &Sender<Update>) -> Availability {
    let mut client = match Client::connect_to(socket) {
        Ok(client) => client,
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            return Availability::Refused;
        }
        Err(_) if !is_installed() => return Availability::NotInstalled,
        Err(_) => return Availability::Stopped,
    };
    let mut answered = false;
    if client.send(&Request::Watch).is_ok() {
        while let Ok(event) = client.next_event() {
            if !answered {
                answered = true;
                let _ = sender.send_blocking(Update::Availability(Availability::Online));
            }
            if sender.send_blocking(Update::Event(event)).is_err() {
                break;
            }
        }
    }
    if answered {
        Availability::Stopped
    } else {
        // The service hangs up on people it doesn't work for.
        Availability::Refused
    }
}

/// Hands over a request. The outcome arrives through [`watch`].
pub fn send(socket: &Path, request: &Request) -> io::Result<()> {
    Client::connect_to(socket)?.send(request)
}

/// Where systemd looks for services of the administrator and of packages.
const UNIT_FOLDERS: [&str; 3] = [
    "/etc/systemd/system",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
];

fn is_installed() -> bool {
    UNIT_FOLDERS
        .iter()
        .any(|folder| Path::new(folder).join("univpn.service").exists())
}

/// The command that installs the service, with the program next to this one.
pub fn install_command() -> String {
    let program = std::env::current_exe()
        .map(|this| this.with_file_name("univpn"))
        .ok()
        .filter(|program| program.is_file());
    let program = program.map_or_else(|| "univpn".into(), |it| it.display().to_string());
    format!("sudo '{program}' install")
}

/// Starts the system service; the desktop asks for permission.
pub fn start() -> Result<(), String> {
    let output = Command::new("systemctl")
        .args(["start", "univpn.service"])
        .output()
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(error
        .lines()
        .next()
        .unwrap_or("systemctl failed")
        .to_owned())
}
