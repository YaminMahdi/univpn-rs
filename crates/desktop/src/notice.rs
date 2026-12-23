use gpui_kit::{
    AnyElement, App, ElementId, IntoElement, RenderOnce, SharedString, Window,
    assets::IconName,
    component::{ActiveTheme as _, Icon, h_flex, v_flex},
    div,
    prelude::*,
};

/// Something that needs attention where the user is working, with a way to
/// resolve it.
#[derive(IntoElement)]
pub struct Notice {
    id: ElementId,
    message: SharedString,
    is_error: bool,
    action: Option<AnyElement>,
}

impl Notice {
    pub fn warning(id: impl Into<ElementId>, message: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            is_error: false,
            action: None,
        }
    }

    pub fn error(id: impl Into<ElementId>, message: impl Into<SharedString>) -> Self {
        Self {
            is_error: true,
            ..Self::warning(id, message)
        }
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl RenderOnce for Notice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (icon, color) = if self.is_error {
            (IconName::CircleAlert, cx.theme().danger)
        } else {
            (IconName::TriangleAlert, cx.theme().warning)
        };
        h_flex()
            .id(self.id)
            .role(gpui_kit::Role::Alert)
            .aria_label(self.message.clone())
            .items_start()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(color.opacity(0.4))
            .bg(color.opacity(0.08))
            .child(
                // As tall as a line of text, so the two are centered.
                h_flex()
                    .h_5()
                    .flex_shrink_0()
                    .child(Icon::new(icon).size_4().text_color(color)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .gap_2()
                    .text_sm()
                    .child(div().w_full().child(self.message))
                    .children(self.action),
            )
    }
}
