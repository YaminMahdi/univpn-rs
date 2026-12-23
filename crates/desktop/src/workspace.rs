use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Decorations, Entity, FocusHandle, IntoElement,
    KeyBinding, ParentElement, Render, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariants as _},
        empty::{
            Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant,
            EmptyTitle,
        },
        menu::DropdownMenu as _,
        notification::Notification,
        scroll::ScrollableElement as _,
        sidebar::{Sidebar, SidebarCollapsible, SidebarGroup, SidebarMenu, SidebarMenuItem},
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::*,
    rems,
};
use univpn_core::ipc::Phase;
use uuid::Uuid;

use crate::{
    activity_view::ActivityView,
    application::{
        self, CloseWindow, FollowSystemAppearance, Quit, ToggleStartAtLogin, UseDarkAppearance,
        UseLightAppearance,
    },
    connection_form::{ConnectionForm, FormEvent},
    connection_view::ConnectionView,
    connections::Connections,
    notice::Notice,
    preferences::{self, Appearance, Preferences},
    prompts,
    service::{self, Availability},
    sidebar_section::SidebarSection,
};

gpui_kit::actions!(
    univpn,
    [
        NewConnection,
        EditConnection,
        DeleteConnection,
        ToggleConnection,
        ImportConnections,
        CancelForm,
    ]
);

const CONTEXT: &str = "Workspace";
const FORM_CONTEXT: &str = "ConnectionForm";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewConnection, Some(CONTEXT)),
        KeyBinding::new("ctrl-e", EditConnection, Some(CONTEXT)),
        KeyBinding::new("ctrl-enter", ToggleConnection, Some(CONTEXT)),
        KeyBinding::new("escape", CancelForm, Some(FORM_CONTEXT)),
    ]);
}

/// The window's content: every connection beside the one being worked with.
pub struct Workspace {
    connections: Entity<Connections>,
    page: Page,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

enum Page {
    /// There are no connections yet.
    Welcome,
    Connection(Entity<ConnectionView>),
    Activity(Entity<ActivityView>),
    Form {
        form: Entity<ConnectionForm>,
        /// The connection to return to.
        from: Option<Uuid>,
        _events: Subscription,
    },
}

/// A place in the sidebar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Connection(Uuid),
    Activity,
}

