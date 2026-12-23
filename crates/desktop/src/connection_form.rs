use std::path::PathBuf;

use gpui_kit::{
    Context, Entity, EventEmitter, IntoElement, PathPromptOptions, Render, SharedString,
    Subscription, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        form::{Field, Form},
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::*,
};
use univpn_core::profile::{Profile, ProfileError};
use uuid::Uuid;

use crate::{connections::Connections, notice::Notice};

/// Adds a connection or changes one.
pub struct ConnectionForm {
    connections: Entity<Connections>,
    /// What is being changed; `None` for a new connection.
    original: Option<Profile>,
    name: Entity<InputState>,
    gateway: Entity<InputState>,
    port: Entity<InputState>,
    certificate: Entity<InputState>,
    username: Entity<InputState>,
    reconnect: bool,
    override_local_networks: bool,
    error: Option<(ErrorPlace, SharedString)>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorPlace {
    Name,
    Gateway,
    Port,
    Certificate,
    /// Not about a field: the connection couldn't be saved.
    Form,
}

pub enum FormEvent {
    Saved(Uuid),
    Cancelled,
}

impl EventEmitter<FormEvent> for ConnectionForm {}

impl ConnectionForm {
    pub fn new(
        connections: Entity<Connections>,
        original: Option<Profile>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = original.clone().unwrap_or_else(|| Profile::new("", ""));
        let mut input = |value: String, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(placeholder)
                    .default_value(value)
            })
        };
        let name = input(initial.name, "Office");
        let gateway = input(initial.gateway, "vpn.example.com");
        let port = input(initial.port.to_string(), "443");
        let path = initial.certificate.unwrap_or_default();
        let certificate = input(path.to_string_lossy().into_owned(), "A .p12 or .pfx file");
        let username = input(initial.username, "");
        let subscriptions = [&name, &gateway, &port, &certificate, &username]
            .map(|input| {
                cx.subscribe_in(input, window, |this, _, event, window, cx| match event {
                    InputEvent::Change => {
                        this.error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.save(window, cx),
                    _ => {}
                })
            })
            .into();
        name.update(cx, |name, cx| name.focus(window, cx));
        Self {
            connections,
            original,
            name,
            gateway,
            port,
            certificate,
            username,
            reconnect: initial.reconnect,
            override_local_networks: initial.override_local_networks,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    /// The connection being changed.
    pub fn editing(&self) -> Option<Uuid> {
        self.original.as_ref().map(|profile| profile.id)
    }

    pub fn title(&self) -> SharedString {
        match &self.original {
            Some(profile) => format!("Edit “{}”", profile.name).into(),
            None => "New connection".into(),
        }
    }

    /// Whether leaving would lose something.
    pub fn is_changed(&self, cx: &Context<Self>) -> bool {
        let entered = self.entered(cx);
        match &self.original {
            Some(original) => entered != *original,
            None => {
                entered
                    != Profile {
                        id: entered.id,
                        ..Profile::new("", "")
                    }
            }
        }
    }

    /// The connection as it stands in the form. A port that is no number
    /// becomes 0, which is no valid port either.
    fn entered(&self, cx: &Context<Self>) -> Profile {
        let text = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let base = self
            .original
            .clone()
            .unwrap_or_else(|| Profile::new("", ""));
        let (gateway, port) = (text(&self.gateway), text(&self.port).parse().unwrap_or(0));
        // Another gateway has another certificate to check.
        let is_same_gateway = gateway == base.gateway && port == base.port;
        Profile {
            name: text(&self.name),
            fingerprint: base.fingerprint.filter(|_| is_same_gateway),
            gateway,
            port,
            username: text(&self.username),
            certificate: Some(text(&self.certificate))
                .filter(|path| !path.is_empty())
                .map(PathBuf::from),
            reconnect: self.reconnect,
            override_local_networks: self.override_local_networks,
            ..base
        }
    }

    fn check(
        &self,
        profile: &Profile,
        cx: &Context<Self>,
    ) -> Result<(), (ErrorPlace, SharedString)> {
        profile.validate().map_err(|error| {
            let place = match error {
                ProfileError::Name => ErrorPlace::Name,
                ProfileError::Gateway => ErrorPlace::Gateway,
                ProfileError::Port => ErrorPlace::Port,
            };
            (place, error.to_string().into())
        })?;
        let connections = self.connections.read(cx);
        // The command line finds connections by name.
        if connections
            .profiles()
            .iter()
            .any(|other| other.id != profile.id && other.name == profile.name)
        {
            let message = format!("Another connection is already named “{}”.", profile.name);
            return Err((ErrorPlace::Name, message.into()));
        }
        if profile
            .certificate
            .as_ref()
            .is_some_and(|path| !path.is_file())
        {
            return Err((ErrorPlace::Certificate, "This file doesn’t exist.".into()));
        }
        Ok(())
    }

    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile = self.entered(cx);
        let id = profile.id;
        let result = self.check(&profile, cx).and_then(|()| {
            self.connections
                .update(cx, |connections, cx| connections.save(profile, cx))
                .map_err(|error| (ErrorPlace::Form, error.to_string().into()))
        });
        match result {
            Ok(()) => cx.emit(FormEvent::Saved(id)),
            Err(error) => {
                let field = match error.0 {
                    ErrorPlace::Name => Some(&self.name),
                    ErrorPlace::Gateway => Some(&self.gateway),
                    ErrorPlace::Port => Some(&self.port),
                    ErrorPlace::Certificate => Some(&self.certificate),
                    ErrorPlace::Form => None,
                };
                if let Some(field) = field.cloned() {
                    field.update(cx, |field, cx| field.focus(window, cx));
                }
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn choose_certificate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose certificate".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.certificate.update(cx, |input, cx| {
                    input.set_value(path.to_string_lossy().into_owned(), window, cx);
                });
                this.error = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn error(&self, place: ErrorPlace) -> Option<SharedString> {
        self.error
            .as_ref()
            .filter(|(at, _)| *at == place)
            .map(|(_, message)| message.clone())
    }
}

impl Render for ConnectionForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = |label: &'static str, place: ErrorPlace| {
            Field::new()
                .label(label)
                .when_some(self.error(place), |field, error| field.error(error))
        };
        let is_active = self
            .original
            .as_ref()
            .is_some_and(|profile| self.connections.read(cx).phase(profile.id).is_active());
        let fields = v_flex()
            .gap_3()
            .p_3()
            .when(is_active, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Changes apply the next time you connect."),
                )
            })
            .children(
                self.error(ErrorPlace::Form)
                    .map(|error| Notice::error("form-error", error)),
            )
            .child(
                Form::new()
                    .small()
                    .columns(4)
                    .child(
                        field("Name", ErrorPlace::Name)
                            .col_span(4)
                            .child(Input::new(&self.name).id("name").aria_label("Name")),
                    )
                    .child(
                        field("Gateway", ErrorPlace::Gateway).col_span(3).child(
                            Input::new(&self.gateway)
                                .id("gateway")
                                .aria_label("Gateway"),
                        ),
                    )
                    .child(
                        field("Port", ErrorPlace::Port)
                            .child(Input::new(&self.port).id("port").aria_label("Port")),
                    )
                    .child(
                        field("Certificate", ErrorPlace::Certificate)
                            .col_span(4)
                            .description("Leave empty if you sign in with a username.")
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Input::new(&self.certificate)
                                                .id("certificate")
                                                .aria_label("Certificate"),
                                        ),
                                    )
                                    .child(
                                        Button::new("choose-certificate")
                                            .outline()
                                            .small()
                                            .label("Choose…")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.choose_certificate(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        Field::new()
                            .label("Username")
                            .col_span(4)
                            .description("Leave empty if the certificate identifies you.")
                            .child(
                                Input::new(&self.username)
                                    .id("username")
                                    .aria_label("Username"),
                            ),
                    )
                    .child(
                        Field::new().col_span(4).child(
                            Checkbox::new("reconnect")
                                .label("Reconnect when the connection drops")
                                .checked(self.reconnect)
                                .on_change(cx.listener(|this, checked, _, cx| {
                                    this.reconnect = *checked;
                                    cx.notify();
                                })),
                        ),
                    )
                    .child(
                        Field::new()
                            .col_span(4)
                            .description(
                                "Turn this on if a remote network has the same addresses as \
                                 yours. Local devices in that range can’t be reached meanwhile.",
                            )
                            .child(
                                Checkbox::new("override-local-networks")
                                    .label("Prefer remote networks over local ones")
                                    .checked(self.override_local_networks)
                                    .on_change(cx.listener(|this, checked, _, cx| {
                                        this.override_local_networks = *checked;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        v_flex()
            .size_full()
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .id("fields")
                        .size_full()
                        .overflow_y_scrollbar()
                        .child(fields),
                ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .justify_end()
                    .gap_2()
                    .p_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("cancel-form")
                            .outline()
                            .small()
                            .label("Cancel")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(FormEvent::Cancelled))),
                    )
                    .child(
                        Button::new("save-form")
                            .primary()
                            .small()
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    ),
            )
    }
}
