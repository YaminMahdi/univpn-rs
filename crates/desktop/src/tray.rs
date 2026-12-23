//! The icon in the system tray. It runs on its own thread and only passes
//! commands on; the application tells it what to show.

use async_channel::Sender;
use ksni::{
    MenuItem, ToolTip,
    blocking::{Handle, TrayMethods as _},
    menu::StandardItem,
};
use univpn_core::ipc::Phase;
use uuid::Uuid;

/// What people can ask for without a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Show,
    /// The icon was clicked, at this place on the desktop.
    Toggle([i32; 2]),
    Connect(Uuid),
    Disconnect,
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub phase: Phase,
    /// The connection in use.
    pub active: Option<String>,
    /// Every saved connection.
    pub connections: Vec<(Uuid, String)>,
}

pub struct Tray {
    handle: Handle<Item>,
    shown: TrayState,
}

struct Item {
    state: TrayState,
    commands: Sender<Command>,
}

impl Tray {
    /// Returns `None` where the desktop has no tray.
    pub fn new(commands: Sender<Command>) -> Option<Self> {
        let shown = TrayState::default();
        let item = Item {
            state: shown.clone(),
            commands,
        };
        let handle = item.spawn().ok()?;
        Some(Self { handle, shown })
    }

    pub fn show(&mut self, state: TrayState) {
        if self.shown != state {
            self.shown = state.clone();
            self.handle.update(|item| item.state = state);
        }
    }

    pub fn remove(self) {
        self.handle.shutdown().wait();
    }
}

impl Item {
    fn send(&self, command: Command) {
        let _ = self.commands.try_send(command);
    }

    fn summary(&self) -> String {
        match &self.state.active {
            Some(name) => format!("{name}: {}", self.state.phase.label()),
            None => self.state.phase.label().to_owned(),
        }
    }

    fn command(label: impl Into<String>, command: Command) -> MenuItem<Self> {
        StandardItem {
            // The underscore marks an access key in tray menus.
            label: label.into().replace('_', "__"),
            activate: Box::new(move |item: &mut Self| item.send(command)),
            ..StandardItem::default()
        }
        .into()
    }
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        "univpn".into()
    }

    fn title(&self) -> String {
        crate::APP_TITLE.into()
    }

    fn icon_name(&self) -> String {
        match self.state.phase {
            Phase::Connected => "univpn-rs-connected-symbolic",
            Phase::Disconnected => "univpn-rs-disconnected-symbolic",
            _ => "univpn-rs-connecting-symbolic",
        }
        .into()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: crate::APP_TITLE.into(),
            description: self.summary(),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, x: i32, y: i32) {
        self.send(Command::Toggle([x, y]));
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let is_active = self.state.active.is_some();
        let mut menu = vec![
            StandardItem {
                label: self.summary().replace('_', "__"),
                enabled: false,
                ..StandardItem::default()
            }
            .into(),
        ];
        if is_active {
            menu.push(Self::command("Disconnect", Command::Disconnect));
        } else {
            menu.extend(self.state.connections.iter().map(|(id, name)| {
                Self::command(format!("Connect to {name}"), Command::Connect(*id))
            }));
        }
        menu.push(MenuItem::Separator);
        menu.push(Self::command("Open univpn-rs", Command::Show));
        let quit = if is_active {
            "Disconnect and quit"
        } else {
            "Quit"
        };
        menu.push(Self::command(quit, Command::Quit));
        menu
    }
}
