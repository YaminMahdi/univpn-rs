//! Keeps the application to one instance. Starting it again shows the window
//! of the one that is already running.

use std::{
    fs, io,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    thread,
};

use async_channel::Sender;
use directories::BaseDirs;

pub enum Launch {
    First(Instance),
    /// Another instance is running and has been asked to show its window.
    Repeated,
}

pub struct Instance {
    listener: Option<UnixListener>,
}

pub fn claim() -> Launch {
    let path = BaseDirs::new()
        .and_then(|dirs| Some(dirs.runtime_dir()?.join("univpn-desktop.sock")))
        .unwrap_or_else(|| PathBuf::from("/nonexistent"));
    claim_at(&path)
}

fn claim_at(path: &Path) -> Launch {
    if UnixStream::connect(path).is_ok() {
        return Launch::Repeated;
    }
    // Nobody answers, so a file still there is left from a crash.
    let _ = fs::remove_file(path);
    // Without a socket the application still works, only not as one instance.
    Launch::First(Instance {
        listener: UnixListener::bind(path).ok(),
    })
}

impl Instance {
    /// Calls for the window whenever the application is started again.
    pub fn listen<T: Clone + Send + 'static>(self, calls: Sender<T>, show: T) {
        let Some(listener) = self.listener else {
            return;
        };
        thread::spawn(move || {
            for call in listener.incoming() {
                let ended = |error: io::Error| error.kind() != io::ErrorKind::ConnectionAborted;
                if call.is_err_and(ended) || calls.send_blocking(show.clone()).is_err() {
                    break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_start_calls_the_first() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("instance.sock");
        let Launch::First(first) = claim_at(&path) else {
            panic!("nothing else runs here");
        };
        let (calls, received) = async_channel::unbounded();
        first.listen(calls, ());
        assert!(matches!(claim_at(&path), Launch::Repeated));
        received.recv_blocking().unwrap();
    }

    #[test]
    fn a_socket_left_by_a_crash_is_replaced() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("instance.sock");
        drop(UnixListener::bind(&path).unwrap());
        assert!(path.exists());
        assert!(matches!(claim_at(&path), Launch::First(_)));
    }
}
