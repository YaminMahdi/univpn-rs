use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Decorations, Entity, FocusHandle, IntoElement,
    KeyBinding, ParentElement, Render, SharedString, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariants as _},
        empty::{
            Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant,
            EmptyTitle,
        },
        h_flex,
        menu::DropdownMenu as _,
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::*,
};
use uuid::Uuid;

use crate::{
    activity_view::ActivityView,
    application::{
        self, CloseWindow, FollowSystemAppearance, Quit, ToggleStartAtLogin, UseDarkAppearance,
        UseLightAppearance,
    },
    connection_form::{ConnectionForm, FormEvent},
    connection_row::{self, ConnectionRow, EditRequested},
    connections::Connections,
    notice::Notice,
    panel::Shape,
    preferences::{self, Appearance, Preferences},
    prompts,
    service::{self, Availability},
};

gpui_kit::actions!(
    univpn,
    [NewConnection, ImportConnections, ShowActivity, GoBack]
);

const CONTEXT: &str = "Workspace";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewConnection, Some(CONTEXT)),
        KeyBinding::new("escape", GoBack, Some(CONTEXT)),
    ]);
    connection_row::bind_keys(cx);
}

/// The window's content: every connection, or one page that covers them.
pub struct Workspace {
    connections: Entity<Connections>,
    shape: Shape,
    rows: Vec<Entity<ConnectionRow>>,
    page: Page,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

enum Page {
    Connections,
    Activity(Entity<ActivityView>),
    Form {
        form: Entity<ConnectionForm>,
        _events: Subscription,
    },
}

impl Workspace {
    pub fn new(
        connections: Entity<Connections>,
        shape: Shape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        shape.prepare(window);
        let subscriptions = vec![
            cx.observe_in(&connections, window, |this, _, window, cx| {
                this.connections_changed(window, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                cx.global::<Preferences>()
                    .appearance
                    .apply(Some(window), cx);
            }),
            cx.observe_window_activation(window, Self::activation_changed),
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
            shape,
            rows: Vec::new(),
            page: Page::Connections,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.update_rows(window, cx);
        this.take_focus(window, cx);
        // A question raised before there was a window.
        cx.defer_in(window, Self::connections_changed);
        this
    }

    fn activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_window_active() {
            // The command line may have changed them meanwhile.
            self.connections.update(cx, |connections, cx| {
                connections.reload();
                cx.notify();
            });
        } else if self.shape == Shape::Panel
            && !matches!(self.page, Page::Form { .. })
            && !window.has_active_dialog(cx)
        {
            // Forms and questions stay: people look things up elsewhere.
            window.remove_window();
        }
    }

    fn connections_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_rows(window, cx);
        let question = self.connections.update(cx, |it, _| it.take_question());
        if let Some(question) = question {
            prompts::ask(question, &self.connections, window, cx);
        }
        cx.notify();
    }

    /// Matches the rows to the saved connections, keeping those still there.
    fn update_rows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<_> = self
            .connections
            .read(cx)
            .profiles()
            .iter()
            .map(|profile| profile.id)
            .collect();
        self.rows = ids
            .into_iter()
            .map(|id| match self.row(id, cx) {
                Some(row) => row.clone(),
                None => {
                    let row = cx.new(|cx| ConnectionRow::new(self.connections.clone(), id, cx));
                    cx.subscribe_in(
                        &row,
                        window,
                        |this, _, event: &EditRequested, window, cx| {
                            this.open_form(Some(event.0), window, cx);
                        },
                    )
                    .detach();
                    row
                }
            })
            .collect();
    }

    fn row(&self, id: Uuid, cx: &App) -> Option<&Entity<ConnectionRow>> {
        self.rows.iter().find(|row| row.read(cx).profile() == id)
    }

