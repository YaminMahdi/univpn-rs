//! The window's shape: a panel that hangs from the system bar next to the tray
//! icon, or a small ordinary window where the desktop has no such thing.

use gpui_kit::{
    App, Bounds, Pixels, Point, Size, Window, WindowBounds, WindowKind, WindowOptions,
    component::TitleBar,
    layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
    point, px, size,
};

/// What is visible, without the shadow around it.
const SIZE: Size<Pixels> = size(px(360.), px(480.));
/// The room GPUI Component keeps on each side for the window's shadow.
const SHADOW: Pixels = px(20.);
/// The distance to a screen edge that has no bar.
const GAP: Pixels = px(8.);
const THICKEST_BAR: Pixels = px(64.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Attached to the bar. It goes away when something else gets the focus.
    Panel,
    /// Placed and closed by the user.
    Window,
}

/// Whether the display server could attach a panel. Only trying tells for sure.
pub fn may_attach(cx: &App) -> bool {
    cx.compositor_name() == "Wayland"
}

impl Shape {
    /// `icon` is where the tray icon was last clicked, on the whole desktop.
    pub fn options(self, icon: Option<Point<Pixels>>, cx: &App) -> WindowOptions {
        let options = WindowOptions {
            app_id: Some("univpn".into()),
            ..TitleBar::window_options()
        };
        match self {
            Self::Window => WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, SIZE, cx)),
                window_min_size: Some(size(px(320.), px(360.))),
                ..options
            },
            Self::Panel => {
                let displays = cx.displays();
                let display = icon.and_then(|icon| {
                    displays
                        .iter()
                        .find(|display| display.bounds().contains(&icon))
                });
                let place = match (icon, display.or(displays.first())) {
                    (Some(icon), Some(display)) => Place::beside(icon, display.bounds()),
                    _ => Place::default(),
                };
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Point::default(),
                        SIZE,
                    ))),
                    display_id: display.map(|display| display.id()),
                    is_resizable: false,
                    kind: WindowKind::LayerShell(LayerShellOptions {
                        namespace: "univpn".into(),
                        layer: Layer::Top,
                        anchor: place.anchor,
                        margin: Some(place.margin()),
                        keyboard_interactivity: KeyboardInteractivity::OnDemand,
                        ..Default::default()
                    }),
                    ..options
                }
            }
        }
    }

    /// Call this before the window is first drawn.
    pub fn prepare(self, window: &mut Window) {
        if self == Self::Panel {
            // GPUI adds the shadow to the size the compositor grants.
            window.set_client_inset(SHADOW);
            // The shadow lies over the bar, whose icons still need the clicks.
            let visible = Bounds::new(point(SHADOW, SHADOW), SIZE);
            window.set_input_region(Some(&[visible]));
        }
    }
}

/// The corner of the screen the panel keeps to, and its distance from there.
/// The compositor adds the bar's own size.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    anchor: Anchor,
    x: Pixels,
    y: Pixels,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            anchor: Anchor::TOP | Anchor::RIGHT,
            x: GAP,
            y: px(0.),
        }
    }
}

impl Place {
    /// Centered on the icon, against the edge of the screen it is nearest to.
    ///
    /// Distances count from the nearer side: with fractional scaling GPUI
    /// reports a screen smaller than it is, and this way the panel still ends
    /// up at that side instead of away from it.
    fn beside(icon: Point<Pixels>, screen: Bounds<Pixels>) -> Self {
        let from_start = icon - screen.origin;
        let from_end = point(screen.right() - icon.x, screen.bottom() - icon.y);
        let is_right = from_end.x < from_start.x;
        let is_bottom = from_end.y < from_start.y;
        let nearest = Point {
            x: from_start.x.min(from_end.x),
            y: from_start.y.min(from_end.y),
        };
        // In a corner both are near; there, a bar along the top or bottom wins.
        let is_in_side_bar = nearest.y > THICKEST_BAR && nearest.x < nearest.y;
        let centered = |distance: Pixels, side: Pixels| (distance - side / 2.).max(GAP);
        let (x, y) = if is_in_side_bar {
            (px(0.), centered(nearest.y, SIZE.height))
        } else {
            (centered(nearest.x, SIZE.width), px(0.))
        };
        let horizontal = if is_right {
            Anchor::RIGHT
        } else {
            Anchor::LEFT
        };
        let vertical = if is_bottom {
            Anchor::BOTTOM
        } else {
            Anchor::TOP
        };
        Self {
            anchor: horizontal | vertical,
            x,
            y,
        }
    }

    /// Top, right, bottom and left. The compositor places the visible size,
    /// but by the corner where the shadow starts.
    fn margin(self) -> (Pixels, Pixels, Pixels, Pixels) {
        (
            self.y - SHADOW,
            self.x + SHADOW,
            self.y + SHADOW,
            self.x - SHADOW,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Size<Pixels> = size(px(1920.), px(1080.));

    fn beside(x: f32, y: f32) -> Place {
        let origin = point(px(100.), px(50.));
        Place::beside(origin + point(px(x), px(y)), Bounds::new(origin, SCREEN))
    }

    fn place(anchor: Anchor, x: f32, y: f32) -> Place {
        let (x, y) = (px(x), px(y));
        Place { anchor, x, y }
    }

    #[test]
    fn the_panel_hangs_from_the_bar_under_the_icon() {
        let (top, bottom) = (Anchor::TOP, Anchor::BOTTOM);
        let (left, right) = (Anchor::LEFT, Anchor::RIGHT);
        assert_eq!(beside(1600., 20.), place(top | right, 140., 0.));
        assert_eq!(beside(1600., 1060.), place(bottom | right, 140., 0.));
        assert_eq!(beside(500., 20.), place(top | left, 320., 0.));
        assert_eq!(beside(20., 700.), place(bottom | left, 0., 140.));
    }

    #[test]
    fn the_panel_stays_on_the_screen() {
        let corner = Anchor::TOP | Anchor::RIGHT;
        assert_eq!(beside(1890., 20.), place(corner, 8., 0.));
        assert_eq!(beside(1910., 20.), place(corner, 8., 0.));
        // Past a screen that is reported too small.
        assert_eq!(beside(2500., 20.), place(corner, 8., 0.));
    }
}
