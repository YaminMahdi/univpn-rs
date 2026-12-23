//! The questions a connection can raise, as dialogs. Each one either answers
//! or cancels the attempt it belongs to.

use gpui_kit::{
    App, Context, Entity, IntoElement, ParentElement as _, Pixels, Render, SharedString, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        clipboard::Clipboard,
        dialog::{DialogAction, DialogButtonProps, DialogClose, DialogFooter},
        form::{Field, Form},
        h_flex,
        input::{Input, InputEvent, InputState},
        notification::Notification,
        v_flex,
    },
    div,
    prelude::*,
    px, rems,
};
use univpn_core::{Secret, secrets::SecretKind, tls::ServerCertificate};
use uuid::Uuid;

use crate::{
    connections::{Connections, Question},
    details::details,
    format,
};

/// Leaves a margin on both sides of the panel.
const WIDTH: Pixels = px(328.);

pub fn ask(
    question: Question,
    connections: &Entity<Connections>,
    window: &mut Window,
    cx: &mut App,
) {
    let (Question::Password { profile, .. } | Question::Trust { profile, .. }) = &question;
    let id = *profile;
    let Some(name) = connections.read(cx).profile(id).map(|it| it.name.clone()) else {
        connections.update(cx, |connections, cx| connections.cancel(cx));
        return;
    };
    match question {
        Question::Password { kind, retry, .. } => {
            ask_password(id, &name, kind, retry, connections, window, cx);
        }
        Question::Trust {
            certificate,
            changed,
            ..
        } => ask_trust(id, &name, certificate, changed, connections, window, cx),
    }
}

struct PasswordPrompt {
    password: Entity<InputState>,
    remember: bool,
    error: Option<SharedString>,
}

impl Render for PasswordPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        Form::new()
            .child(
                Field::new()
                    .label("Password")
                    .when_some(self.error.clone(), |field, error| field.error(error))
                    .child(
                        Input::new(&self.password)
                            .id("password")
                            .aria_label("Password")
                            .mask_toggle(),
                    ),
            )
            .child(
                Field::new().child(
                    Checkbox::new("remember")
                        .label("Remember password")
                        .checked(self.remember)
                        .on_change(cx.listener(|this, checked, _, cx| {
                            this.remember = *checked;
                            cx.notify();
                        })),
                ),
            )
    }
}

fn ask_password(
    id: Uuid,
    name: &str,
    kind: SecretKind,
    retry: bool,
    connections: &Entity<Connections>,
    window: &mut Window,
    cx: &mut App,
) {
    let prompt = cx.new(|cx| {
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        cx.subscribe(&password, |this: &mut PasswordPrompt, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.error = None;
                cx.notify();
            }
        })
        .detach();
        PasswordPrompt {
            password,
            remember: true,
            error: retry.then(|| "That password didn’t work.".into()),
        }
    });
    let title: SharedString = match kind {
        SecretKind::Account => format!("Password for “{name}”").into(),
        SecretKind::Certificate => format!("Certificate password for “{name}”").into(),
    };
    let connections = connections.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let (prompt, connections) = (prompt.clone(), connections.clone());
        let answer = {
            let (prompt, connections) = (prompt.clone(), connections.clone());
            move |_: &_, _: &mut Window, cx: &mut App| {
                let secret = Secret::new(prompt.read(cx).password.read(cx).value().to_string());
                if secret.is_empty() {
                    prompt.update(cx, |prompt, cx| {
                        prompt.error = Some("Enter the password.".into());
                        cx.notify();
                    });
                    return false;
                }
                let remember = prompt.read(cx).remember;
                connections.update(cx, |connections, cx| {
                    connections.enter_password(id, kind, secret, remember, cx);
                });
                true
            }
        };
        dialog
            .title(title.clone())
            .w(WIDTH)
            // The title needs the room, and Cancel does the same.
            .close_button(false)
            .child(prompt)
            .footer(footer("Connect", ButtonVariant::Primary))
            .on_ok(answer)
            .on_cancel(move |_, _, cx| {
                connections.update(cx, |connections, cx| connections.cancel(cx));
                true
            })
    });
}

