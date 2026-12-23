//! Runs one connection from sign-in to sign-out, reconnecting when the link
//! drops.

use std::{
    collections::VecDeque,
    net::IpAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::{
    net::lookup_host,
    sync::{broadcast, mpsc, watch},
    task::JoinHandle,
    time::{Instant, MissedTickBehavior, interval, sleep, timeout},
};
use tun_rs::AsyncDevice;
use univpn_core::{
    Failure,
    ipc::{
        ActiveNetwork, Activity, ConnectRequest, Connection, Event, Level, Phase, Status, Traffic,
    },
    session::{Gateway, Tunnel, TunnelReader, TunnelWriter},
    wire::{Command, HEADER_LEN, Login, Network},
};

use super::network::{INTERFACE, MTU, TunnelNetwork, visible_routes};

const KEEPALIVE: Duration = Duration::from_secs(10);
/// Missed keepalives before the link counts as lost.
const MAX_MISSED: u32 = 2;
/// Attempts to resume the same session before signing in again.
const RESUME_ATTEMPTS: u32 = 3;
const FIRST_RETRY: Duration = Duration::from_secs(3);
const LAST_RETRY: Duration = Duration::from_secs(60);
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(4);
const ACTIVITY_LIMIT: usize = 500;

/// The state clients see. Cheap to clone; every clone is the same state.
#[derive(Clone)]
pub struct Monitor(Arc<Shared>);

struct Shared {
    status: watch::Sender<Status>,
    activity: Mutex<VecDeque<Activity>>,
    news: broadcast::Sender<Activity>,
    next_id: AtomicU64,
}

impl Monitor {
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            status: watch::Sender::default(),
            activity: Mutex::default(),
            news: broadcast::channel(64).0,
            next_id: AtomicU64::new(1),
        }))
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }

    /// Past activity and a receiver for what follows it.
    pub fn activity(&self) -> (Vec<Event>, broadcast::Receiver<Activity>) {
        // Subscribing under the lock means no entry is missed or repeated.
        let past = self.0.activity.lock().expect("no panics hold the lock");
        let news = self.0.news.subscribe();
        (past.iter().cloned().map(Event::Activity).collect(), news)
    }

    pub fn log(&self, level: Level, message: impl Into<String>) {
        let message = message.into();
        eprintln!("{message}");
        let entry = Activity {
            id: self.0.next_id.fetch_add(1, Ordering::Relaxed),
            time: now(),
            level,
            message,
        };
        let mut past = self.0.activity.lock().expect("no panics hold the lock");
        if past.len() == ACTIVITY_LIMIT {
            past.pop_front();
        }
        past.push_back(entry.clone());
        let _ = self.0.news.send(entry);
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        self.0.status.send_modify(change);
    }

    fn enter(&self, phase: Phase) {
        self.update(|status| status.phase = phase);
    }
}

/// Starts and stops connections, one at a time.
pub struct Engine {
    monitor: Monitor,
    running: Option<Running>,
}

struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Engine {
    pub fn new(monitor: Monitor) -> Self {
        Self {
            monitor,
            running: None,
        }
    }

    /// Ends the current connection, if any, and starts a new one.
    pub async fn connect(&mut self, request: ConnectRequest) {
        self.disconnect().await;
        self.monitor.update(|status| {
            *status = Status {
                phase: Phase::Contacting,
                connection: Some(Connection {
                    profile: request.profile,
                    name: request.name.clone(),
                    gateway: request.gateway.clone(),
                    network: None,
                    traffic: Traffic::default(),
                }),
                failure: None,
            };
        });
        let (stop, stopped) = watch::channel(false);
        let session = Session {
            gateway: Gateway {
                host: request.gateway.clone(),
                port: request.port,
                fingerprint: request.fingerprint,
            },
            request,
            monitor: self.monitor.clone(),
            stopped,
            traffic: Arc::default(),
        };
        self.running = Some(Running {
            stop,
            task: tokio::spawn(session.run()),
        });
    }

    /// Ends the current connection and waits until the network is restored.
    pub async fn disconnect(&mut self) {
        if let Some(Running { stop, task }) = self.running.take() {
            let _ = stop.send(true);
            if task.await.is_err() {
                self.monitor
                    .log(Level::Error, "The connection stopped unexpectedly.");
                self.monitor.update(|status| {
                    status.phase = Phase::Disconnected;
                    status.failure = Some(Failure::system("an internal error"));
                });
            }
        }
    }
}

#[derive(Default)]
struct Counters {
    received: AtomicU64,
    sent: AtomicU64,
}

impl Counters {
    fn read(&self) -> Traffic {
        Traffic {
            received: self.received.load(Ordering::Relaxed),
            sent: self.sent.load(Ordering::Relaxed),
        }
    }
}

/// Why a step stopped: a failure, or the user asked.
enum Stop {
    User,
    Failure(Failure),
}

impl From<Failure> for Stop {
    fn from(failure: Failure) -> Self {
        Self::Failure(failure)
    }
}

struct Session {
    gateway: Gateway,
    request: ConnectRequest,
    monitor: Monitor,
    stopped: watch::Receiver<bool>,
    traffic: Arc<Counters>,
}

