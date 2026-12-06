mod config;
mod input;

use std::{path::PathBuf, time::Duration};

use config::{Action, Chord, Dock, Store, Theme, Tool, emit};
use gpui::{
    App, AppContext, Bounds, ClickEvent, Context, CursorStyle, Div, Entity, FocusHandle,
    InteractiveElement, IntoElement, KeyDownEvent, Modifiers, MouseButton, ParentElement, Render,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Window, WindowBounds,
    WindowOptions, div, prelude::FluentBuilder, px, rgb, size,
};
use input::Draft;
use serde_json::json;

struct Board {
    store: Store,
    draft: Entity<Draft>,
    board_focus: FocusHandle,
    tool: Tool,
    status: String,
    last_prompt: Option<SharedString>,
}

impl Board {
    fn new(mut store: Store, cx: &mut Context<Self>) -> Self {
        let status = store
            .poll()
            .unwrap_or_else(|| format!("Loaded {}", store.revision()));
        let theme = store.bundle().theme;
        let draft =
            cx.new(|cx| Draft::new(cx, rgb(theme.text.0).into(), rgb(theme.muted.0).into()));
        cx.spawn(async |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                if this
                    .update(cx, |board, cx| {
                        if let Some(status) = board.store.poll() {
                            board.status = status;
                            board.restyle(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            store,
            draft,
            board_focus: cx.focus_handle(),
            tool: Tool::Select,
            status,
            last_prompt: None,
        }
    }

    fn restyle(&self, cx: &mut Context<Self>) {
        let theme = self.store.bundle().theme;
        self.draft.update(cx, |draft, cx| {
            draft.restyle(rgb(theme.text.0).into(), rgb(theme.muted.0).into(), cx)
        });
        cx.notify();
    }

    fn submit(&mut self, via: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.draft.update(cx, |draft, cx| draft.take(window, cx)) {
            emit(
                json!({"event": "composer.sent", "text": text, "via": via, "active": self.store.revision()}),
            );
            self.last_prompt = Some(text.into());
            cx.notify();
        }
    }

    fn composer_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let chord = self.store.bundle().chord();
        let modifiers = match chord {
            Chord::Enter => Modifiers::default(),
            Chord::CtrlEnter => Modifiers {
                control: true,
                ..Modifiers::default()
            },
            Chord::CtrlShiftEnter => Modifiers {
                control: true,
                shift: true,
                ..Modifiers::default()
            },
        };
        if event.keystroke.key == "enter"
            && event.keystroke.modifiers == modifiers
            && !event.is_held
            && self.draft.read(cx).focus.is_focused(window)
        {
            cx.stop_propagation();
            self.submit(chord.label(), window, cx);
        }
    }

    fn action(&mut self, action: Action, cx: &mut Context<Self>) {
        match action {
            Action::SelectTool { tool } => {
                self.tool = tool;
                emit(
                    json!({"event": "board.tool.selected", "tool": tool, "active": self.store.revision()}),
                );
                cx.notify();
            }
        }
    }

    fn reset(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        match self.store.reset() {
            Ok(()) => {
                self.tool = Tool::Select;
                self.status = "Reset to stock. Draft files kept.".into();
                self.restyle(cx);
            }
            Err(reason) => {
                self.status = format!("Reset failed: {reason}");
                emit(json!({"event": "reset.failed", "reason": reason}));
                cx.notify();
            }
        }
    }

    fn composer(&self, theme: Theme, cx: &Context<Self>) -> Div {
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .h(px(64.))
            .rounded(px(f32::from(theme.composer_radius)))
            .bg(rgb(theme.surface.0))
            .on_key_down(cx.listener(Self::composer_key))
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(theme.accent.0))
                    .child("PROMPT"),
            )
            .child(self.draft.clone())
            .child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(theme.muted.0))
                    .child(self.store.bundle().chord().label()),
            )
            .child(
                button("send", "Send", theme, true)
                    .on_click(cx.listener(|this, _, window, cx| this.submit("button", window, cx))),
            )
    }

    fn board(&self, theme: Theme, cx: &Context<Self>) -> impl IntoElement {
        let bundle = self.store.bundle();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .rounded(px(12.))
            .bg(rgb(theme.board.0))
            .track_focus(&self.board_focus)
            .cursor(match self.tool {
                Tool::Select => CursorStyle::Arrow,
                _ => CursorStyle::Crosshair,
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| this.board_focus.focus(window, cx)),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .px_5()
                    .h(px(54.))
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme.muted.0))
                            .child("BOARD / 01"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(theme.accent.0))
                            .child(format!("Tool: {}", self.tool.label())),
                    ),
            )
            .child(div().px_5().pt_2().text_2xl().child("Sketch board"))
            .child(
                div()
                    .px_5()
                    .pt_1()
                    .text_sm()
                    .text_color(rgb(theme.muted.0))
                    .child("Synthetic board. No server or real data."),
            )
            .child(
                div().flex().gap_3().px_5().pt_5().children([
                    tile(
                        theme,
                        "NOTE",
                        "Draft the plan",
                        "Keep the board in view while you write.".into(),
                    ),
                    tile(
                        theme,
                        "LOCAL INBOX",
                        "Last submitted prompt",
                        self.last_prompt
                            .clone()
                            .unwrap_or_else(|| "Nothing sent yet.".into()),
                    ),
                ]),
            )
            .when_some(bundle.palette(), |board, palette| {
                board.child(
                    div()
                        .absolute()
                        .right_5()
                        .bottom_5()
                        .p_3()
                        .rounded(px(12.))
                        .bg(rgb(theme.surface.0))
                        .child(
                            div()
                                .pb_2()
                                .text_sm()
                                .text_color(rgb(theme.accent.0))
                                .child(palette.title.clone()),
                        )
                        .child(div().grid().grid_cols(3).gap_2().min_w(px(264.)).children(
                            palette.buttons.iter().enumerate().map(|(i, item)| {
                                let action @ Action::SelectTool { tool } = item.action;
                                button(("tool", i), item.label.clone(), theme, tool == self.tool)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.action(action, cx)),
                                    )
                            }),
                        )),
                )
            })
    }
}

