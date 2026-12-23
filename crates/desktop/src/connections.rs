//! The application's state: saved connections, and what the service is doing
//! with them. Views read it and call its commands; it owns no presentation.

use std::path::PathBuf;

use gpui_kit::{AppContext as _, Context, SharedString, Task};
use univpn_core::{
    Failure, Secret,
    identity::{Identity, IdentityError},
    ipc::{Activity, ConnectRequest, Connection, Event, Phase, Request, Status},
    profile::{Profile, ProfileStore, StoreError, import_legacy},
    secrets::SecretKind,
    tls::{Fingerprint, ServerCertificate},
};
use uuid::Uuid;

use crate::{
    passwords::Passwords,
    service::{self, Availability, Update},
};

const ACTIVITY_LIMIT: usize = 500;

pub struct Connections {
    store: ProfileStore,
    passwords: Passwords,
    socket: PathBuf,
    profiles: Vec<Profile>,
    /// Why the saved connections can't be read. Nothing is saved meanwhile,
    /// so a damaged file is never replaced by an empty one.
    store_error: Option<SharedString>,
    availability: Availability,
    status: Status,
    activity: Vec<Activity>,
    attempt: Option<Attempt>,
    /// The connection the user last tried, for a window that opens later.
    last_tried: Option<Uuid>,
    /// A connection that failed before the service was asked.
    local_problem: Option<(Uuid, Problem)>,
    question: Option<Question>,
    notices: Vec<Notice>,
    _watch: Option<Task<()>>,
}

/// A connection being made from this window. Only these ask questions.
struct Attempt {
    profile: Uuid,
    entered: Entered,
    stage: Stage,
}

enum Stage {
    /// Collecting the passwords and the certificate. Dropping it cancels.
    Preparing {
        _task: Task<()>,
    },
    Sent,
    /// Waiting for the answer to a [`Question`].
    Asking,
    /// Over, but the passwords that did work are kept for the next try.
    Rejected,
}

/// Passwords typed for one attempt, saved once they have worked.
#[derive(Clone, Default)]
struct Entered(Vec<EnteredPassword>);

#[derive(Clone)]
struct EnteredPassword {
    kind: SecretKind,
    secret: Secret,
    remember: bool,
}

impl Entered {
    fn get(&self, kind: SecretKind) -> Option<&Secret> {
        self.0
            .iter()
            .find(|entered| entered.kind == kind)
            .map(|entered| &entered.secret)
    }

    fn insert(&mut self, password: EnteredPassword) {
        self.0.retain(|entered| entered.kind != password.kind);
        self.0.push(password);
    }
}

/// Something only the user can decide, for the window to ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Question {
    Password {
        profile: Uuid,
        kind: SecretKind,
        retry: bool,
    },
    Trust {
        profile: Uuid,
        certificate: ServerCertificate,
        changed: bool,
    },
}

/// Something that happened on its own and has no other place to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A working connection ended without the user asking.
    Lost {
        name: String,
        reason: String,
    },
    /// An attempt ended without a connection. Its page says so too, but the
    /// tray can start one while no window is there to see.
    NotConnected {
        name: String,
        reason: String,
    },
    PasswordNotSaved(String),
    PasswordNotDeleted(String),
    ServiceNotStarted(String),
}

/// Why a connection isn't up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Failure(Failure),
    Certificate(SharedString),
    CertificatePassword,
}

/// What the user can do about a [`Problem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recovery {
    ReviewGateway,
    EnterPassword(SecretKind),
    EditConnection,
}

impl Problem {
    pub fn message(&self) -> SharedString {
        match self {
            Self::Failure(failure) => failure.to_string().into(),
            Self::Certificate(message) => message.clone(),
            Self::CertificatePassword => "The certificate is protected by a password.".into(),
        }
    }

    pub fn recovery(&self) -> Option<Recovery> {
        match self {
            Self::Failure(Failure::UntrustedGateway { .. } | Failure::GatewayChanged { .. }) => {
                Some(Recovery::ReviewGateway)
            }
            Self::Failure(Failure::PasswordRequired | Failure::Rejected { code: -1 }) => {
                Some(Recovery::EnterPassword(SecretKind::Account))
            }
            Self::Failure(Failure::UsernameRequired | Failure::CertificateRequired)
            | Self::Certificate(_) => Some(Recovery::EditConnection),
            Self::CertificatePassword => Some(Recovery::EnterPassword(SecretKind::Certificate)),
            Self::Failure(_) => None,
        }
    }
}

