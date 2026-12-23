//! What lives longer than a window: the connections, the tray icon and the
//! preferences.

use std::cell::Cell;

use async_channel::Receiver;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Global, KeyBinding, SystemNotification,
    TaskExt as _, WindowBounds, WindowOptions,
    component::{TitleBar, WindowExt as _, notification::Notification},
    px, size,
};
use univpn_core::{
    ipc::{Phase, Request, socket_path},
    profile::ProfileStore,
};

use crate::{
    connections::{Connections, Notice},
    launch::Instance,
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

pub struct Application {
    connections: Entity<Connections>,
    tray: Option<Tray>,
    window: Option<AnyWindowHandle>,
    is_opening: Cell<bool>,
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

    fn new(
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
        };
        this.update_tray(cx);
        this
    }

    fn handle_actions(this: &Entity<Self>, cx: &mut App) {
        let application = this.clone();
        cx.on_action(move |_: &Quit, cx| {
            application.update(cx, |this, cx| this.run(Command::Quit, cx));
        });
        cx.on_action(|_: &FollowSystemAppearance, cx| set_appearance(Appearance::System, cx));
        cx.on_action(|_: &UseLightAppearance, cx| set_appearance(Appearance::Light, cx));
        cx.on_action(|_: &UseDarkAppearance, cx| set_appearance(Appearance::Dark, cx));
        let application = this.downgrade();
        cx.on_window_closed(move |cx, _| {
            let _ = application.update(cx, |this, cx| {
                this.window = None;
                if this.tray.is_none() {
                    // The service keeps a connection up on its own.
                    cx.quit();
                }
            });
        })
        .detach();
    }

    fn run(&mut self, command: Command, cx: &mut Context<Self>) {
        match command {
            Command::Show => self.show(cx),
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

    /// Brings the window to the front, opening it first if necessary.
    fn show(&mut self, cx: &mut Context<Self>) {
        let activated = self.window.is_some_and(|window| {
            window
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        });
        if activated || self.is_opening.replace(true) {
            return;
        }
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(None, size(px(860.), px(600.)), cx)),
            window_min_size: Some(size(px(640.), px(440.))),
            app_id: Some("univpn".into()),
            ..TitleBar::window_options()
        };
        let connections = self.connections.clone();
        connections.update(cx, |connections, _| connections.reload());
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("UniVPN");
            cx.new(|cx| Workspace::new(connections, window, cx))
        });
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            this.update(cx, |this, _| {
                this.is_opening.set(false);
                this.window = opened.as_ref().ok().map(|(window, _)| *window);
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
        let is_active = self.window.is_some_and(|window| {
            window
                .update(cx, |_, window, _| window.is_window_active())
                .unwrap_or_default()
        });
        let (title, message) = match notice {
            // The window already shows this next to the connection.
            Notice::Lost { .. } | Notice::NotConnected { .. } if is_active => return,
            Notice::NotConnected { .. } if self.window.is_none() => return self.show(cx),
            Notice::NotConnected { name, reason } => (format!("“{name}” didn’t connect"), reason),
            Notice::Lost { name, reason } => (format!("“{name}” is disconnected"), reason),
            Notice::PasswordNotSaved(reason) => ("Couldn’t save the password".into(), reason),
            Notice::PasswordNotDeleted(reason) => {
                ("The saved password wasn’t deleted".into(), reason)
            }
            Notice::ServiceNotStarted(reason) => ("Couldn’t start the service".into(), reason),
        };
        if is_active && let Some(window) = self.window {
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

/// Applies an appearance to every window and remembers it.
fn set_appearance(appearance: Appearance, cx: &mut App) {
    let preferences = Preferences { appearance };
    cx.set_global(preferences);
    appearance.apply(None, cx);
    cx.refresh_windows();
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
