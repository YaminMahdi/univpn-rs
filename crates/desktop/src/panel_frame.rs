//! The panel's own frame, without a shadow.
//!
//! GPUI Component surrounds a window with a transparent margin for its shadow.
//! An ordinary window can tell the compositor to leave that margin out of
//! account, a layer surface can't: effects such as a forced background blur
//! then fill it, over the system bar too.
//!
//! GPUI Component adds the margin as a root plugin. So one plugin before it
//! puts the finished surface aside, and one after it frames that instead.

use gpui_kit::{
    AnyElement, App, Context, Empty, IntoElement, Render, Window,
    base::{Root, RootPlugin},
    component::{ActiveTheme as _, window_corner_radii},
    div,
    prelude::*,
    px,
};

/// Call this around the initialization of GPUI Kit.
pub fn init(gpui_kit_init: impl FnOnce(&mut App), cx: &mut App) {
    Root::register_plugin::<PutAside>(cx, |_, _| PutAside::default());
    gpui_kit_init(cx);
    Root::register_plugin::<Frame>(cx, |_, _| Frame);
}

/// Gives the window the panel's frame. Call this before it is first drawn.
pub fn apply(window: &mut Window) {
    window.set_client_inset(px(0.));
}

fn is_applied(window: &Window) -> bool {
    window.client_inset() == Some(px(0.))
}

#[derive(Default)]
struct PutAside(std::cell::Cell<Option<AnyElement>>);

impl Render for PutAside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RootPlugin for PutAside {
    fn decorate(
        &self,
        surface: AnyElement,
        _: &Root,
        window: &mut Window,
        _: &mut App,
    ) -> impl IntoElement {
        if !is_applied(window) {
            return surface;
        }
        self.0.set(Some(surface));
        Empty.into_any_element()
    }

    fn has_open_layers(&self, _: &App) -> bool {
        false
    }
}

struct Frame;

impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RootPlugin for Frame {
    fn decorate(
        &self,
        surface: AnyElement,
        root: &Root,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let aside = root
            .plugin::<PutAside>()
            .and_then(|plugin| plugin.read(cx).0.take());
        let Some(content) = aside else {
            return surface;
        };
        let radii = window_corner_radii(window, cx);
        // Lets the compositor treat the rounded corners as transparent.
        window.set_client_corner_radii(radii);
        div()
            .size_full()
            .overflow_hidden()
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .rounded_bl(radii.bottom_left)
            .rounded_br(radii.bottom_right)
            .border_1()
            .border_color(cx.theme().window_border)
            .child(content)
            .into_any_element()
    }

    fn has_open_layers(&self, _: &App) -> bool {
        false
    }
}