impl Connections {
    pub fn new(store: ProfileStore, passwords: Passwords, socket: PathBuf) -> Self {
        let mut this = Self {
            store,
            passwords,
            socket,
            profiles: Vec::new(),
            store_error: None,
            availability: Availability::Unknown,
            status: Status::default(),
            activity: Vec::new(),
            attempt: None,
            last_tried: None,
            local_problem: None,
            question: None,
            notices: Vec::new(),
            _watch: None,
        };
        this.reload();
        this
    }

    /// Follows the service from now on.
    pub fn watch(&mut self, cx: &mut Context<Self>) {
        let updates = service::watch(self.socket.clone());
        self._watch = Some(cx.spawn(async move |this, cx| {
            while let Ok(update) = updates.recv().await {
                let applied = this.update(cx, |this, cx| {
                    this.apply(update, cx);
                    // The log arrives in one burst; draw it once.
                    while let Ok(update) = updates.try_recv() {
                        this.apply(update, cx);
                    }
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        }));
    }

    pub fn profiles(&self) -> &[Profile] {
        &self.profiles
    }

    pub fn profile(&self, id: Uuid) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.id == id)
    }

    pub fn store_error(&self) -> Option<&SharedString> {
        self.store_error.as_ref()
    }

    pub fn availability(&self) -> Availability {
        self.availability
    }

    pub fn activity(&self) -> &[Activity] {
        &self.activity
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// What is happening with one connection, in words.
    pub fn phase_label(&self, id: Uuid) -> &'static str {
        let is_preparing = self.attempt.as_ref().is_some_and(|attempt| {
            attempt.profile == id && matches!(attempt.stage, Stage::Preparing { .. })
        });
        // The desktop may be asking the user to unlock the store.
        if is_preparing && self.profile(id).is_some_and(|it| it.has_saved_passwords) {
            "Reading saved password…"
        } else {
            self.phase(id).label()
        }
    }

    /// What is happening with one connection.
    pub fn phase(&self, id: Uuid) -> Phase {
        match &self.attempt {
            Some(Attempt {
                profile,
                stage: Stage::Preparing { .. },
                ..
            }) if *profile == id => Phase::Contacting,
            _ if self.is_current(id) => self.status.phase,
            _ => Phase::Disconnected,
        }
    }

    /// The live connection of a profile.
    pub fn connection(&self, id: Uuid) -> Option<&Connection> {
        self.status
            .connection
            .as_ref()
            .filter(|connection| connection.profile == id && self.status.phase.is_active())
    }

    /// The connection in use, whichever it is.
    pub fn active(&self) -> Option<&Connection> {
        self.status
            .connection
            .as_ref()
            .filter(|_| self.status.phase.is_active())
    }

    pub fn last_tried(&self) -> Option<Uuid> {
        self.last_tried
    }

    pub fn problem(&self, id: Uuid) -> Option<Problem> {
        // A dialog is already asking about it.
        let is_asked = self
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.profile == id && matches!(attempt.stage, Stage::Asking));
        if is_asked || self.phase(id).is_active() {
            return None;
        }
        if let Some((profile, problem)) = &self.local_problem
            && *profile == id
        {
            return Some(problem.clone());
        }
        let failure = self
            .status
            .failure
            .clone()
            .filter(|_| self.is_current(id))?;
        Some(Problem::Failure(failure))
    }

    fn is_current(&self, id: Uuid) -> bool {
        let connection = self.status.connection.as_ref();
        connection.is_some_and(|connection| connection.profile == id)
    }

    /// The question waiting for a window to ask it. Taking it is a promise to
    /// answer or to call [`Self::cancel`].
    pub fn take_question(&mut self) -> Option<Question> {
        self.question.take()
    }

    pub fn has_question(&self) -> bool {
        self.question.is_some()
    }

    pub fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    // Connecting

    pub fn connect(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let entered = self.entered(id);
        self.begin(id, entered, cx);
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.attempt = None;
        self.question = None;
        if self.status.phase.is_active() {
            self.send(Request::Disconnect, cx);
        }
        cx.notify();
    }

    /// Continues with a password the user typed.
    pub fn enter_password(
        &mut self,
        id: Uuid,
        kind: SecretKind,
        secret: Secret,
        remember: bool,
        cx: &mut Context<Self>,
    ) {
        let mut entered = self.entered(id);
        entered.insert(EnteredPassword {
            kind,
            secret,
            remember,
        });
        self.begin(id, entered, cx);
    }