    /// Commands follow the focus, so without one none would arrive here. That
    /// happens when the focused control disappears, as with a closed dialog.
    fn take_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let connections = self.connections.read(cx);
        // The connection in use, or else the last tried or the first one.
        let row = [
            connections.active().map(|active| active.profile),
            connections.last_tried(),
        ]
        .into_iter()
        .flatten()
        .find_map(|id| self.row(id, cx))
        .or(self.rows.first())
        .filter(|_| matches!(self.page, Page::Connections));
        match row {
            Some(row) => row.read(cx).toggle_focus().clone().focus(window, cx),
            None => self.focus.focus(window, cx),
        }
    }

    /// Returns to the connections, to the one given if it is there.
    fn open_connections(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Page::Connections;
        self.update_rows(window, cx);
        match id.and_then(|id| self.row(id, cx)) {
            Some(row) => row.read(cx).toggle_focus().clone().focus(window, cx),
            None => self.take_focus(window, cx),
        }
        cx.notify();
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

    fn open_form(&mut self, id: Option<Uuid>, window: &mut Window, cx: &mut Context<Self>) {
        let original = id.and_then(|id| self.connections.read(cx).profile(id).cloned());
        let connections = self.connections.clone();
        let form = cx.new(|cx| ConnectionForm::new(connections, original, window, cx));
        let events = cx.subscribe_in(&form, window, |this, _, event, window, cx| match event {
            FormEvent::Saved(id) => this.open_connections(Some(*id), window, cx),
            FormEvent::Cancelled => this.go_back(&GoBack, window, cx),
        });
        self.page = Page::Form {
            form,
            _events: events,
        };
        cx.notify();
    }

    // Commands

    /// The tray icon was clicked while this was open.
    pub fn tray_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shape == Shape::Window && !window.is_window_active() {
            // It may be behind other windows.
            window.activate_window();
        } else if !window.has_active_dialog(cx) {
            // A question stays until it is answered.
            self.close_window(&CloseWindow, window, cx);
        }
    }

    fn new_connection(&mut self, _: &NewConnection, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |this, window, cx| {
            this.open_form(None, window, cx)
        });
    }

    fn show_activity(&mut self, _: &ShowActivity, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(window, cx, |this, window, cx| {
            let connections = this.connections.clone();
            this.page = Page::Activity(cx.new(|cx| ActivityView::new(connections, cx)));
            this.focus.focus(window, cx);
            cx.notify();
        });
    }

    fn go_back(&mut self, _: &GoBack, window: &mut Window, cx: &mut Context<Self>) {
        match &self.page {
            Page::Connections if self.shape == Shape::Panel => window.remove_window(),
            Page::Connections => {}
            Page::Activity(_) => self.open_connections(None, window, cx),
            Page::Form { form, .. } => {
                let id = form.read(cx).editing();
                self.leave(window, cx, move |this, window, cx| {
                    this.open_connections(id, window, cx);
                });
            }
        }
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
                    return this.open_connections(Some(*first), window, cx);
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

    /// A title bar for desktops that leave it to the application.
    fn render_title_bar(cx: &Context<Self>) -> impl IntoElement + use<> {
        TitleBar::new()
            .on_close_window(cx.listener(|this, _, window, cx| {
                this.close_window(&CloseWindow, window, cx);
            }))
            .child(div().text_sm().font_medium().child(crate::APP_TITLE))
    }

    fn render_main_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let is_active = self.connections.read(cx).active().is_some();
        Button::new("main-menu")
            .ghost()
            .small()
            .icon(IconName::Menu)
            .accessibility_label("Main menu")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, window, cx| {
                let appearance = cx.global::<Preferences>().appearance;
                let is = move |other| appearance == other;
                menu.accessibility_label("Main menu")
                    .menu("Activity", Box::new(ShowActivity))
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

    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let title: SharedString = match &self.page {
            Page::Connections => crate::APP_TITLE.into(),
            Page::Activity(_) => "Activity".into(),
            Page::Form { form, .. } => form.read(cx).title(),
        };
        h_flex()
            .h_11()
            .flex_shrink_0()
            .gap_1()
            .px_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(matches!(self.page, Page::Activity(_)), |this| {
                this.child(
                    Button::new("back")
                        .ghost()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .accessibility_label("Back")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.go_back(&GoBack, window, cx);
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .child(title),
            )
            .map(|this| match &self.page {
                Page::Connections => this
                    .child(
                        Button::new("new-connection")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .accessibility_label("New connection")
                            .tooltip_with_action("New connection", &NewConnection, Some(CONTEXT))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_connection(&NewConnection, window, cx);
                            })),
                    )
                    .child(self.render_main_menu(cx)),
                Page::Activity(view) => this.child(ActivityView::render_copy_button(view, cx)),
                Page::Form { .. } => this,
            })
    }

    fn render_service_notice(&self, cx: &Context<Self>) -> Option<Notice> {
        let notice = match self.connections.read(cx).availability() {
            Availability::Unknown | Availability::Online => return None,
            Availability::Stopped => Notice::warning(
                "service-notice",
                "The univpn-rs service isn’t running, so nothing can connect.",
            )
            .action(
                Button::new("start-service")
                    .outline()
                    .xsmall()
                    .label("Start service")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.connections.update(cx, |it, cx| it.start_service(cx));
                    })),
            ),
            Availability::NotInstalled => Notice::warning(
                "service-notice",
                "The univpn-rs service isn’t installed, so nothing can connect. Install it from a \
                 terminal.",
            )
            .action(
                Button::new("copy-install-command")
                    .outline()
                    .xsmall()
                    .label("Copy install command")
                    .on_click(|_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(service::install_command()))
                    }),
            ),
            Availability::Refused => Notice::warning(
                "service-notice",
                "The univpn-rs service is set up for another user of this computer. To use it from \
                 your account, run “sudo univpn install”.",
            ),
        };
        Some(notice)
    }

    fn render_connections(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let store_error = self.connections.read(cx).store_error().cloned();
        let notices: Vec<_> = self
            .render_service_notice(cx)
            .into_iter()
            .chain(store_error.map(|error| Notice::error("store-notice", error)))
            .collect();
        v_flex()
            .size_full()
            .when(!notices.is_empty(), |this| {
                this.child(v_flex().flex_shrink_0().gap_2().p_3().children(notices))
            })
            .child(div().flex_1().min_h_0().map(|this| {
                if self.rows.is_empty() {
                    this.child(render_welcome())
                } else {
                    this.child(
                        div()
                            .id("connections")
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(v_flex().children(self.rows.iter().cloned())),
                    )
                }
            }))
    }

    fn render_page(&self, cx: &Context<Self>) -> AnyElement {
        match &self.page {
            Page::Connections => self.render_connections(cx).into_any_element(),
            Page::Activity(view) => view.clone().into_any_element(),
            Page::Form { form, .. } => form.clone().into_any_element(),
        }
    }
}

fn render_welcome() -> impl IntoElement {
    v_flex().size_full().justify_center().pb_8().child(Empty::new()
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
                        .small()
                        .label("New connection")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(NewConnection), cx);
                        }),
                )
                .child(
                    Button::new("welcome-import")
                        .outline()
                        .small()
                        .label("Import")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(ImportConnections), cx);
                        }),
                ),
        ))
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_title_bar = self.shape == Shape::Window
            && matches!(window.window_decorations(), Decorations::Client { .. });
        v_flex()
            .size_full()
            .track_focus(&self.focus)
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::new_connection))
            .on_action(cx.listener(Self::import_connections))
            .on_action(cx.listener(Self::show_activity))
            .on_action(cx.listener(Self::go_back))
            .on_action(cx.listener(Self::toggle_start_at_login))
            .on_action(cx.listener(Self::close_window))
            .when(has_title_bar, |this| this.child(Self::render_title_bar(cx)))
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().child(self.render_page(cx)))
    }
}
