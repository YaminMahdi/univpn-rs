//! What lives longer than a window: the connections, the tray icon and the
//! preferences.

use std::{
    cell::Cell,
    time::{Duration, Instant},
};

use async_channel::Receiver;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Global, KeyBinding, SystemNotification,
    Task, TaskExt as _,
    component::{WindowExt as _, notification::Notification},
    point, px,
};
use univpn_core::{
    ipc::{Phase, Request, socket_path},
    profile::ProfileStore,
};

use crate::{
    connections::{Connections, Notice},
    launch::Instance,
    panel::{self, Shape},
    passwords::Passwords,
    preferences::{self, Appearance, Preferences},
    service,
    tray::{Command, Tray, TrayState},
    workspace::{self, Workspace},
};

gpui_kit::actions!(
    univpn,
    [
        Quit,
        CloseWindow,
        FollowSystemAppearance,
        UseLightAppearance,
        UseDarkAppearance,
        ToggleStartAtLogin,
    ]
);

impl Global for Preferences {}

/// Clicking the tray icon can take the focus from the panel and so close it
/// before the click itself arrives. That click must not open it again.
pub const SAME_CLICK: Duration = Duration::from_millis(300);

type OpenWindow = (AnyWindowHandle, Entity<Workspace>);

pub struct Application {
    connections: Entity<Connections>,
    tray: Option<Tray>,
    window: Option<OpenWindow>,
    is_opening: Cell<bool>,
    closed: Option<Instant>,
}

/// Keeps the application alive while it has no window.
struct Running {
    _application: Entity<Application>,
}

impl Global for Running {}

impl Application {
    pub fn start(store: ProfileStore, instance: Instance, in_background: bool, cx: &mut App) {
        let preferences = Preferences::load();
        preferences.appearance.apply(None, cx);
        cx.set_global(preferences);
        bind_keys(cx);

        let (sender, commands) = async_channel::unbounded();
        instance.listen(sender.clone(), Command::Show);
        let tray = Tray::new(sender);
        let connections = cx.new(|cx| {
            let mut connections = Connections::new(store, Passwords::System, socket_path());
            connections.watch(cx);
            connections
        });
        let has_tray = tray.is_some();
        let this = cx.new(|cx| Self::new(connections, tray, commands, cx));
        Self::handle_actions(&this, cx);
        // Without a tray nothing could bring the window back.
        if !in_background || !has_tray {
            this.update(cx, |this, cx| this.show(cx));
        }
        cx.set_global(Running { _application: this });
    }

