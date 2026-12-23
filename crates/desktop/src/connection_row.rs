use std::time::Duration;

use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, FocusHandle, IntoElement, KeyBinding,
    ParentElement, Rems, Render, SharedString, TestSupportExt as _, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::DropdownMenu as _,
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::*,
};
use univpn_core::{
    ipc::{ActiveNetwork, Connection, Phase},
    profile::Profile,
};
use uuid::Uuid;

use crate::{
    connections::{Connections, Recovery},
    details::details,
    format,
    notice::Notice,
    prompts,
    service::Availability,
};

gpui_kit::actions!(univpn, [EditConnection, DeleteConnection, ToggleConnection]);

const CONTEXT: &str = "Connection";
/// Networks shown before the list is folded.
const FOLDED_NETWORKS: usize = 3;
const LABEL_WIDTH: Rems = Rems(6.);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-e", EditConnection, Some(CONTEXT)),
        KeyBinding::new("ctrl-enter", ToggleConnection, Some(CONTEXT)),
    ]);
}

/// The user wants to change this connection.
pub struct EditRequested(pub Uuid);

/// One connection in the list: its state, the commands for it, and what it is
/// doing while it is up.
pub struct ConnectionRow {
    connections: Entity<Connections>,
    profile: Uuid,
    /// Where commands from the row's menu arrive.
    focus: FocusHandle,
    toggle_focus: FocusHandle,
    shows_all_networks: bool,
}

impl EventEmitter<EditRequested> for ConnectionRow {}

impl ConnectionRow {
    pub fn new(connections: Entity<Connections>, profile: Uuid, cx: &mut Context<Self>) -> Self {
        cx.observe(&connections, |_, _, cx| cx.notify()).detach();
        cx.spawn(async move |this, cx| {
            // Keeps the time connected up to date; ends with the row.
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let ticked = this.update(cx, |this, cx| {
                    if this.connections.read(cx).phase(this.profile) == Phase::Connected {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            connections,
            profile,
            focus: cx.focus_handle(),
            toggle_focus: cx.focus_handle(),
            shows_all_networks: false,
        }
    }

    pub fn profile(&self) -> Uuid {
        self.profile
    }

    /// The control that starts with the focus, so Enter connects.
    pub fn toggle_focus(&self) -> &FocusHandle {
        &self.toggle_focus
    }

    // Commands

    fn edit(&mut self, _: &EditConnection, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(EditRequested(self.profile));
    }

    fn delete(&mut self, _: &DeleteConnection, window: &mut Window, cx: &mut Context<Self>) {
        prompts::confirm_delete(self.profile, &self.connections, window, cx);
    }

    fn toggle(&mut self, _: &ToggleConnection, _: &mut Window, cx: &mut Context<Self>) {
        let id = self.profile;
        self.connections
            .update(cx, |connections, cx| match connections.phase(id) {
                Phase::Disconnected if connections.availability() != Availability::Online => {}
                Phase::Disconnected => connections.connect(id, cx),
                Phase::Disconnecting => {}
                _ => connections.disconnect(cx),
            });
    }

    // Presentation

    fn render_summary(&self, profile: &Profile, cx: &Context<Self>) -> impl IntoElement + use<> {
        let phase = self.connections.read(cx).phase(self.profile);
        h_flex()
            .gap_2()
            .child(render_icon(phase, cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .truncate()
                            .child(SharedString::from(profile.name.clone())),
                    )
                    .child(self.render_state(profile, phase, cx)),
            )
            .child(self.render_toggle(phase, cx))
            .child(self.render_menu(profile))
    }

    /// The line under the name: what is happening, or else where it leads.
    fn render_state(
        &self,
        profile: &Profile,
        phase: Phase,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let connections = self.connections.read(cx);
        let label = connections.phase_label(self.profile);
        let network = connections
            .connection(self.profile)
            .and_then(|connection| connection.network.as_ref());
        let text: SharedString = match (phase, network) {
            (Phase::Disconnected, _) => profile.address().into(),
            (Phase::Connected, Some(network)) => {
                let elapsed = format::now().saturating_sub(network.since);
                format!("{label} · {}", format::duration(elapsed)).into()
            }
            _ => label.into(),
        };
        div()
            .id("connection-state")
            .role(gpui_kit::Role::Status)
            .aria_label(label)
            .test_support()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .truncate()
            .child(text)
    }

    fn render_toggle(&self, phase: Phase, cx: &Context<Self>) -> impl IntoElement + use<> {
        let connections = self.connections.read(cx);
        let is_online = connections.availability() == Availability::Online;
        // There is only one tunnel.
        let ends = connections
            .active()
            .filter(|active| active.profile != self.profile && phase == Phase::Disconnected)
            .map(|active| format!("Ends “{}”", active.name));
        Button::new("toggle-connection")
            .outline()
            .small()
            .track_focus(&self.toggle_focus)
            .when_some(ends, |button, ends| button.tooltip(ends))
            .map(|button| match phase {
                Phase::Disconnected => button.label("Connect").disabled(!is_online),
                Phase::Connected => button.label("Disconnect"),
                Phase::Disconnecting => button.label("Disconnect").disabled(true),
                _ => button.label("Cancel"),
            })
            .on_click(cx.listener(|this, _, window, cx| {
                // Shortcuts then mean the connection that was just clicked.
                this.toggle_focus.focus(window, cx);
                this.toggle(&ToggleConnection, window, cx);
            }))
    }

    fn render_menu(&self, profile: &Profile) -> impl IntoElement + use<> {
        let (label, focus) = (format!("Actions for {}", profile.name), self.focus.clone());
        Button::new("connection-menu")
            .ghost()
            .small()
            .icon(IconName::EllipsisVertical)
            .accessibility_label(label)
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                menu.action_context(focus.clone())
                    .accessibility_label("Connection actions")
                    .menu("Edit…", Box::new(EditConnection))
                    .separator()
                    .menu("Delete…", Box::new(DeleteConnection))
            })
    }

    fn render_problem(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let problem = self.connections.read(cx).problem(self.profile)?;
        let notice = Notice::error("connection-problem", problem.message());
        let button = |label: &'static str| Button::new("recover").outline().xsmall().label(label);
        Some(match problem.recovery() {
            None => notice,
            Some(Recovery::EditConnection) => notice.action(button("Edit connection…").on_click(
                cx.listener(|this, _, window, cx| {
                    this.edit(&EditConnection, window, cx);
                }),
            )),
            Some(recovery) => {
                let label = match recovery {
                    Recovery::ReviewGateway => "Review certificate…",
                    _ => "Enter password…",
                };
                notice.action(button(label).on_click(cx.listener(|this, _, _, cx| {
                    let id = this.profile;
                    this.connections.update(cx, |it, cx| it.review(id, cx));
                })))
            }
        })
    }

    fn render_session(
        &self,
        connection: &Connection,
        network: &ActiveNetwork,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let name_servers = match network.dns.as_slice() {
            [] => "Unchanged".to_owned(),
            servers => join(servers),
        };
        let traffic = format!(
            "{} received, {} sent",
            format::bytes(connection.traffic.received),
            format::bytes(connection.traffic.sent),
        );
        details(
            LABEL_WIDTH,
            [
                ("Address", network.address.to_string().into_any_element()),
                ("Networks", self.render_networks(network, cx)),
                ("Name servers", name_servers.into_any_element()),
                ("Traffic", traffic.into_any_element()),
            ],
            cx,
        )
    }

    fn render_networks(&self, network: &ActiveNetwork, cx: &Context<Self>) -> AnyElement {
        let Some(routes) = &network.routes else {
            return div().child("All traffic").into_any_element();
        };
        let is_long = routes.len() > FOLDED_NETWORKS + 1;
        let shown = if is_long && !self.shows_all_networks {
            &routes[..FOLDED_NETWORKS]
        } else {
            routes
        };
        v_flex()
            .items_start()
            .gap_1()
            .child(div().w_full().child(join(shown)))
            .when(is_long, |this| {
                let label = if self.shows_all_networks {
                    "Show fewer".to_owned()
                } else {
                    format!("Show all {}", routes.len())
                };
                this.child(
                    Button::new("show-networks")
                        .outline()
                        .xsmall()
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shows_all_networks = !this.shows_all_networks;
                            cx.notify();
                        })),
                )
            })
            .into_any_element()
    }
}