fn ask_trust(
    id: Uuid,
    name: &str,
    certificate: ServerCertificate,
    changed: bool,
    connections: &Entity<Connections>,
    window: &mut Window,
    cx: &mut App,
) {
    let (title, explanation, action, variant): (SharedString, _, _, _) = if changed {
        (
            format!("“{name}” has a different certificate").into(),
            "Someone may be intercepting the connection. Only trust the new certificate if your \
             administrator confirms that this is its fingerprint.",
            "Trust new certificate",
            ButtonVariant::Danger,
        )
    } else {
        (
            format!("Trust the gateway of “{name}”?").into(),
            "This is the first connection to this gateway. Compare its fingerprint with the one \
             from your administrator.",
            "Trust",
            ButtonVariant::Primary,
        )
    };
    let connections = connections.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let (accepted, declined) = (connections.clone(), connections.clone());
        let fingerprint = certificate.fingerprint;
        dialog
            .title(title.clone())
            .w(WIDTH)
            // The title needs the room, and Cancel does the same.
            .close_button(false)
            .child(
                v_flex()
                    .gap_4()
                    .text_sm()
                    .child(explanation)
                    .child(render_certificate(&certificate, cx)),
            )
            .footer(footer(action, variant))
            .on_ok(move |_, window, cx| {
                let trusted =
                    accepted.update(cx, |connections, cx| connections.trust(id, fingerprint, cx));
                if let Err(error) = trusted {
                    window.push_notification(Notification::error(error.to_string()), cx);
                    accepted.update(cx, |connections, cx| connections.cancel(cx));
                }
                true
            })
            .on_cancel(move |_, _, cx| {
                declined.update(cx, |connections, cx| connections.cancel(cx));
                true
            })
    });
}

fn render_certificate(certificate: &ServerCertificate, cx: &App) -> impl IntoElement + use<> {
    let fingerprint = certificate.fingerprint.to_string();
    // Even lines that fit the panel are easier to compare than one broken anywhere.
    let bytes: Vec<&str> = fingerprint.split(':').collect();
    let lines = bytes.chunks(8).map(|line| line.join(":"));
    let fingerprint_row = h_flex()
        .items_start()
        .gap_2()
        .child(
            v_flex()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .children(lines.map(SharedString::from)),
        )
        .child(
            Clipboard::new("copy-fingerprint")
                .accessibility_label("Copy fingerprint")
                .value(fingerprint.clone()),
        );
    v_flex()
        .gap_4()
        .child(details(
            rems(6.),
            [
                ("Name", certificate.name.clone().into_any_element()),
                ("Issued by", certificate.issuer.clone().into_any_element()),
                (
                    "Expires",
                    format::date(certificate.expires).into_any_element(),
                ),
            ],
            cx,
        ))
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child("SHA-256 fingerprint"),
                )
                .child(fingerprint_row),
        )
}

/// Cancel, then the action Enter performs.
fn footer(action: &'static str, variant: ButtonVariant) -> DialogFooter {
    DialogFooter::new()
        // Wrapped, or both would stretch over the whole width.
        .child(div().child(DialogClose::new().trigger(|button| button.outline().label("Cancel"))))
        .child(div().child(
            DialogAction::new().child(Button::new("confirm").with_variant(variant).label(action)),
        ))
}

/// Asks before deleting a connection.
pub fn confirm_delete(
    id: Uuid,
    connections: &Entity<Connections>,
    window: &mut Window,
    cx: &mut App,
) {
    let state = connections.read(cx);
    let Some(profile) = state.profile(id) else {
        return;
    };
    let title: SharedString = format!("Delete “{}”?", profile.name).into();
    let consequence = match (state.phase(id).is_active(), profile.has_saved_passwords) {
        (true, true) => Some("This also disconnects it and deletes its saved passwords."),
        (true, false) => Some("This also disconnects it."),
        (false, true) => Some("This also deletes its saved passwords."),
        (false, false) => None,
    };
    let connections = connections.clone();
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let connections = connections.clone();
        dialog
            .title(title.clone())
            .when_some(consequence, |dialog, text| dialog.description(text))
            .button_props(
                DialogButtonProps::default()
                    .show_cancel(true)
                    .ok_text("Delete")
                    .ok_variant(ButtonVariant::Danger),
            )
            .on_ok(move |_, window, cx| {
                let deleted = connections.update(cx, |connections, cx| connections.delete(id, cx));
                if let Err(error) = deleted {
                    window.push_notification(Notification::error(error.to_string()), cx);
                }
                true
            })
    });
}

/// Asks before leaving a form with changes, then does `leave`.
pub fn confirm_discard(
    leave: impl Fn(&mut Window, &mut App) + Clone + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let leave = leave.clone();
        dialog
            .title("Discard your changes?")
            .button_props(
                DialogButtonProps::default()
                    .show_cancel(true)
                    .cancel_text("Keep editing")
                    .ok_text("Discard changes")
                    .ok_variant(ButtonVariant::Danger),
            )
            .on_ok(move |_, window, cx| {
                leave(window, cx);
                true
            })
    });
}