    pub fn new(
        connections: Entity<Connections>,
        tray: Option<Tray>,
        commands: Receiver<Command>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&connections, |this, _, cx| this.connections_changed(cx))
            .detach();
        cx.spawn(async move |this, cx| {
            while let Ok(command) = commands.recv().await {
                if this.update(cx, |this, cx| this.run(command, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut this = Self {
            connections,
            tray,
            window: None,
            is_opening: Cell::new(false),
            closed: None,
        };
        this.update_tray(cx);
        this
    }

    pub fn handle_actions(this: &Entity<Self>, cx: &mut App) {
        let application = this.clone();
        cx.on_action(move |_: &Quit, cx| {
            application.update(cx, |this, cx| this.run(Command::Quit, cx));
        });
        cx.on_action(|_: &FollowSystemAppearance, cx| set_appearance(Appearance::System, cx));
        cx.on_action(|_: &UseLightAppearance, cx| set_appearance(Appearance::Light, cx));
        cx.on_action(|_: &UseDarkAppearance, cx| set_appearance(Appearance::Dark, cx));
        let application = this.downgrade();
        cx.on_window_closed(move |cx, _| {
            let application = application.clone();
            // The application itself can be what closes the window.
            cx.defer(move |cx| {
                let _ = application.update(cx, |this, cx| this.window_closed(cx));
            });
        })
        .detach();
    }

    fn window_closed(&mut self, cx: &mut Context<Self>) {
        self.window = None;
        self.closed = Some(Instant::now());
        self.connections.update(cx, |it, cx| it.window_closed(cx));
        if self.tray.is_none() {
            // The service keeps a connection up on its own.
            cx.quit();
        }
    }

    pub fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        match command {
            Command::Show => self.show(cx),
            Command::Toggle(icon) => self.toggle(icon, cx),
            Command::Connect(id) => {
                // It may ask something, which a hidden window would keep.
                if self.window.is_some() {
                    self.show(cx);
                }
                self.connections.update(cx, |it, cx| it.connect(id, cx));
            }
            Command::Disconnect => self.connections.update(cx, |it, cx| it.disconnect(cx)),
            Command::Quit => self.quit(cx),
        }
    }

    /// Ends the connection, if there is one, and then the application.
    fn quit(&mut self, cx: &mut Context<Self>) {
        let is_active = self.connections.read(cx).active().is_some();
        let tray = self.tray.take();
        let finished = cx.background_spawn(async move {
            if is_active {
                // If the service is gone, so is its connection.
                let _ = service::send(&socket_path(), &Request::Disconnect);
            }
            if let Some(tray) = tray {
                tray.remove();
            }
        });
        cx.spawn(async move |_, cx| {
            finished.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Opens the panel next to the clicked tray icon, or closes it.
    fn toggle(&mut self, icon: [i32; 2], cx: &mut Context<Self>) {
        // Trays that don't know the place send zeros.
        if icon != [0, 0] {
            change_preferences(|preferences| preferences.tray_icon = Some(icon), cx);
        }
        if let Some((window, workspace)) = &self.window {
            let (window, workspace) = (*window, workspace.clone());
            let _ = window.update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| workspace.tray_clicked(window, cx));
            });
        } else if self.closed.is_none_or(|at| at.elapsed() > SAME_CLICK) {
            self.show(cx);
        }
    }

    /// Brings the window to the front, opening it first if necessary.
    fn show(&mut self, cx: &mut Context<Self>) {
        let activated = self.window.as_ref().is_some_and(|(window, _)| {
            window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        });
        if activated || self.is_opening.replace(true) {
            return;
        }
        self.connections
            .update(cx, |connections, _| connections.reload());
        let connections = self.connections.clone();
        cx.spawn(async move |this, cx| {
            let mut opened = Err(anyhow::anyhow!("no window could be opened"));
            for shape in [Shape::Panel, Shape::Window] {
                let opening = cx.update(|cx| open(shape, connections.clone(), cx));
                if let Some(opening) = opening {
                    opened = opening.await;
                }
                if opened.is_ok() {
                    break;
                }
            }
            this.update(cx, |this, _| {
                this.is_opening.set(false);
                this.window = opened.as_ref().ok().cloned();
            })?;
            opened.map(drop)
        })
        .detach_and_log_err(cx);
    }

    fn connections_changed(&mut self, cx: &mut Context<Self>) {
        self.update_tray(cx);
        if self.connections.read(cx).has_question() && self.window.is_none() {
            // The window asks it once it is open.
            self.show(cx);
        }
        for notice in self.connections.update(cx, |it, _| it.take_notices()) {
            self.announce(notice, cx);
        }
    }

    fn announce(&mut self, notice: Notice, cx: &mut Context<Self>) {
        let window = self.window.as_ref().map(|(window, _)| *window);
        let is_active = window.is_some_and(|window| {
            window
                .update(cx, |_, window, _| window.is_window_active())
                .unwrap_or_default()
        });
        let (title, message) = match notice {
            // The window already shows this next to the connection.
            Notice::Lost { .. } | Notice::NotConnected { .. } if is_active => return,
            Notice::NotConnected { .. } if window.is_none() => return self.show(cx),
            Notice::NotConnected { name, reason } => (format!("“{name}” didn’t connect"), reason),
            Notice::Lost { name, reason } => (format!("“{name}” is disconnected"), reason),
            Notice::PasswordNotSaved(reason) => ("Couldn’t save the password".into(), reason),
            Notice::PasswordNotDeleted(reason) => {
                ("The saved password wasn’t deleted".into(), reason)
            }
            Notice::ServiceNotStarted(reason) => ("Couldn’t start the service".into(), reason),
        };
        if is_active && let Some(window) = window {
            let _ = window.update(cx, |_, window, cx| {
                window.push_notification(Notification::error(message).title(title), cx);
            });
        } else {
            cx.show_system_notification(SystemNotification {
                tag: "connection".into(),
                title: title.into(),
                body: message.into(),
                actions: Vec::new(),
            });
        }
    }

    fn update_tray(&mut self, cx: &mut Context<Self>) {
        let Some(tray) = &mut self.tray else {
            return;
        };
        let connections = self.connections.read(cx);
        let active = connections.active();
        tray.show(TrayState {
            phase: active.map_or(Phase::Disconnected, |_| connections.status().phase),
            active: active.map(|connection| connection.name.clone()),
            connections: connections
                .profiles()
                .iter()
                .map(|profile| (profile.id, profile.name.clone()))
                .collect(),
        });
    }
}

/// Starts opening a window, unless the display server can't show it anyway.
fn open(
    shape: Shape,
    connections: Entity<Connections>,
    cx: &mut App,
) -> Option<Task<anyhow::Result<OpenWindow>>> {
    if shape == Shape::Panel && !panel::may_attach(cx) {
        return None;
    }
    let [x, y] = cx.global::<Preferences>().tray_icon.unwrap_or_default();
    let icon = (x != 0 || y != 0).then(|| point(px(x as f32), px(y as f32)));
    Some(gpui_kit::open_window(
        shape.options(icon, cx),
        cx,
        move |window, cx| {
            window.set_window_title(crate::APP_TITLE);
            cx.new(|cx| Workspace::new(connections, shape, window, cx))
        },
    ))
}

/// Applies an appearance to every window and remembers it.
fn set_appearance(appearance: Appearance, cx: &mut App) {
    change_preferences(|preferences| preferences.appearance = appearance, cx);
    appearance.apply(None, cx);
    cx.refresh_windows();
}

fn change_preferences(change: impl FnOnce(&mut Preferences), cx: &mut App) {
    let old = *cx.global::<Preferences>();
    let mut preferences = old;
    change(&mut preferences);
    if preferences == old {
        return;
    }
    cx.set_global(preferences);
    if let Err(error) = preferences.save() {
        eprintln!("Couldn’t save the preferences: {error}");
    }
}

/// Starts or stops the application with the session.
pub fn toggle_start_at_login() -> std::io::Result<()> {
    preferences::set_starts_at_login(!preferences::starts_at_login())
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-q", Quit, None),
        KeyBinding::new("ctrl-w", CloseWindow, None),
    ]);
    workspace::bind_keys(cx);
}