impl Render for Board {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.store.bundle().theme;
        let content = div().flex().flex_col().flex_1().min_h_0().gap_3();
        let (composer, board) = (self.composer(theme, cx), self.board(theme, cx));
        div()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(rgb(0x101216))
            .text_color(rgb(theme.text.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(38.))
                    .flex_none()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_4()
                            .child(
                                div()
                                    .text_lg()
                                    .text_color(rgb(0xF3F5F7))
                                    .child("easl / mods"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0xC5CBD2))
                                    .child(format!("Active: {}", self.store.revision())),
                            ),
                    )
                    .child(
                        button(
                            "reset",
                            "Reset chrome",
                            Theme {
                                board: config::Color(0x2D333C),
                                text: config::Color(0xF3F5F7),
                                ..theme
                            },
                            false,
                        )
                        .on_click(cx.listener(Self::reset)),
                    ),
            )
            .child(match self.store.bundle().dock() {
                Dock::Top => content.child(composer).child(board),
                Dock::Bottom => content.child(board).child(composer),
            })
            .child(
                div()
                    .h(px(23.))
                    .flex_none()
                    .truncate()
                    .text_sm()
                    .text_color(rgb(0xC5CBD2))
                    .child(self.status.clone()),
            )
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    theme: Theme,
    selected: bool,
) -> Stateful<Div> {
    let (bg, fg) = if selected {
        (theme.accent, theme.board)
    } else {
        (theme.board, theme.text)
    };
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(34.))
        .px_3()
        .rounded(px(6.))
        .bg(rgb(bg.0))
        .text_color(rgb(fg.0))
        .text_sm()
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .active(|style| style.opacity(0.7))
        .child(div().truncate().child(label.into()))
}

fn tile(theme: Theme, kind: &'static str, title: &'static str, detail: SharedString) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w(px(300.))
        .min_w_0()
        .h(px(112.))
        .rounded(px(10.))
        .bg(rgb(theme.surface.0))
        .p_3()
        .child(div().text_xs().text_color(rgb(theme.accent.0)).child(kind))
        .child(div().text_lg().child(title))
        .child(
            div()
                .truncate()
                .text_sm()
                .text_color(rgb(theme.muted.0))
                .child(detail),
        )
}

fn main() -> Result<(), String> {
    let home = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("usage: easl-mods-spike /absolute/path/to/scratch-config-home")?;
    let store = Store::open(home.join("easl-next-mods"))?;
    gpui_platform::application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1000.), px(650.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(680.), px(540.))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("easl mods spike");
                let app = cx.new(|cx| Board::new(store, cx));
                window.activate_window();
                app
            },
        )
        .expect("open spike window");
        emit(json!({"event": "window.opened"}));
    });
    Ok(())
}
