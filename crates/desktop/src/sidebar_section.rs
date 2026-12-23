use gpui_kit::{
    App, ElementId, IntoElement, ParentElement, Styled, Window,
    component::{
        Collapsible,
        sidebar::{SidebarGroup, SidebarItem},
    },
    div,
};

/// A sidebar group with room below it, which sets it apart from the next one.
#[derive(Clone)]
pub struct SidebarSection<E: SidebarItem + 'static>(pub SidebarGroup<E>);

impl<E: SidebarItem> Collapsible for SidebarSection<E> {
    fn is_collapsed(&self) -> bool {
        self.0.is_collapsed()
    }

    fn collapsed(self, collapsed: bool) -> Self {
        Self(self.0.collapsed(collapsed))
    }
}

impl<E: SidebarItem> SidebarItem for SidebarSection<E> {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        div().pb_4().child(self.0.render(id, window, cx))
    }
}
