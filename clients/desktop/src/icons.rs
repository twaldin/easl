//! The app's own icons: one 16-unit grid, one stroke, round ends. GPUI draws each once per size into
//! its atlas, and colors that copy as it draws.
use super::Pixels;
use crate::palette::rgb;
use gpui::{Canvas, SharedString, TransformationMatrix, canvas, prelude::*};

#[derive(Clone, Copy, Hash)]
pub(super) struct Icon {
    name: &'static str,
    svg: &'static str,
}

macro_rules! icons {
    ($($name:ident = $shape:literal;)+) => {
        $(pub(super) const $name: Icon = Icon {
            name: concat!("icon/", stringify!($name)),
            svg: concat!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16" "##,
                r##"fill="none" stroke="#000" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round">"##,
                $shape, "</svg>",
            ),
        };)+
        #[cfg(test)]
        const ALL: &[Icon] = &[$($name),+];
    };
}

icons! {
    MENU = r#"<path d="M3 3.5h10M3 7.5h10M3 11.5h10"/>"#;
    PLUS = r#"<path d="M7.5 3v9M3 7.5h9"/>"#;
    MINUS = r#"<path d="M3 7.5h9"/>"#;
    CLOSE = r#"<path d="M4.5 4.5l7 7M11.5 4.5l-7 7"/>"#;
    CHECK = r#"<path d="M3.5 8.5l3 3 6-7"/>"#;
    UP = r#"<path d="M4.5 9.75L8 6.25l3.5 3.5"/>"#;
    DOWN = r#"<path d="M4.5 6.25L8 9.75l3.5-3.5"/>"#;
    RIGHT = r#"<path d="M6.25 4.5L9.75 8l-3.5 3.5"/>"#;
    PANEL_RIGHT = r#"<rect x="2.5" y="3.5" width="11" height="9" rx="2"/><path d="M9.5 3.5v9"/>"#;
    PANEL_LEFT = r#"<rect x="2.5" y="3.5" width="11" height="9" rx="2"/><path d="M6.5 3.5v9"/>"#;
    HOST = r#"<rect x="2.5" y="3.5" width="11" height="7" rx="1.5"/><path d="M5.5 13.5h5"/>"#;
    SEARCH = r#"<circle cx="7" cy="7" r="4"/><path d="M10 10l3.25 3.25"/>"#;
    FIT = r#"<path d="M3 6V4.5A1.5 1.5 0 0 1 4.5 3H6M10 3h1.5A1.5 1.5 0 0 1 13 4.5V6M13 10v1.5a1.5 1.5 0 0 1-1.5 1.5H10M6 13H4.5A1.5 1.5 0 0 1 3 11.5V10"/>"#;
    RECENT = r#"<circle cx="8" cy="8" r="5.5"/><path d="M8 5v3.25l2.25 1.25"/>"#;
    RESTART = r#"<path d="M13 8a5 5 0 1 1-1.6-3.65L13 5.8M13 2.8v3h-3"/>"#;
    PLAY = r##"<path d="M5.5 3.75v8.5L12 8z" fill="#000"/>"##;

    SELECT = r##"<path d="M3.75 3.25l8.75 3.6-3.65 1.5-1.5 3.65z" fill="#000"/>"##;
    MOVE = r#"<path d="M7.5 2v11M2 7.5h11M5.75 3.75L7.5 2l1.75 1.75M5.75 11.25L7.5 13l1.75-1.75M3.75 5.75L2 7.5l1.75 1.75M11.25 5.75L13 7.5l-1.75 1.75"/>"#;
    RECTANGLE = r#"<rect x="2.5" y="3.5" width="11" height="9" rx="1.5"/>"#;
    ELLIPSE = r#"<circle cx="8" cy="8" r="5.25"/>"#;
    ARROW = r#"<path d="M3.5 12.5l9-9M6.25 3.5h6.25v6.25"/>"#;
    TEXT = r#"<path d="M3.5 5V3.5h8V5M7.5 3.5v9M5.75 12.5h3.5"/>"#;
    DRAW = r#"<path d="M10.9 2.9a1.55 1.55 0 0 1 2.2 2.2l-7.6 7.6-2.9.7.7-2.9zM9.4 4.4l2.2 2.2"/>"#;
    FILL_NONE = r#"<rect x="3.5" y="3.5" width="9" height="9" rx="2"/>"#;
    FILL_SEMI = r##"<rect x="3.5" y="3.5" width="9" height="9" rx="2"/><path d="M8 3.5v9H5.5a2 2 0 0 1-2-2v-5a2 2 0 0 1 2-2z" fill="#000"/>"##;
    FILL_SOLID = r##"<rect x="3.5" y="3.5" width="9" height="9" rx="2" fill="#000"/>"##;

    // What kind of tile it is.
    TERMINAL = r#"<path d="M3.5 4.5L7 8l-3.5 3.5M8.5 11.5h4"/>"#;
    NOTE = r#"<path d="M9.5 2.5H5a1.5 1.5 0 0 0-1.5 1.5v8A1.5 1.5 0 0 0 5 13.5h6a1.5 1.5 0 0 0 1.5-1.5V5.5zM6 8.5h4M6 11h2.5"/>"#;
    CODE = r#"<path d="M5.5 4.5L2 8l3.5 3.5M10.5 4.5L14 8l-3.5 3.5"/>"#;
    CHANGES = r#"<path d="M8 2.5v7M4.5 6h7M4.5 13h7"/>"#;
    GLOBE = r#"<circle cx="8" cy="8" r="5.5"/><path d="M2.5 8h11M8 2.5c3 3.2 3 7.8 0 11M8 2.5c-3 3.2-3 7.8 0 11"/>"#;
    PAGE = r#"<rect x="2.5" y="3.5" width="11" height="9" rx="2"/><path d="M2.5 6.5h11"/>"#;
    IMAGE = r#"<rect x="2.5" y="3.5" width="11" height="9" rx="2"/><path d="M3 11.5l3.2-3.2 4.2 4.2M9.2 10.8l1.6-1.6 2.6 2.6"/>"#;
    VIDEO = r##"<rect x="2.5" y="3.5" width="11" height="9" rx="2"/><path d="M6.75 6v4L10 8z" fill="#000"/>"##;
    DIAGRAM = r#"<rect x="2.5" y="2.5" width="4.5" height="4.5" rx="1"/><rect x="9" y="9" width="4.5" height="4.5" rx="1"/><path d="M4.75 7v2.75a1.5 1.5 0 0 0 1.5 1.5H9"/>"#;
    QUESTION = r#"<circle cx="8" cy="8" r="5.5"/><path d="M6.4 6.4a1.65 1.65 0 1 1 2.4 1.5c-.6.3-.8.6-.8 1.1M8 11.1v.05"/>"#;
    GROUP = r#"<rect x="2.5" y="2.5" width="8" height="8" rx="1.5"/><path d="M13.5 6v6a1.5 1.5 0 0 1-1.5 1.5H6"/>"#;

    // What else Go to finds.
    BOARD = r#"<rect x="2.5" y="2.5" width="11" height="11" rx="2"/><path d="M2.5 6.5h11M6.5 6.5v7"/>"#;
    FOLDER = r#"<path d="M2.5 5A1.5 1.5 0 0 1 4 3.5h2.5L8 5h4a1.5 1.5 0 0 1 1.5 1.5V11a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 11z"/>"#;
    SYMBOL = r#"<path d="M6.5 3.25c-1.6 0-2 .6-2 1.75v1.25C4.5 7.25 4 8 3 8c1 0 1.5.75 1.5 1.75V11c0 1.15.4 1.75 2 1.75M9.5 3.25c1.6 0 2 .6 2 1.75v1.25C11.5 7.25 12 8 13 8c-1 0-1.5.75-1.5 1.75V11c0 1.15-.4 1.75-2 1.75"/>"#;

    // How a row of the work panel is doing, each told apart by its shape as well.
    NEEDS_YOU = r##"<circle cx="8" cy="8" r="3.5" fill="#000"/>"##;
    WORKING = r#"<path d="M8 3.5a4.5 4.5 0 1 1-4.28 3.1"/>"#;
    WAITING = r#"<circle cx="8" cy="8" r="4.5"/>"#;
    READY = r##"<path d="M8 4l4 4-4 4-4-4z" fill="#000"/>"##;
    FAILED = r#"<path d="M4.75 4.75l6.5 6.5M11.25 4.75l-6.5 6.5"/>"#;
    IDLE = r##"<circle cx="8" cy="8" r="1.25" fill="#000"/>"##;
}

impl Icon {
    pub(super) fn svg(self) -> &'static str {
        self.svg
    }

    /// The icon in a square of `side`, in a color of the palette.
    pub(super) fn draw(self, side: Pixels, color: u32) -> Canvas<()> {
        canvas(|_, _, _| {}, move |bounds, (), window, cx| {
            let name = SharedString::new_static(self.name);
            // An icon that cannot be drawn leaves its place empty, as the tests of its shape would have said.
            let _ = window.paint_svg(bounds, name, Some(self.svg.as_bytes()), TransformationMatrix::unit(), rgb(color).into(), cx);
        })
        .flex_none()
        .size(side)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_draws_something() {
        let svg = gpui::SvgRenderer::new(std::sync::Arc::new(()));
        for icon in ALL {
            let image = svg.render_single_frame(icon.svg.as_bytes(), 1.).unwrap_or_else(|error| panic!("{}: {error}", icon.name));
            assert!(image.as_bytes(0).unwrap().as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0xc0), "{} is empty", icon.name);
        }
    }
}