fn render_icon(phase: Phase, cx: &App) -> impl IntoElement + use<> {
    let (icon, color) = match phase {
        Phase::Connected => (IconName::ShieldCheck, cx.theme().success),
        _ => (IconName::Shield, cx.theme().muted_foreground),
    };
    let is_changing = !matches!(phase, Phase::Connected | Phase::Disconnected);
    h_flex()
        .size_8()
        .flex_shrink_0()
        .justify_center()
        .rounded_full()
        .bg(color.opacity(0.12))
        .child(if is_changing {
            Spinner::new().small().color(color).into_any_element()
        } else {
            Icon::new(icon)
                .size_4()
                .text_color(color)
                .into_any_element()
        })
}

fn join(items: &[impl ToString]) -> String {
    let items: Vec<_> = items.iter().map(ToString::to_string).collect();
    items.join(", ")
}

impl Render for ConnectionRow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connections = self.connections.read(cx);
        let Some(profile) = connections.profile(self.profile) else {
            return div().into_any_element();
        };
        let session = connections.connection(self.profile).and_then(|connection| {
            let network = connection.network.as_ref()?;
            // In line with the name above.
            Some(
                div()
                    .pl_10()
                    .child(self.render_session(connection, network, cx)),
            )
        });
        v_flex()
            .id(self.profile)
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::edit))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::toggle))
            .gap_2()
            .p_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(self.render_summary(profile, cx))
            .children(self.render_problem(cx))
            .children(session)
            .into_any_element()
    }
}