impl Workspace {
    pub fn new(
        connections: Entity<Connections>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe_in(&connections, window, |this, _, window, cx| {
                this.connections_changed(window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                cx.global::<Preferences>()
                    .appearance
                    .apply(Some(window), cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    // The command line may have changed them meanwhile.
                    this.connections.update(cx, |connections, cx| {
                        connections.reload();
                        cx.notify();
                    });
                }
            }),
        ];
        cx.on_focus_lost(window, Self::take_focus).detach();
        // The desktop's close button asks about unsaved changes too.
        let this = cx.entity().downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.close_window(&CloseWindow, window, cx))
                .is_err()
        });
        cx.global::<Preferences>()
            .appearance
            .apply(Some(window), cx);
        let mut this = Self {
            connections,
            page: Page::Welcome,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.open_default(window, cx);
        // A question raised before there was a window.
        cx.defer_in(window, Self::connections_changed);
        this
    }

    fn connections_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_gone = |id: Uuid| self.connections.read(cx).profile(id).is_none();
        let must_leave = match &self.page {
            Page::Welcome => !self.connections.read(cx).profiles().is_empty(),
            Page::Connection(view) => is_gone(view.read(cx).profile()),
            Page::Activity(_) | Page::Form { .. } => false,
        };
        if must_leave {
            self.open_default(window, cx);
        }
        let question = self.connections.update(cx, |it, _| it.take_question());
        if let Some(question) = question {
            prompts::ask(question, &self.connections, window, cx);
        }
        cx.notify();
    }

    /// Opens the connection in use, or else the last tried or the first one.
    fn open_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.read(cx);
        let active = connections.active().map(|active| active.profile);
        let id = [active, connections.last_tried()]
            .into_iter()
            .flatten()
            .find(|id| connections.profile(*id).is_some())
            .or_else(|| Some(connections.profiles().first()?.id));
        match id {
            Some(id) => self.open(Destination::Connection(id), window, cx),
            None => {
                self.page = Page::Welcome;
                self.focus.focus(window, cx);
                cx.notify();
            }
        }
    }

    fn open(&mut self, destination: Destination, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.clone();
        match destination {
            Destination::Connection(id) => {
                let view = cx.new(|cx| ConnectionView::new(connections, id, cx));
                view.read(cx).toggle_focus().clone().focus(window, cx);
                self.page = Page::Connection(view);
            }
            Destination::Activity => {
                self.page = Page::Activity(cx.new(|cx| ActivityView::new(connections, cx)));
                self.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    /// Commands follow the focus, so without one none would arrive here. That
    /// happens when the focused control disappears, as with a closed dialog.
    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.page {
            Page::Connection(view) => view.read(cx).toggle_focus().clone().focus(window, cx),
            _ => self.focus.focus(window, cx),
        }
    }

    /// Does `leave` at once, or after asking if a form would lose changes.
    fn leave(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        leave: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) {
        let is_changed = match &self.page {
            Page::Form { form, .. } => form.update(cx, |form, cx| form.is_changed(cx)),
            _ => false,
        };
        if !is_changed {
            return leave(self, window, cx);
        }
        let this = cx.entity().downgrade();
        let discard = move |window: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| leave(this, window, cx));
        };
        prompts::confirm_discard(discard, window, cx);
    }

    fn go(&mut self, destination: Destination, window: &mut Window, cx: &mut Context<Self>) {
        if self.destination(cx) == Some(destination) && !matches!(self.page, Page::Form { .. }) {
            return;
        }
        self.leave(window, cx, move |this, window, cx| {
            this.open(destination, window, cx)
        });
    }

    /// The sidebar row that stands for the current page.
    fn destination(&self, cx: &App) -> Option<Destination> {
        match &self.page {
            Page::Welcome => None,
            Page::Connection(view) => Some(Destination::Connection(view.read(cx).profile())),
            Page::Activity(_) => Some(Destination::Activity),
            Page::Form { form, .. } => form.read(cx).editing().map(Destination::Connection),
        }
    }

    fn selected(&self, cx: &App) -> Option<Uuid> {
        match self.destination(cx)? {
            Destination::Connection(id) => Some(id),
            Destination::Activity => None,
        }
    }

    fn open_form(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.selected(cx);
        let original = id.and_then(|id| self.connections.read(cx).profile(id).cloned());
        let connections = self.connections.clone();
        let form = cx.new(|cx| ConnectionForm::new(connections, original, window, cx));
        let events = cx.subscribe_in(&form, window, |this, _, event, window, cx| match event {
            FormEvent::Saved(id) => this.open(Destination::Connection(*id), window, cx),
            FormEvent::Cancelled => this.cancel_form(&CancelForm, window, cx),
        });
        self.page = Page::Form {
            form,
            from,
            _events: events,
        };
        cx.notify();
    }

    // Commands

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |this, window, cx| {
            this.open_form(None, window, cx)
        });
    }

    fn edit_connection(&mut self, _: &EditConnection, window: &mut Window, cx: &mut Context<Self>) {
        if let (Page::Connection(_), Some(id)) = (&self.page, self.selected(cx)) {
            self.open_form(Some(id), window, cx);
        }
    }

    fn cancel_form(&mut self, _: &CancelForm, window: &mut Window, cx: &mut Context<Self>) {
        let Page::Form { from, .. } = &self.page else {
            return;
        };
        let from = *from;
        self.leave(window, cx, move |this, window, cx| match from {
            Some(id) => this.open(Destination::Connection(id), window, cx),
            None => this.open_default(window, cx),
        });
    }

    fn delete_connection(
        &mut self,
        _: &DeleteConnection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.selected(cx) {
            prompts::confirm_delete(id, &self.connections, window, cx);
        }
    }

    fn toggle_connection(&mut self, _: &ToggleConnection, _: &mut Window, cx: &mut Context<Self>) {
        let (Page::Connection(_), Some(id)) = (&self.page, self.selected(cx)) else {
            return;
        };
        self.connections
            .update(cx, |connections, cx| match connections.phase(id) {
                Phase::Disconnected if connections.availability() != Availability::Online => {}
                Phase::Disconnected => connections.connect(id, cx),
                Phase::Disconnecting => {}
                _ => connections.disconnect(cx),
            });
    }

    fn import_connections(
        &mut self,
        _: &ImportConnections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave(window, cx, |this, window, cx| {
            let imported = this.connections.update(cx, |it, cx| it.import(cx));
            let note = match imported.as_deref() {
                Ok([]) => Notification::info(
                    "No other connections of the original UniVPN client were found.",
                ),
                Ok([first, ..]) => {
                    return this.open(Destination::Connection(*first), window, cx);
                }
                Err(error) => Notification::error(error.to_string()),
            };
            window.push_notification(note, cx);
        });
    }

    fn toggle_start_at_login(
        &mut self,
        _: &ToggleStartAtLogin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Err(error) = application::toggle_start_at_login() {
            let note = Notification::error(format!("Couldn’t change it: {error}."));
            window.push_notification(note.title("Start at login"), cx);
        }
    }

    fn close_window(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |_, window, _| window.remove_window());
    }

    // Presentation

    /// A title bar for desktops that leave it to the application.
    fn render_title_bar(cx: &Context<Self>) -> impl IntoElement + use<> {
        TitleBar::new()
            .on_close_window(cx.listener(|this, _, window, cx| {
                this.close_window(&CloseWindow, window, cx);
            }))
            .child(div().text_sm().font_medium().child("UniVPN"))
    }

    fn render_main_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let is_active = self.connections.read(cx).active().is_some();
        Button::new("main-menu")
            .ghost()
            .small()
            .icon(IconName::Menu)
            .label("Menu")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::BottomLeft, move |menu, window, cx| {
                let appearance = cx.global::<Preferences>().appearance;
                let is = move |other| appearance == other;
                menu.accessibility_label("Main menu")
                    .menu("New connection", Box::new(NewConnection))
                    .menu("Import connections", Box::new(ImportConnections))
                    .separator()
                    .submenu("Appearance", window, cx, move |menu, _, _| {
                        menu.menu_with_check(
                            "Same as system",
                            is(Appearance::System),
                            Box::new(FollowSystemAppearance),
                        )
                        .menu_with_check(
                            "Light",
                            is(Appearance::Light),
                            Box::new(UseLightAppearance),
                        )
                        .menu_with_check(
                            "Dark",
                            is(Appearance::Dark),
                            Box::new(UseDarkAppearance),
                        )
                    })
                    .menu_with_check(
                        "Start at login",
                        preferences::starts_at_login(),
                        Box::new(ToggleStartAtLogin),
                    )
                    .separator()
                    .menu("Close window", Box::new(CloseWindow))
                    .menu(
                        if is_active {
                            "Disconnect and quit"
                        } else {
                            "Quit"
                        },
                        Box::new(Quit),
                    )
            })
    }

    fn render_sidebar(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let connections = self.connections.read(cx);
        let destination = self.destination(cx);
        let row = |target: Destination, item: SidebarMenuItem| {
            item.active(destination == Some(target))
                .on_click(cx.listener(move |this, _, window, cx| this.go(target, window, cx)))
        };
        let items: Vec<_> = connections
            .profiles()
            .iter()
            .map(|profile| {
                let phase = connections.phase(profile.id);
                let item = SidebarMenuItem::new(profile.name.clone())
                    .id(profile.id.to_string())
                    .icon(connection_icon(phase, cx))
                    .when(phase.is_active(), |item| {
                        item.accessibility_label(format!("{}, {}", profile.name, phase.label()))
                    })
                    .when(is_changing(phase), |item| {
                        item.suffix(|_, _| Spinner::new().xsmall())
                    });
                row(Destination::Connection(profile.id), item)
            })
            .collect();
        Sidebar::new("sidebar")
            .collapsible(SidebarCollapsible::None)
            .w(rems(14.))
            .child(SidebarSection(
                SidebarGroup::new("Connections")
                    .suffix(|_, _| {
                        Button::new("new-connection")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .accessibility_label("New connection")
                            .tooltip_with_action("New connection", &NewConnection, Some(CONTEXT))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(NewConnection), cx);
                            })
                    })
                    .child(SidebarMenu::new().children(items)),
            ))
            .child(SidebarSection(
                SidebarGroup::new("Service").child(
                    SidebarMenu::new().child(row(
                        Destination::Activity,
                        SidebarMenuItem::new("Activity")
                            .id("activity")
                            .icon(IconName::Activity),
                    )),
                ),
            ))
            .footer(self.render_main_menu(cx))
    }

    fn render_service_notice(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let notice = match self.connections.read(cx).availability() {
            Availability::Unknown | Availability::Online => return None,
            Availability::Stopped => Notice::warning(
                "service-notice",
                "The UniVPN service isn’t running, so nothing can connect.",
            )
            .action(
                Button::new("start-service")
                    .outline()
                    .small()
                    .label("Start service")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.connections.update(cx, |it, cx| it.start_service(cx));
                    })),
            ),
            Availability::NotInstalled => Notice::warning(
                "service-notice",
                "The UniVPN service isn’t installed, so nothing can connect. Install it from a \
                 terminal.",
            )
            .action(
                Button::new("copy-install-command")
                    .outline()
                    .small()
                    .label("Copy install command")
                    .on_click(|_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(service::install_command()))
                    }),
            ),
            Availability::Refused => Notice::warning(
                "service-notice",
                "The UniVPN service is set up for another user of this computer. To use it from \
                 your account, run “sudo univpn install”.",
            ),
        };
        Some(div().px_6().pt_6().max_w(rems(44.)).child(notice))
    }

    fn render_page(&self) -> AnyElement {
        let scrolling = |content: AnyElement| {
            div()
                .id("page")
                .size_full()
                .overflow_y_scrollbar()
                .child(content)
                .into_any_element()
        };
        match &self.page {
            Page::Welcome => render_welcome().into_any_element(),
            Page::Activity(view) => view.clone().into_any_element(),
            Page::Connection(view) => scrolling(view.clone().into_any_element()),
            Page::Form { form, .. } => scrolling(
                div()
                    .key_context(FORM_CONTEXT)
                    .child(form.clone())
                    .into_any_element(),
            ),
        }
    }
}

