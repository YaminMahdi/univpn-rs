use gpui_kit::{
    AnyElement, App, ClipboardItem, Context, Entity, FollowMode, IntoElement, ListAlignment,
    ListState, Render, SharedString, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, StyledExt as _,
        button::Button,
        empty::{Empty, EmptyDescription, EmptyHeader, EmptyTitle},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, list,
    prelude::*,
    px,
};
use univpn_core::ipc::{Activity, Level};

use crate::{connections::Connections, format};

/// The service's log, for finding out why something didn't work.
pub struct ActivityView {
    connections: Entity<Connections>,
    list: ListState,
    /// The first and last entry in `list`, to tell growth from replacement.
    shown: Option<(u64, u64)>,
}

impl ActivityView {
    pub fn new(connections: Entity<Connections>, cx: &mut Context<Self>) -> Self {
        cx.observe(&connections, |this, _, cx| this.synchronize(cx))
            .detach();
        let list = ListState::new(0, ListAlignment::Top, px(200.));
        // The newest entry matters most, so stay at the end.
        list.set_follow_mode(FollowMode::Tail);
        let mut this = Self {
            connections,
            list,
            shown: None,
        };
        this.synchronize(cx);
        this
    }

    fn synchronize(&mut self, cx: &mut Context<Self>) {
        let entries = self.connections.read(cx).activity();
        let shown = entries
            .first()
            .zip(entries.last())
            .map(|(a, b)| (a.id, b.id));
        if shown == self.shown {
            return;
        }
        let count = self.list.item_count();
        let has_grown = shown
            .zip(self.shown)
            .is_some_and(|(new, old)| new.0 == old.0);
        if has_grown {
            self.list.splice(count..count, entries.len() - count);
        } else {
            self.list.reset(entries.len());
        }
        self.shown = shown;
        cx.notify();
    }

    fn copy(&self, cx: &mut App) {
        let text: String = self
            .connections
            .read(cx)
            .activity()
            .iter()
            .map(|entry| format!("{}  {}\n", format::date_and_time(entry.time), entry.message))
            .collect();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

fn render_entry(entry: &Activity, cx: &App) -> AnyElement {
    let (icon, color) = match entry.level {
        Level::Info => (None, cx.theme().foreground),
        Level::Warning => (Some(IconName::TriangleAlert), cx.theme().warning),
        Level::Error => (Some(IconName::CircleAlert), cx.theme().danger),
    };
    let time: SharedString = format::date_and_time(entry.time).into();
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .px_6()
        .py_1()
        .text_sm()
        .child(
            div()
                .w_32()
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(time),
        )
        .child(
            // Always there, so messages line up with or without an icon.
            h_flex()
                .size_5()
                .flex_shrink_0()
                .justify_center()
                .children(icon.map(|icon| Icon::new(icon).size_4().text_color(color))),
        )
        .child(div().flex_1().min_w_0().child(entry.message.clone()))
        .into_any_element()
}

impl Render for ActivityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connections = self.connections.clone();
        let is_empty = self.shown.is_none();
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .justify_between()
                    .px_6()
                    .pt_6()
                    .pb_4()
                    .child(div().text_xl().font_semibold().child("Activity"))
                    .child(
                        Button::new("copy-activity")
                            .outline()
                            .label("Copy all")
                            .disabled(is_empty)
                            .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
                    ),
            )
            .child(if is_empty {
                v_flex()
                    .flex_1()
                    .justify_center()
                    .pb_16()
                    .child(
                        Empty::new().header(
                            EmptyHeader::new()
                                .title(EmptyTitle::new().child("Nothing has happened yet"))
                                .description(EmptyDescription::new().child(
                                    "Connecting and every problem along the way shows here.",
                                )),
                        ),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("activity")
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(self.list.clone(), move |ix, _, cx| {
                            connections.read(cx).activity().get(ix).map_or_else(
                                || div().into_any_element(),
                                |entry| render_entry(entry, cx),
                            )
                        })
                        .size_full()
                        .pb_4(),
                    )
                    .vertical_scrollbar(&self.list)
                    .into_any_element()
            })
    }
}
