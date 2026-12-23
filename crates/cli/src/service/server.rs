//! The service's socket.

use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::{FileTypeExt as _, PermissionsExt as _},
    path::Path,
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    net::{UnixListener, UnixStream, unix::OwnedWriteHalf},
    signal::unix::{SignalKind, signal},
    sync::{Mutex, broadcast::error::RecvError},
};
use univpn_core::{
    ipc::{Event, Level, MAX_MESSAGE_LEN, Request, socket_path},
    profile::is_valid_gateway,
};

use super::{
    dns,
    engine::{Engine, Monitor},
    routes,
};

/// Serves clients until the process is told to stop. Only root and `users`
/// may connect: whoever controls the service controls the network.
pub async fn run(users: HashSet<u32>) -> Result<()> {
    // A killed service couldn’t clean up after itself.
    dns::restore();
    if let Err(failure) = routes::remove_leftovers().await {
        eprintln!("{failure}");
    }
    let path = socket_path();
    let listener = listen(&path)?;
    let monitor = Monitor::new();
    let engine = Arc::new(Mutex::new(Engine::new(monitor.clone())));
    let (mut terminate, mut interrupt) = (
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
    );
    loop {
        tokio::select! {
            client = listener.accept() => {
                let (stream, _) = client.context("accept a client")?;
                let uid = stream.peer_cred().context("identify a client")?.uid();
                if uid != 0 && !users.contains(&uid) {
                    monitor.log(Level::Warning, format!("Refused user {uid}."));
                    continue;
                }
                let (engine, monitor) = (engine.clone(), monitor.clone());
                tokio::spawn(async move {
                    // A client that goes away in the middle is not an error.
                    let _ = serve(stream, &engine, &monitor).await;
                });
            }
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
        }
    }
    engine.lock().await.disconnect().await;
    let _ = fs::remove_file(path);
    Ok(())
}

fn listen(path: &Path) -> Result<UnixListener> {
    let folder = path.parent().context("the socket path has no folder")?;
    fs::create_dir_all(folder).with_context(|| format!("create {}", folder.display()))?;
    match fs::symlink_metadata(path) {
        Ok(existing) if existing.file_type().is_socket() => {
            if std::os::unix::net::UnixStream::connect(path).is_ok() {
                bail!("the service is already running");
            }
            fs::remove_file(path)?;
        }
        Ok(_) => bail!("{} exists and is not a socket", path.display()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener =
        UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    // Anyone may knock; the peer's user id decides who is let in.
    fs::set_permissions(path, fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

async fn serve(stream: UnixStream, engine: &Mutex<Engine>, monitor: &Monitor) -> Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    loop {
        // Holds a password: read into a buffer that is wiped afterwards.
        let mut line = zeroize::Zeroizing::new(Vec::new());
        let mut limited = (&mut reader).take(MAX_MESSAGE_LEN);
        if limited.read_until(b'\n', &mut line).await? == 0 {
            return Ok(());
        }
        match serde_json::from_slice(&line).context("read a request")? {
            Request::Connect(request) => {
                if !is_valid_gateway(&request.gateway) || request.port == 0 {
                    bail!("the gateway address is invalid");
                }
                engine.lock().await.connect(*request).await;
            }
            Request::Disconnect => {
                let mut engine = engine.lock().await;
                engine.disconnect().await;
            }
            Request::Watch => return watch(&mut writer, monitor).await,
        }
        let status = monitor.status().borrow().clone();
        send(&mut writer, &Event::Status(Box::new(status))).await?;
    }
}

/// Sends the present state, then every change until the client leaves.
async fn watch(writer: &mut OwnedWriteHalf, monitor: &Monitor) -> Result<()> {
    let (past, mut news) = monitor.activity();
    for event in &past {
        send(writer, event).await?;
    }
    let mut status = monitor.status();
    status.mark_changed();
    loop {
        tokio::select! {
            changed = status.changed() => {
                changed?;
                let current = status.borrow_and_update().clone();
                send(writer, &Event::Status(Box::new(current))).await?;
            }
            entry = news.recv() => match entry {
                Ok(entry) => send(writer, &Event::Activity(entry)).await?,
                // A slow client only misses old lines.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return Ok(()),
            },
        }
    }
}

async fn send(writer: &mut OwnedWriteHalf, event: &Event) -> Result<()> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    writer.write_all(&line).await.context("answer a client")
}