/// Runs `work` until it finishes or the user disconnects.
async fn until_stopped<T>(
    stopped: &watch::Receiver<bool>,
    work: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Stop> {
    let mut stopped = stopped.clone();
    tokio::select! {
        _ = stopped.wait_for(|stopped| *stopped) => Err(Stop::User),
        result = work => Ok(result?),
    }
}

impl Session {
    async fn run(self) {
        let monitor = self.monitor.clone();
        let name = self.request.name.clone();
        monitor.log(Level::Info, format!("Connecting to “{name}”."));
        let mut retry = FIRST_RETRY;
        let failure = loop {
            let mut online = false;
            let failure = match self.connect_once(&mut online).await {
                Err(Stop::Failure(failure)) => failure,
                Err(Stop::User) | Ok(()) => break None,
            };
            if online {
                retry = FIRST_RETRY;
            }
            // The first connection fails at once, so the user can fix it.
            let has_worked = monitor.0.status.borrow().phase == Phase::Reconnecting || online;
            if !(self.request.reconnect && has_worked && failure.is_transient()) {
                break Some(failure);
            }
            monitor.log(
                Level::Warning,
                format!("{failure} Trying again in {} seconds.", retry.as_secs()),
            );
            monitor.update(|status| {
                status.phase = Phase::Reconnecting;
                if let Some(connection) = &mut status.connection {
                    connection.network = None;
                }
            });
            let wait = async {
                sleep(retry).await;
                Ok(())
            };
            if until_stopped(&self.stopped, wait).await.is_err() {
                break None;
            }
            retry = (retry * 2).min(LAST_RETRY);
        };
        match &failure {
            Some(failure) if failure.is_question() => monitor.log(Level::Info, failure.to_string()),
            Some(failure) => monitor.log(Level::Error, failure.to_string()),
            None => monitor.log(Level::Info, format!("Disconnected from “{name}”.")),
        }
        monitor.update(|status| {
            status.phase = Phase::Disconnected;
            status.failure = failure;
            if let Some(connection) = &mut status.connection {
                connection.network = None;
                connection.traffic = self.traffic.read();
            }
        });
    }

    /// Signs in and carries traffic until the session ends.
    async fn connect_once(&self, online: &mut bool) -> Result<(), Stop> {
        let reconnecting = self.monitor.0.status.borrow().phase == Phase::Reconnecting;
        let enter = |phase| {
            // A reconnection stays one phase instead of flickering through all.
            if !reconnecting {
                self.monitor.enter(phase);
            }
        };
        let (gateway, stopped) = (&self.gateway, &self.stopped);
        enter(Phase::Contacting);
        let address = until_stopped(stopped, self.resolve()).await?;
        let method = until_stopped(stopped, gateway.greet()).await?;
        enter(Phase::SigningIn);
        let sign_in = gateway.sign_in(
            method,
            &self.request.username,
            &self.request.password,
            self.request.identity.as_ref(),
        );
        let login = until_stopped(stopped, sign_in).await?;
        self.monitor.log(Level::Info, "Signed in.");
        if login.password_expires_soon {
            self.monitor
                .log(Level::Warning, "Your password expires soon.");
        }
        // From here the gateway holds a session, so every way out signs out.
        enter(Phase::Configuring);
        let result = self.hold_session(&login, address, online).await;
        if matches!(result, Err(Stop::User)) {
            self.monitor.enter(Phase::Disconnecting);
        }
        if !matches!(result, Err(Stop::Failure(Failure::Kicked))) {
            // Usually the link is down when this fails; don't make anyone wait.
            let signed_out = timeout(SIGN_OUT_LIMIT, gateway.sign_out(&login)).await;
            if !matches!(signed_out, Ok(Ok(()))) {
                self.monitor.log(
                    Level::Warning,
                    "Couldn’t reach the gateway to sign out. The session ends there on its own.",
                );
            }
        }
        result
    }

    async fn resolve(&self) -> Result<IpAddr, Failure> {
        let unreachable = |reason: String| Failure::Unreachable { reason };
        lookup_host((self.gateway.host.as_str(), self.gateway.port))
            .await
            .map_err(|_| unreachable(format!("“{}” wasn’t found", self.gateway.host)))?
            .next()
            .map(|address| address.ip())
            .ok_or_else(|| unreachable(format!("“{}” has no address", self.gateway.host)))
    }

    async fn hold_session(
        &self,
        login: &Login,
        gateway_address: IpAddr,
        online: &mut bool,
    ) -> Result<(), Stop> {
        let (mut tunnel, settings) =
            until_stopped(&self.stopped, self.gateway.open_tunnel(login)).await?;
        let network = TunnelNetwork::open(
            gateway_address,
            &settings,
            self.request.override_local_networks,
        )
        .await?;
        *online = true;
        self.announce(&network, &settings);
        let result = loop {
            match self.carry(tunnel, &network).await {
                Stop::Failure(failure) if failure.is_transient() && self.request.reconnect => {
                    self.monitor
                        .log(Level::Warning, format!("{failure} Reconnecting."));
                    self.monitor.enter(Phase::Reconnecting);
                    match self.resume(login, &settings).await {
                        Ok(resumed) => tunnel = resumed,
                        Err(stop) => break stop,
                    }
                    self.monitor.enter(Phase::Connected);
                    self.monitor.log(Level::Info, "Reconnected.");
                }
                stop => break stop,
            }
        };
        network.close().await;
        Err(result)
    }

    fn announce(&self, network: &TunnelNetwork, settings: &Network) {
        self.monitor.log(
            Level::Info,
            format!("Connected with address {}.", settings.address.addr()),
        );
        self.monitor.update(|status| {
            status.phase = Phase::Connected;
            status.failure = None;
            if let Some(connection) = &mut status.connection {
                connection.network = Some(ActiveNetwork {
                    since: now(),
                    interface: INTERFACE.into(),
                    address: settings.address.addr(),
                    routes: settings
                        .routes
                        .is_some()
                        .then(|| visible_routes(&network.routes, &settings.dns)),
                    dns: settings.dns.clone(),
                });
            }
        });
    }

    /// Opens a new tunnel for the same session, keeping the interface and its
    /// open connections. That only works while the address stays the same.
    async fn resume(&self, login: &Login, settings: &Network) -> Result<Tunnel, Stop> {
        let mut attempt = 1;
        loop {
            match until_stopped(&self.stopped, self.gateway.open_tunnel(login)).await {
                Ok((tunnel, new)) if new.address == settings.address => return Ok(tunnel),
                Ok(_) => return Err(Failure::lost("the gateway assigned a new address").into()),
                Err(Stop::Failure(failure))
                    if failure.is_transient() && attempt < RESUME_ATTEMPTS =>
                {
                    attempt += 1;
                    let wait = async {
                        sleep(FIRST_RETRY).await;
                        Ok(())
                    };
                    until_stopped(&self.stopped, wait).await?;
                }
                Err(stop) => return Err(stop),
            }
        }
    }

    /// Moves packets both ways until something ends the tunnel.
    async fn carry(&self, tunnel: Tunnel, network: &TunnelNetwork) -> Stop {
        let Tunnel { reader, writer } = tunnel;
        let (keepalive, due) = mpsc::channel(1);
        let device = &network.device;
        let work = async {
            let result: Result<(), Failure> = tokio::select! {
                result = send_packets(device, writer, due, &self.traffic) => result,
                result = self.receive_packets(network, reader, keepalive) => result,
            };
            result
        };
        match until_stopped(&self.stopped, work).await {
            Ok(()) => Stop::Failure(Failure::lost("the tunnel closed")),
            Err(stop) => stop,
        }
    }

    async fn receive_packets(
        &self,
        network: &TunnelNetwork,
        mut reader: TunnelReader,
        keepalive: mpsc::Sender<()>,
    ) -> Result<(), Failure> {
        let mut tick = interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (mut heard, mut missed) = (Instant::now(), 0);
        loop {
            tokio::select! {
                frame = reader.next() => {
                    let frame = frame?;
                    (heard, missed) = (Instant::now(), 0);
                    match frame.command {
                        Command::Data => {
                            let received = frame.payload.len() as u64;
                            self.traffic.received.fetch_add(received, Ordering::Relaxed);
                            // The kernel refuses malformed packets; one bad
                            // packet is no reason to end the tunnel.
                            let _ = network.device.send(&frame.payload).await;
                        }
                        Command::Kick => return Err(Failure::Kicked),
                        Command::NoAddress => return Err(Failure::NoAddress),
                        _ => {}
                    }
                }
                _ = tick.tick() => {
                    self.publish_traffic();
                    if network.keep()? {
                        self.monitor.log(
                            Level::Info,
                            "Another program changed the name servers; restored them.",
                        );
                    }
                    if heard.elapsed() >= KEEPALIVE * (missed + 1) {
                        if missed == MAX_MISSED {
                            return Err(Failure::lost("the gateway stopped answering"));
                        }
                        missed += 1;
                        let _ = keepalive.try_send(());
                    }
                }
            }
        }
    }

    fn publish_traffic(&self) {
        let traffic = self.traffic.read();
        self.monitor.0.status.send_if_modified(|status| {
            let Some(connection) = &mut status.connection else {
                return false;
            };
            let changed = connection.traffic != traffic;
            connection.traffic = traffic;
            changed
        });
    }
}

async fn send_packets(
    device: &AsyncDevice,
    mut writer: TunnelWriter,
    mut keepalive: mpsc::Receiver<()>,
    traffic: &Counters,
) -> Result<(), Failure> {
    let mut packet = [0; MTU as usize + HEADER_LEN];
    loop {
        tokio::select! {
            read = device.recv(&mut packet) => {
                let len = read.map_err(Failure::system)?;
                // The gateway's addresses are IPv4 only.
                if packet[0] >> 4 == 4 {
                    writer.send(Command::Data, &packet[..len]).await?;
                    traffic.sent.fetch_add(len as u64, Ordering::Relaxed);
                }
            }
            due = keepalive.recv() => match due {
                Some(()) => writer.send(Command::KeepAlive, &[]).await?,
                None => return Ok(()),
            },
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