fn is_changing(phase: Phase) -> bool {
    !matches!(phase, Phase::Connected | Phase::Disconnected)
}

fn connection_icon(phase: Phase, cx: &App) -> Icon {
    match phase {
        Phase::Connected => Icon::new(IconName::ShieldCheck).text_color(cx.theme().success),
        _ => Icon::new(IconName::Shield),
    }
}

fn render_welcome() -> impl IntoElement {
    v_flex().size_full().justify_center().pb_16().child(Empty::new()
        .header(
            EmptyHeader::new()
                .media(
                    EmptyMedia::new()
                        .with_variant(EmptyMediaVariant::Icon)
                        .child(Icon::new(IconName::Shield)),
                )
                .title(EmptyTitle::new().child("No connections yet"))
                .description(EmptyDescription::new().child(
                    "Add your organization’s gateway, or import the connections of the original \
                     UniVPN client.",
                )),
        )
        .content(
            EmptyContent::new()
                .flex_row()
                .justify_center()
                .gap_2()
                .child(
                    Button::new("welcome-new")
                        .primary()
                        .label("New connection")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(NewConnection), cx);
                        }),
                )
                .child(
                    Button::new("welcome-import")
                        .outline()
                        .label("Import")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ImportConnections), cx);
                        }),
                ),
        ))
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let store_error = self.connections.read(cx).store_error().cloned();
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(Self::new_connection))
            .on_action(cx.listener(Self::edit_connection))
            .on_action(cx.listener(Self::delete_connection))
            .on_action(cx.listener(Self::toggle_connection))
            .on_action(cx.listener(Self::import_connections))
            .on_action(cx.listener(Self::cancel_form))
            .on_action(cx.listener(Self::toggle_start_at_login))
            .on_action(cx.listener(Self::close_window))
            .when(
                matches!(window.window_decorations(), Decorations::Client { .. }),
                |this| this.child(Self::render_title_bar(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.render_sidebar(cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .children(self.render_service_notice(cx))
                            .children(store_error.map(|error| {
                                div()
                                    .px_6()
                                    .pt_6()
                                    .max_w(rems(44.))
                                    .child(Notice::error("store-notice", error))
                            }))
                            .child(div().flex_1().min_h_0().child(self.render_page())),
                    ),
            )
    }
}
