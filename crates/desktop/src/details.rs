use gpui_kit::{
    AnyElement, App, IntoElement, ParentElement as _, Rems, Styled as _,
    component::{ActiveTheme as _, Sizable as _, description_list::DescriptionList},
    div,
};

/// Facts under each other, their names quieter than their values.
pub fn details<const N: usize>(
    label_width: Rems,
    facts: [(&'static str, AnyElement); N],
    cx: &App,
) -> impl IntoElement + use<N> {
    let list = DescriptionList::new()
        .columns(1)
        .label_width(label_width)
        .bordered(false)
        .small();
    let list = facts.into_iter().fold(list, |list, (name, value)| {
        let name = div()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(name)
            .into_any_element();
        list.item(name, value, 1)
    });
    div().text_xs().child(list)
}
