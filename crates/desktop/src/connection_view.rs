use std::time::Duration;

use gpui_kit::{
    App, Context, Entity, FocusHandle, IntoElement, ParentElement, Rems, Render, SharedString,
    TestSupportExt as _, Window,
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
    rems,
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
    service::Availability,
    workspace::{DeleteConnection, EditConnection, ToggleConnection},
};

/// Networks shown before the list is folded.
const FOLDED_NETWORKS: usize = 6;
const LABEL_WIDTH: Rems = Rems(9.);

/// One connection: its state, the command to change it, and its details.
pub struct ConnectionView {
    connections: Entity<Connections>,
    profile: Uuid,
    toggle_focus: FocusHandle,
    shows_all_networks: bool,
}

impl ConnectionView {
    pub fn new(connections: Entity<Connections>, profile: Uuid, cx: &mut Context<Self>) -> Self {
        cx.observe(&connections, |_, _, cx| cx.notify()).detach();
        cx.spawn(async move |this, cx| {
            // Keeps the time connected up to date; ends with the view.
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

    fn render_header(profile: &Profile, cx: &Context<Self>) -> impl IntoElement + use<> {
        h_flex()
            .items_start()
            .gap_3()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_semibold()
                            .truncate()
                            .child(SharedString::from(profile.name.clone())),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(SharedString::from(profile.address())),
                    ),
            )
            .child(
                Button::new("connection-menu")
                    .ghost()
                    .icon(IconName::Ellipsis)
                    .accessibility_label("Connection actions")
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, |menu, _, _| {
                        menu.accessibility_label("Connection actions")
                            .menu("Edit…", Box::new(EditConnection))
                            .separator()
                            .menu("Delete…", Box::new(DeleteConnection))
                    }),
            )
    }

    fn render_state(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let connections = self.connections.read(cx);
        let phase = connections.phase(self.profile);
        let label = connections.phase_label(self.profile);
        let network = connections
            .connection(self.profile)
            .and_then(|connection| connection.network.as_ref());
        let other = connections
            .active()
            .filter(|active| active.profile != self.profile && phase == Phase::Disconnected);

        let detail: Option<SharedString> = match (network, other) {
            (Some(network), _) if phase == Phase::Connected => {
                let elapsed = format::now().saturating_sub(network.since);
                Some(format!("for {}", format::duration(elapsed)).into())
            }
            (_, Some(other)) => Some(format!("Connecting ends “{}”", other.name).into()),
            _ => None,
        };
        let (icon, color) = match phase {
            Phase::Connected => (IconName::ShieldCheck, cx.theme().success),
            _ => (IconName::Shield, cx.theme().muted_foreground),
        };
        let is_busy = !matches!(phase, Phase::Connected | Phase::Disconnected);

        h_flex()
            .gap_4()
            .p_4()
            // As tall without a second line, so nothing below moves.
            .min_h(rems(5.25))
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .size_10()
                    .flex_shrink_0()
                    .justify_center()
                    .rounded_full()
                    .bg(color.opacity(0.12))
                    .child(if is_busy {
                        Spinner::new().color(color).into_any_element()
                    } else {
                        Icon::new(icon)
                            .size_5()
                            .text_color(color)
                            .into_any_element()
                    }),
            )
            .child(
                v_flex()
                    .id("connection-state")
                    .role(gpui_kit::Role::Status)
                    .aria_label(label)
                    .test_support()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_semibold().child(label))
                    .children(detail.map(|detail| {
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(detail)
                    })),
            )
            .child(self.render_toggle(phase, cx))
    }

    fn render_toggle(&self, phase: Phase, cx: &Context<Self>) -> impl IntoElement + use<> {
        let is_online = self.connections.read(cx).availability() == Availability::Online;
        Button::new("toggle-connection")
            .track_focus(&self.toggle_focus)
            .map(|button| match phase {
                Phase::Disconnected => button.primary().label("Connect").disabled(!is_online),
                Phase::Connected => button.outline().label("Disconnect"),
                Phase::Disconnecting => button.outline().label("Disconnect").disabled(true),
                _ => button.outline().label("Cancel"),
            })
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleConnection), cx))
    }

    fn render_problem(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let problem = self.connections.read(cx).problem(self.profile)?;
        let notice = Notice::error("connection-problem", problem.message());
        let button = |label: &'static str| Button::new("recover").outline().small().label(label);
        Some(match problem.recovery() {
            None => notice,
            Some(Recovery::EditConnection) => notice
                .action(button("Edit connection…").on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(EditConnection), cx)
                })),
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
        section(
            "Session",
            details(
                LABEL_WIDTH,
                [
                    ("Address", network.address.to_string().into_any_element()),
                    ("Networks", self.render_networks(network, cx)),
                    ("Name servers", name_servers.into_any_element()),
                    (
                        "Received",
                        format::bytes(connection.traffic.received).into_any_element(),
                    ),
                    (
                        "Sent",
                        format::bytes(connection.traffic.sent).into_any_element(),
                    ),
                ],
                cx,
            ),
        )
    }

    fn render_networks(&self, network: &ActiveNetwork, cx: &Context<Self>) -> gpui_kit::AnyElement {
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

fn render_setup(profile: &Profile, cx: &App) -> impl IntoElement + use<> {
    let certificate = profile.certificate.as_deref().map_or_else(
        || "None".into(),
        |path| {
            let name = path.file_name().unwrap_or(path.as_os_str());
            name.to_string_lossy().into_owned()
        },
    );
    let username = match (profile.username.as_str(), &profile.certificate) {
        ("", Some(_)) => "From the certificate",
        ("", None) => "None",
        (username, _) => username,
    };
    let gateway = match profile.fingerprint {
        Some(_) => "Trusted",
        None => "Not checked yet",
    };
    section(
        "Sign-in",
        details(
            LABEL_WIDTH,
            [
                ("Certificate", certificate.into_any_element()),
                ("Username", username.to_owned().into_any_element()),
                ("Gateway", gateway.into_any_element()),
            ],
            cx,
        ),
    )
}

fn section(title: &'static str, content: impl IntoElement) -> gpui_kit::Div {
    v_flex()
        .gap_2()
        .child(div().text_sm().font_semibold().child(title))
        .child(content)
}

fn join(items: &[impl ToString]) -> String {
    let items: Vec<_> = items.iter().map(ToString::to_string).collect();
    items.join(", ")
}

impl Render for ConnectionView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connections = self.connections.read(cx);
        let Some(profile) = connections.profile(self.profile) else {
            return div().into_any_element();
        };
        let session = connections.connection(self.profile).and_then(|connection| {
            let network = connection.network.as_ref()?;
            Some(self.render_session(connection, network, cx))
        });
        v_flex()
            .gap_6()
            .p_6()
            .max_w(rems(44.))
            .child(Self::render_header(profile, cx))
            .child(
                v_flex()
                    .gap_3()
                    .child(self.render_state(cx))
                    .children(self.render_problem(cx)),
            )
            .children(session)
            .child(render_setup(profile, cx))
            .into_any_element()
    }
}