    /// Accepts a gateway certificate and continues.
    pub fn trust(
        &mut self,
        id: Uuid,
        fingerprint: Fingerprint,
        cx: &mut Context<Self>,
    ) -> Result<(), StoreError> {
        let entered = self.entered(id);
        self.change_one(id, |profile| profile.fingerprint = Some(fingerprint))?;
        self.begin(id, entered, cx);
        Ok(())
    }

    /// Gives up on an attempt after its question was dismissed.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.attempt = None;
        cx.notify();
    }

    /// Gives up on an attempt whose question went away with its window.
    pub fn window_closed(&mut self, cx: &mut Context<Self>) {
        let is_asking = self
            .attempt
            .as_ref()
            .is_some_and(|attempt| matches!(attempt.stage, Stage::Asking));
        if is_asking && self.question.is_none() {
            self.cancel(cx);
        }
    }

    /// Asks the question that belongs to a problem again.
    pub fn review(&mut self, id: Uuid, cx: &mut Context<Self>) {
        let question = match self.problem(id) {
            Some(Problem::Failure(Failure::UntrustedGateway { certificate })) => Question::Trust {
                profile: id,
                certificate,
                changed: false,
            },
            Some(Problem::Failure(Failure::GatewayChanged { certificate })) => Question::Trust {
                profile: id,
                certificate,
                changed: true,
            },
            Some(problem) => {
                let Some(Recovery::EnterPassword(kind)) = problem.recovery() else {
                    return;
                };
                Question::Password {
                    profile: id,
                    kind,
                    retry: matches!(problem, Problem::Failure(Failure::Rejected { .. })),
                }
            }
            None => return,
        };
        let entered = self.entered(id);
        self.ask(id, entered, question);
        cx.notify();
    }

    fn entered(&mut self, id: Uuid) -> Entered {
        self.attempt
            .take()
            .filter(|attempt| attempt.profile == id)
            .map(|attempt| attempt.entered)
            .unwrap_or_default()
    }

    fn ask(&mut self, profile: Uuid, entered: Entered, question: Question) {
        self.attempt = Some(Attempt {
            profile,
            entered,
            stage: Stage::Asking,
        });
        self.question = Some(question);
    }

    fn begin(&mut self, id: Uuid, entered: Entered, cx: &mut Context<Self>) {
        let Some(profile) = self.profile(id).cloned() else {
            return;
        };
        self.last_tried = Some(id);
        self.local_problem = None;
        self.question = None;
        let prepared =
            cx.background_spawn(prepare(profile, self.passwords.clone(), entered.clone()));
        let task = cx.spawn(async move |this, cx| {
            let prepared = prepared.await;
            let _ = this.update(cx, |this, cx| this.prepared(id, prepared, cx));
        });
        self.attempt = Some(Attempt {
            profile: id,
            entered,
            stage: Stage::Preparing { _task: task },
        });
        cx.notify();
    }

    fn prepared(
        &mut self,
        id: Uuid,
        prepared: Result<ConnectRequest, IdentityError>,
        cx: &mut Context<Self>,
    ) {
        match prepared {
            Ok(request) => {
                // Before sending: the outcome can arrive right after.
                if let Some(attempt) = &mut self.attempt {
                    attempt.stage = Stage::Sent;
                }
                self.send(Request::Connect(Box::new(request)), cx);
            }
            Err(IdentityError::Open) => {
                let entered = self.entered(id);
                let retry = entered.get(SecretKind::Certificate).is_some();
                self.local_problem = Some((id, Problem::CertificatePassword));
                let kind = SecretKind::Certificate;
                self.ask(
                    id,
                    entered,
                    Question::Password {
                        profile: id,
                        kind,
                        retry,
                    },
                );
            }
            Err(error) => {
                self.attempt = None;
                self.notice_failure(id, error.to_string());
                self.local_problem = Some((id, Problem::Certificate(error.to_string().into())));
            }
        }
        cx.notify();
    }

    fn send(&mut self, request: Request, cx: &mut Context<Self>) {
        let socket = self.socket.clone();
        let sent = cx.background_spawn(async move { service::send(&socket, &request) });
        cx.spawn(async move |this, cx| {
            if sent.await.is_err() {
                let _ = this.update(cx, |this, cx| {
                    if let Some(attempt) = this.attempt.take() {
                        let reason = "The univpn-rs service isn’t running.".to_owned();
                        this.notice_failure(attempt.profile, reason);
                    }
                    this.availability = Availability::Stopped;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn notice_failure(&mut self, id: Uuid, reason: String) {
        if let Some(profile) = self.profile(id) {
            let name = profile.name.clone();
            self.notices.push(Notice::NotConnected { name, reason });
        }
    }

    pub fn start_service(&mut self, cx: &mut Context<Self>) {
        let started = cx.background_spawn(async { service::start() });
        cx.spawn(async move |this, cx| {
            if let Err(reason) = started.await {
                let _ = this.update(cx, |this, cx| {
                    this.notices.push(Notice::ServiceNotStarted(reason));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // What the service reports

    pub fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Availability(availability) => {
                self.availability = availability;
                if availability == Availability::Online {
                    // The service sends its whole log again.
                    self.activity.clear();
                } else {
                    // Whatever it was doing ended with it.
                    self.attempt = None;
                    self.status = Status::default();
                }
            }
            Update::Event(Event::Activity(entry)) => {
                if self.activity.len() == ACTIVITY_LIMIT {
                    self.activity.remove(0);
                }
                self.activity.push(entry);
            }
            Update::Event(Event::Status(status)) => self.apply_status(*status, cx),
        }
    }

    fn apply_status(&mut self, status: Status, cx: &mut Context<Self>) {
        let previous = std::mem::replace(&mut self.status, status);
        let was_up = matches!(previous.phase, Phase::Connected | Phase::Reconnecting);
        let is_over = self.status.phase == Phase::Disconnected;
        if let (true, true, Some(failure), Some(connection)) = (
            was_up,
            is_over,
            &self.status.failure,
            &self.status.connection,
        ) {
            self.notices.push(Notice::Lost {
                name: connection.name.clone(),
                reason: failure.to_string(),
            });
        }

        let current = self.status.connection.as_ref().map(|it| it.profile);
        let Some(attempt) = self.attempt.take_if(|attempt| {
            matches!(attempt.stage, Stage::Sent) && Some(attempt.profile) == current
        }) else {
            return;
        };
        let id = attempt.profile;
        match (&self.status.phase, &self.status.failure) {
            (Phase::Connected, _) => self.save_passwords(attempt, cx),
            (Phase::Disconnected, Some(Failure::UntrustedGateway { certificate })) => {
                let question = Question::Trust {
                    profile: id,
                    certificate: certificate.clone(),
                    changed: false,
                };
                self.ask(id, attempt.entered, question);
            }
            (Phase::Disconnected, Some(Failure::PasswordRequired)) => {
                let question = Question::Password {
                    profile: id,
                    kind: SecretKind::Account,
                    retry: false,
                };
                self.ask(id, attempt.entered, question);
            }
            (Phase::Disconnected, Some(failure @ Failure::Rejected { .. })) => {
                let reason = failure.to_string();
                self.notice_failure(id, reason);
                // The certificate did open, so don't ask for its password
                // again when only the account's was wrong.
                let mut entered = attempt.entered;
                entered.0.retain(|it| it.kind == SecretKind::Certificate);
                self.attempt = Some(Attempt {
                    entered,
                    stage: Stage::Rejected,
                    ..attempt
                });
            }
            // Everything else is shown in place, with a way to recover.
            (Phase::Disconnected, Some(failure)) => {
                let reason = failure.to_string();
                self.notice_failure(id, reason);
            }
            _ => self.attempt = Some(attempt),
        }
    }

    fn save_passwords(&mut self, attempt: Attempt, cx: &mut Context<Self>) {
        let mut entered = attempt.entered.0;
        let Some(profile) = self.profile(attempt.profile).cloned() else {
            return;
        };
        if !profile.has_saved_passwords {
            entered.retain(|password| password.remember);
        }
        if entered.is_empty() {
            return;
        }
        let id = profile.id;
        let remembers = entered.iter().any(|password| password.remember);
        let passwords = self.passwords.clone();
        let saved = cx.background_spawn(async move {
            for password in entered {
                // One typed for this time only also replaces an older one,
                // which can't have worked.
                let secret = if password.remember {
                    password.secret
                } else {
                    Secret::default()
                };
                let saved = passwords
                    .set(profile.id, password.kind, &profile.name, &secret)
                    .await;
                if password.remember {
                    saved?;
                }
            }
            Ok::<_, univpn_core::secrets::SecretsError>(())
        });
        cx.spawn(async move |this, cx| {
            let saved = saved.await.map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                let saved = saved.and_then(|()| match remembers {
                    true => this
                        .change_one(id, |profile| profile.has_saved_passwords = true)
                        .map_err(|error| error.to_string()),
                    false => Ok(()),
                });
                if let Err(reason) = saved {
                    this.notices.push(Notice::PasswordNotSaved(reason));
                }
                cx.notify();
            });
        })
        .detach();
    }

    // Saved connections

    /// Reads the file again; the command line may have changed it.
    pub fn reload(&mut self) {
        match self.store.load() {
            Ok(profiles) => {
                self.profiles = profiles;
                self.store_error = None;
            }
            Err(error) => self.store_error = Some(error.to_string().into()),
        }
    }

    fn change(&mut self, change: impl FnOnce(&mut Vec<Profile>)) -> Result<(), StoreError> {
        let mut profiles = self.store.load()?;
        change(&mut profiles);
        self.store.save(&profiles)?;
        self.profiles = profiles;
        self.store_error = None;
        Ok(())
    }

    fn change_one(
        &mut self,
        id: Uuid,
        change: impl FnOnce(&mut Profile),
    ) -> Result<(), StoreError> {
        self.change(|profiles| {
            if let Some(profile) = profiles.iter_mut().find(|profile| profile.id == id) {
                change(profile);
            }
        })
    }

    /// Adds a connection or replaces the one with the same id.
    pub fn save(&mut self, profile: Profile, cx: &mut Context<Self>) -> Result<(), StoreError> {
        if self
            .local_problem
            .as_ref()
            .is_some_and(|(id, _)| *id == profile.id)
        {
            self.local_problem = None;
        }
        self.change(
            |profiles| match profiles.iter_mut().find(|saved| saved.id == profile.id) {
                // A password can have been saved while the form was open.
                Some(saved) => {
                    *saved = Profile {
                        has_saved_passwords: saved.has_saved_passwords,
                        ..profile
                    }
                }
                None => profiles.push(profile),
            },
        )?;
        cx.notify();
        Ok(())
    }

    /// Deletes a connection and its passwords, ending it first if it is up.
    pub fn delete(&mut self, id: Uuid, cx: &mut Context<Self>) -> Result<(), StoreError> {
        let has_saved_passwords = self.profile(id).is_some_and(|it| it.has_saved_passwords);
        self.change(|profiles| profiles.retain(|profile| profile.id != id))?;
        if self.phase(id).is_active() {
            self.disconnect(cx);
        }
        if has_saved_passwords {
            let passwords = self.passwords.clone();
            let forgotten = cx.background_spawn(async move { passwords.forget(id).await });
            cx.spawn(async move |this, cx| {
                if let Err(error) = forgotten.await {
                    let _ = this.update(cx, |this, cx| {
                        this.notices
                            .push(Notice::PasswordNotDeleted(error.to_string()));
                        cx.notify();
                    });
                }
            })
            .detach();
        }
        cx.notify();
        Ok(())
    }

    /// Takes over the original client's connections and returns the new ones.
    pub fn import(&mut self, cx: &mut Context<Self>) -> Result<Vec<Uuid>, StoreError> {
        let mut imported = Vec::new();
        let found = import_legacy(&self.store);
        self.change(|profiles| {
            for profile in found {
                if profiles.iter().all(|saved| saved.name != profile.name) {
                    imported.push(profile.id);
                    profiles.push(profile);
                }
            }
        })?;
        cx.notify();
        Ok(imported)
    }
}

/// Collects everything a connection needs. Only a missing or wrong
/// certificate stops it; the gateway decides whether a password is needed.
async fn prepare(
    profile: Profile,
    passwords: Passwords,
    entered: Entered,
) -> Result<ConnectRequest, IdentityError> {
    let password = |kind| {
        let (entered, passwords) = (entered.get(kind).cloned(), &passwords);
        let (id, has_saved) = (profile.id, profile.has_saved_passwords);
        async move {
            match entered {
                Some(secret) => secret,
                None if !has_saved => Secret::default(),
                None => passwords.get(id, kind).await.unwrap_or_default(),
            }
        }
    };
    let identity = match &profile.certificate {
        Some(path) => {
            let password = password(SecretKind::Certificate).await;
            Some(Identity::load(path, &password)?.0)
        }
        None => None,
    };
    let account = password(SecretKind::Account).await;
    Ok(ConnectRequest::new(&profile, account, identity))
}
