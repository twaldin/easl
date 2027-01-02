use crate::answering::{
    Act, Answering, Keys, PasteTarget, Pasted, Place, View, explain, typed_key,
};
use crate::clipboard;
use crate::ink::{self, InkTiles, ink_mark, tiny};
#[cfg(target_os = "linux")]
use crate::keyboard::X11Keys;
use crate::palette::{
    ACCENT, BOARD, ERROR, ERROR_SURFACE, FOCUS_RING, HAIRLINE, HEADER, HIGHLIGHT, INK, MUTED, OUTLINE,
    PANEL, STALE, TILE, drawing_color, rgb, tint,
};
use crate::settings::{self, Side};
use crate::text_input::{self, Composing, TextInput};
use crate::{Launch, Source};
#[cfg(target_os = "linux")]
use x11rb::errors::ConnectionError;
#[path = "agent_calls.rs"]
mod agent_calls;
#[path = "app_menu.rs"]
mod app_menu;
#[path = "attention.rs"]
mod attention;
#[path = "notifications.rs"]
mod notifications;
#[path = "browser_chrome.rs"]
mod browser_chrome;
#[path = "callouts.rs"]
mod callouts;
#[path = "draws_on.rs"]
mod draws_on;
#[path = "scroll_bars.rs"]
mod scroll_bars;
#[path = "mod_chrome.rs"]
mod mod_chrome;
#[path = "mod_controls.rs"]
mod mod_controls;
#[path = "settings_window.rs"]
mod settings_window;
#[path = "footer.rs"]
mod footer;
#[path = "icons.rs"]
mod icons;
#[path = "style.rs"]
mod style;
#[path = "shortcuts_config.rs"]
mod shortcuts_config;
#[path = "board_tabs.rs"]
mod board_tabs;
#[path = "board_picture.rs"]
mod board_picture;
#[path = "board_view.rs"]
mod board_view;
#[path = "browser_dialog.rs"]
mod browser_dialog;
#[path = "browser_host.rs"]
mod browser_host;
#[path = "browser_input.rs"]
mod browser_input;
#[path = "browser_tiles.rs"]
mod browser_tiles;
#[path = "browser_upload.rs"]
mod browser_upload;
#[path = "browser_verbs.rs"]
mod browser_verbs;
#[path = "canvas_clipboard.rs"]
mod canvas_clipboard;
#[path = "canvas_edit.rs"]
mod canvas_edit;
#[path = "captions.rs"]
mod captions;
#[path = "changes_actions.rs"]
mod changes_actions;
#[path = "changes_rows.rs"]
mod changes_rows;
#[path = "changes_tiles.rs"]
mod changes_tiles;
#[path = "close_tiles.rs"]
mod close_tiles;
#[path = "code_tiles.rs"]
mod code_tiles;
#[path = "code_syntax.rs"]
mod code_syntax;
#[path = "content_links.rs"]
mod content_links;
#[path = "context_menu.rs"]
mod context_menu;
#[path = "menu.rs"]
mod menu;
#[path = "mentions.rs"]
mod mentions;
#[path = "worktrees.rs"]
mod worktrees;
#[path = "host_menu.rs"]
mod host_menu;
#[path = "edit_here.rs"]
mod edit_here;
#[path = "export.rs"]
mod export;
#[path = "drawing_toolbar.rs"]
mod drawing_toolbar;
#[path = "composer.rs"]
mod composer;
#[path = "confirm.rs"]
mod confirm;
#[path = "connect.rs"]
mod connect;
pub(crate) use connect::atomic_private_write;
pub(crate) use connect::config_dir;
#[path = "file_open.rs"]
mod file_open;
#[path = "fit.rs"]
mod fit;
#[path = "following.rs"]
mod following;
#[path = "find.rs"]
mod find;
#[path = "get_around.rs"]
mod get_around;
#[path = "graph_tiles.rs"]
mod graph_tiles;
#[path = "image_tiles.rs"]
mod image_tiles;
#[path = "file_watch.rs"]
mod file_watch;
#[path = "inspector.rs"]
mod inspector;
#[path = "lifecycle.rs"]
mod lifecycle;
#[path = "miniature.rs"]
pub(crate) mod miniature;
#[path = "nav_history.rs"]
mod nav_history;
#[path = "kept_tiles.rs"]
mod kept_tiles;
#[path = "overview.rs"]
mod overview;
#[path = "placement.rs"]
mod placement;
#[path = "question.rs"]
mod question;
#[path = "point_at.rs"]
mod point_at;
#[path = "question_text.rs"]
mod question_text;
#[path = "view_render.rs"]
mod view_render;
#[path = "walkthrough.rs"]
mod walkthrough;
#[path = "note_editor.rs"]
mod note_editor;
#[path = "note_markdown.rs"]
mod note_markdown;
#[path = "note_math.rs"]
mod note_math;
#[path = "note_mermaid.rs"]
mod note_mermaid;
#[path = "note_style.rs"]
mod note_style;
#[path = "note_text.rs"]
mod note_text;
#[path = "note_tiles.rs"]
mod note_tiles;
#[path = "scene_chrome.rs"]
mod scene_chrome;
#[path = "surface_host.rs"]
mod surface_host;
#[path = "switcher.rs"]
mod switcher;
#[path = "code_nav.rs"]
mod code_nav;
#[path = "call_graphs.rs"]
mod call_graphs;
#[path = "code_search.rs"]
mod code_search;
#[path = "terminal_view.rs"]
mod terminal_view;
#[path = "text_measure.rs"]
mod text_measure;
#[path = "text_page.rs"]
mod text_page;
#[path = "tile_bar.rs"]
mod tile_bar;
#[path = "tile_frame.rs"]
mod tile_frame;
#[path = "tile_notice.rs"]
mod tile_notice;
#[path = "tile_zoom.rs"]
mod tile_zoom;
#[path = "update.rs"]
pub(crate) mod update;
#[path = "web_engine.rs"]
mod web_engine;
#[path = "web_files.rs"]
mod web_files;
#[path = "web_message.rs"]
mod web_message;
#[path = "web_page.rs"]
mod web_page;
#[path = "web_pictures.rs"]
mod web_pictures;
#[path = "web_tiles.rs"]
mod web_tiles;
#[path = "work_panel.rs"]
mod work_panel;
#[path = "zoom_text.rs"]
pub(crate) mod zoom_text;
use miniature::{Miniatures, Spot};
use kept_tiles::{Draws, KeptTiles};
use overview::{Bar, Contents, Face, Needs, Overview};
use board_view::{BoardView, Bounds as PaintBounds, Paint, paint_order};
use browser_tiles::Browsers;
use canvas_edit::{
    Aim, Draft as DrawingDraft, Drag, DrawGesture, Edits, Finished, Freehand, Gesture, GroupCommand,
    Handle, Lasso, Moves, Pointer, Polygon, Replay, Selection, ShapeTool, Tool, movable, resizable,
};
use changes_tiles::{ChangesTiles, Layout as ChangesLayout};
use code_tiles::{CodeInput, CodeTiles, Layout as CodeLayout};
use connect::Connection;
use easl_desktop::{
    Answers, Ask, BoardObject, BoardTarget, BoardUpdate, Body, BodyFont, Camera, DrawingStyle, Edit,
    Fill, Follower, Frame, Host, Kind, Link, OpenBoard, Reroute, Scene, ShapeKind, TransportError,
    read_reply,
};
use find::Find;
use following::Following;
use graph_tiles::GraphTiles;
use gpui::{
    AnyElement, App, Bounds, Canvas, Context, Corners, Div, Edges, Entity, FocusHandle,
    MouseButton, MouseDownEvent, MouseUpEvent, PathBuilder, Pixels, Point, Render, RenderImage,
    SharedString, Subscription, Task, Window, div, prelude::*, px, LineCap, LineJoin, PathStyle, StrokeOptions, };
use image_tiles::{Art as ImageArt, Images};
use inspector::Inspection;
use note_editor::input_handler;
use shortcuts_config::{Action, Shortcuts};
use note_tiles::{Layout as NoteLayout, NoteTiles};
use std::borrow::Cow;
use std::cell::OnceCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use switcher::Switcher;
use terminal_view::Terminals;
use zoom_text::ZoomText;

const FOOTER: f64 = 44.;
/// From this zoom up a tile takes clicks, scrolling and typing, and an arrow shows its caption. Below it, a
/// tile looks the same, but most of the time what shows is a picture of it: a frame has many.
pub(crate) const BODY_ZOOM: f64 = 0.35;
/// A tile header's height at 100%: the height of a tile's title bar on macOS.
const TILE_HEADER: f64 = 26.;
/// A group's title band, in board units: the group's to click, drag, or draw a marquee across.
const GROUP_HEADER: f64 = 32.;
/// The size of a tile's title at 100%, and the least it is on screen while its header holds it.
const TILE_TITLE: f32 = 13.;
const LEAST_TITLE: f32 = 11.;
/// The size of what a title bar says beside the title, at 100%.
const DETAIL: f32 = 11.;
/// The space above a tile's preview, and the height of its one line, at 100%.
const PREVIEW_GAP: f64 = 6.;
const PREVIEW_LINE: f64 = 16.;
/// The least height at 100% that holds a tile's header and its whole preview line inside its 1 px
/// edge. A shorter tile leaves the preview out rather than show part of it.
const PREVIEW_HEIGHT: f64 = 1. + TILE_HEADER + PREVIEW_GAP + PREVIEW_LINE + 1.;
/// How far the wheel turns, in pixels, for a board twice as large: three notches, as in the Mac app.
const ZOOM_DOUBLED: f64 = 144.;
/// The most rows of body text under a tile's header.
const BODY_ROWS: usize = 40;
/// How long the two strokes of an arrow's head are at 100%, and how far each spreads from its line.
const ARROW_HEAD: f32 = 12.;
const HEAD_SPREAD: f32 = std::f32::consts::PI / 7.;
/// How far from an arrow's line a press still takes it, in screen pixels.
const ARROW_SLACK: f64 = 5.;
/// How far from an object an arrow's end still binds to it, in screen pixels: a release just short of
/// its edge means that object.
const ARROW_SNAP: f64 = 16.;
/// The shortest arrow on screen, from end to end, that shows a handle at each.
const LEAST_AIM: f64 = 24.;
/// The shortest segment that a caption sits on. A caption is as large on the board at every zoom.
const CAPTION_SEGMENT: f32 = 48.;
const CAPTION_HEIGHT: f64 = 20.;
const CAPTION_ROW: f32 = 18.;
const CAPTION_TEXT: f32 = 13.;
const CAPTION_WIDTH: f32 = 240.;
/// How far a caption's chip beside a segment sits off its line, as on the host: clear of the
/// head, which reaches 5.2 px to either side at 100%.
const CAPTION_CLEARANCE: f32 = 6.;

/// How wide the lines of a drawing are on a board at `zoom`: they scale with it, as on macOS, down to
/// the thinnest line that a display shows whole.
pub(crate) fn line_width(zoom: f64) -> f32 {
    (2. * zoom as f32).max(1.)
}

/// How far an arrow's head and line reach past its frame at `zoom`, in screen pixels.
pub(crate) fn arrow_reach(zoom: f64) -> f64 {
    8. * zoom.max(1.)
}

pub(crate) struct Viewer {
    config_dir: Option<PathBuf>,
    scene: Option<Scene>,
    board_view: OnceCell<BoardView>,
    miniatures: Miniatures,
    kept: KeptTiles,
    availability: Availability,
    /// The host has not answered the link for a while.
    late: bool,
    live: Option<Follower>,
    terminals: Terminals,
    images: Images,
    browsers: Browsers,
    web: web_tiles::WebTiles,
    pictures: web_pictures::Pictures,
    browser_chrome: browser_chrome::Chrome,
    code: CodeTiles,
    file_titles: worktrees::FileTitles,
    point: point_at::PointAt,
    code_input: CodeInput,
    code_nav: code_nav::CodeNav,
    changes: ChangesTiles,
    review: changes_actions::Review,
    notes: NoteTiles,
    graphs: GraphTiles,
    target: BoardTarget,
    connection: Connection,
    lifecycle: lifecycle::Lifecycle,
    host: Option<Host>,
    switcher: Option<Switcher>,
    find: Option<Find>,
    board_files: find::BoardFiles,
    composer: composer::Composer,
    inspector: Option<Inspection>,
    /// A press dismissed a dialog or chose from it: the second press of its double click, which
    /// may land on the board, does nothing.
    overlay_click: bool,
    /// Sends the answers that the user confirms, over the live link.
    answers: Option<Answers>,
    /// Counts the links the viewer has made, so that an answer knows which link it went over.
    link: u64,
    updates: Option<Task<()>>,
    update: update::Updates,
    camera: Camera,
    board_tabs: board_tabs::BoardTabs,
    agent_calls: agent_calls::AgentCalls,
    notifications: notifications::Notifications,
    navigation: nav_history::History,
    attention: attention::Attention,
    walk: walkthrough::Walk,
    tile_bar: tile_bar::TileBar,
    mod_chrome: mod_chrome::ModChrome,
    mods_subscription: Option<gpui::Subscription>,
    link_notice: Option<(String, &'static str)>,
    reveal: Option<scene_chrome::Reveal>,
    selection: Selection,
    entered_group: Option<String>,
    canvas_paste: canvas_clipboard::CanvasPaste,
    /// The work panel, and whether it has the keys. `drawer_cursor` is its highlighted row if that is
    /// a question of the shown board.
    work: work_panel::Work,
    drawer: bool,
    drawer_cursor: Option<String>,
    /// The answers being composed or sent, and where the keys that compose them go.
    answering: Answering,
    questions: question::Questions,
    keyboard: FocusHandle,
    shortcuts: Shortcuts,
    step_keys: StepKeys,
    menu: Option<menu::Menu>,
    /// How many menus have opened, which tells the pictures of one coming up from the next one's.
    menus_shown: u64,
    buttons: app_menu::Buttons,
    boards: host_menu::Boards,
    /// Where on the board an item of a context menu creates its tile.
    here: std::cell::Cell<Option<[f64; 2]>>,
    file_watch: file_watch::FileWatch,
    /// What this viewer leaves out, if it only draws pictures.
    picture: Option<board_picture::Picture>,
    /// The folder of the last save.
    saved_in: Option<PathBuf>,
    #[cfg(target_os = "macos")]
    menu_follow: bool,
    hide_board_chrome: bool,
    space_down: bool,
    tool: Tool,
    drawing_style: DrawingStyle,
    drag: Option<Drag>,
    edits: Edits,
    /// The tile whose title bar the pointer is in, or the tile itself where those are too small to read.
    hovered_title: Option<String>,
    wheel_zoom: Option<tile_zoom::WheelZoom>,
    bar: Option<scroll_bars::Hand>,
    zoom_clamp: Option<(Instant, f64)>,
    glide: Option<nav_history::Glide>,
    chrome_text: Option<ChromeTextSize>,
    diagonal_scroll: Option<bool>,
    lasso_selection: Option<bool>,
    zoom_preference_changed: bool,
    preferences_pending: Option<smol::channel::Receiver<()>>,
    preference_write: Option<smol::Task<()>>,
    settings_window: Option<settings_window::SettingsWindow>,
    desktop_reset: settings_window::DesktopReset,
    settings_watch: Option<Task<()>>,
    settings_reload: Option<smol::channel::Sender<()>>,
    setting_write: Option<Task<Vec<settings::Change>>>,
    setting_write_revision: u64,
    ink: InkTiles<Arc<RenderImage>>,
    /// How many scenes the viewer has shown: the ink's tiles are each scene's own.
    generation: u64,
    _window: Option<[Subscription; 2]>,
    /// The window's own record of its keys, on X11 with detectable auto-repeat: [`X11Keys`].
    #[cfg(target_os = "linux")]
    keys: Option<X11Keys>,
    /// Space's keycode while `keys` has it down: Space comes up there even when GPUI drops its
    /// release.
    #[cfg(target_os = "linux")]
    space_key: Option<u8>,
    prior_input: Option<SavedInput>,
    confirmation: Option<confirm::Confirmation>,
    /// A press of the middle button that may yet move the board.
    middle: Option<get_around::MiddlePress>,
    close_up: Option<get_around::CloseUp>,
    /// The tile that Tab came to last.
    tabbed: Option<String>,
    /// The notice that shows, and what ends it.
    notice_end: Option<(SharedString, Task<()>)>,
}

const ZOOM_PREFERENCE: &str = "allow-zoom-past-100";
const CHROME_TEXT_PREFERENCE: &str = "chrome-text-size";
const DIAGONAL_PREFERENCE: &str = "allow-diagonal-board-scrolling";
const LASSO_PREFERENCE: &str = "lasso-selection";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ChromeTextSize(usize);

impl ChromeTextSize {
    const LEVELS: [u16; 4] = [100, 115, 130, 150];

    fn from_percent(percent: u16) -> Option<Self> {
        Self::LEVELS.iter().position(|&level| level == percent).map(Self)
    }

    fn adjusted(self, action: Action) -> Self {
        Self(match action {
            Action::IncreaseChromeTextSize => (self.0 + 1).min(Self::LEVELS.len() - 1),
            Action::DecreaseChromeTextSize => self.0.saturating_sub(1),
            Action::ResetChromeTextSize => 0,
            _ => unreachable!(),
        })
    }

    fn percent(self) -> u16 {
        Self::LEVELS[self.0]
    }

    fn px(self, base: f32) -> Pixels {
        px(base * (f32::from(self.percent()) / 100.))
    }
}

#[derive(Clone, PartialEq, Eq)]
enum StepKeyId<'a> {
    Physical(u32),
    Named(Cow<'a, str>),
}

impl<'a> StepKeyId<'a> {
    fn new(code: Option<u32>, name: &'a str) -> Self {
        code.map_or(Self::Named(Cow::Borrowed(name)), Self::Physical)
    }
}

struct HeldTileStep {
    id: StepKeyId<'static>,
    key_up: StepKeyId<'static>,
    #[cfg(target_os = "linux")]
    x11_code: Option<u8>,
    action: Action,
    from_text: bool,
}

#[derive(Default)]
struct StepKeys {
    captured: Vec<StepKeyId<'static>>,
    picker: Vec<(StepKeyId<'static>, u64)>,
    tile_steps: Vec<HeldTileStep>,
}

impl StepKeys {
    fn contains(&self, id: &StepKeyId<'_>) -> bool {
        self.captured.contains(id)
    }

    fn capture(&mut self, id: StepKeyId<'_>) {
        let id = Self::owned(id);
        if !self.captured.contains(&id) {
            self.captured.push(id);
        }
    }

    fn clear(&mut self) {
        self.captured.clear();
        self.tile_steps.clear();
    }

    fn own_tile_step(&mut self, held: HeldTileStep) {
        self.tile_steps.retain(|entry| entry.id != held.id && entry.key_up != held.key_up);
        self.tile_steps.push(held);
    }

    fn tile_step(&self, id: &StepKeyId<'_>) -> Option<(Action, bool)> {
        self.tile_steps
            .iter()
            .find(|entry| entry.id == *id || entry.key_up == *id)
            .map(|entry| (entry.action, entry.from_text))
    }

    fn take_tile_step(&mut self, id: &StepKeyId<'_>) -> Option<HeldTileStep> {
        let i = self.tile_steps.iter().position(|entry| entry.id == *id || entry.key_up == *id)?;
        Some(self.tile_steps.swap_remove(i))
    }

    fn release_tile_step(&mut self, id: &StepKeyId<'_>) -> bool {
        let count = self.tile_steps.len();
        self.tile_steps.retain(|entry| entry.id != *id && entry.key_up != *id);
        self.tile_steps.len() != count
    }

    #[cfg(all(test, target_os = "linux"))]
    fn set_last_x11_code_for_test(&mut self, code: u8) {
        if let Some(last) = self.tile_steps.last_mut() {
            last.x11_code = Some(code);
        }
    }

    #[cfg(target_os = "linux")]
    fn prune_x11_tile_steps(&mut self, is_down: impl Fn(u8) -> bool) -> bool {
        let mut pruned = false;
        let mut i = 0;
        while i < self.tile_steps.len() {
            if self.tile_steps[i].x11_code.is_some_and(|code| !is_down(code)) {
                // Keep one-shot key-up suppression until GPUI delivers the release or a fresh press arrives.
                let held = self.tile_steps.swap_remove(i);
                self.capture(held.key_up);
                pruned = true;
            } else {
                i += 1;
            }
        }
        pruned
    }

    fn owned(id: StepKeyId<'_>) -> StepKeyId<'static> {
        match id {
            StepKeyId::Physical(code) => StepKeyId::Physical(code),
            StepKeyId::Named(name) => StepKeyId::Named(Cow::Owned(name.into_owned())),
        }
    }

    // Repeats belong to the picker that took the press, even after a mouse handoff.
    fn picker_press(&mut self, id: StepKeyId<'_>, session: Option<u64>, repeat: bool) -> bool {
        if !repeat {
            self.picker.retain(|(key, _)| *key != id);
        } else if let Some((_, owner)) = self.picker.iter().find(|(key, _)| *key == id) {
            return Some(*owner) == session;
        }
        if let Some(session) = session {
            self.picker.push((Self::owned(id), session));
        }
        true
    }

    fn release(&mut self, id: &StepKeyId<'_>) -> bool {
        let count = self.picker.len();
        self.picker.retain(|(key, _)| key != id);
        let Some(i) = self.captured.iter().position(|key| key == id) else {
            return self.picker.len() != count;
        };
        self.captured.swap_remove(i);
        true
    }
}

struct SavedInput {
    view: View,
    board: String,
    owner: PriorInput,
}

enum PriorInput {
    Terminal(String),
    Browser(u64),
    Ask { id: String, typing: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CanvasHit {
    Select { shapes: bool },
    Move,
    Bind,
}

enum Availability {
    Unlinked,
    Connecting,
    Switching,
    EmptyHost,
    Captured,
    Live,
    Closed,
    Unavailable(String),
    Disconnected(String),
    Failed(String),
}

/// The link is fine, but the host takes no edits from this app.
const READ_ONLY: &str = "Read only: update easld";

impl Availability {
    fn badge(&self, scene: Option<&Scene>) -> (&'static str, u32) {
        match self {
            Self::Unlinked => ("Not connected", MUTED),
            Self::Connecting if scene.is_some() => ("Stale: reconnecting…", STALE),
            Self::Connecting => ("Opening…", INK),
            Self::Switching => ("Switching…", INK),
            Self::EmptyHost => ("No open boards", MUTED),
            Self::Captured if scene.is_some_and(|scene| scene.closed) => {
                ("Captured snapshot (host closed board)", INK)
            }
            Self::Captured => ("Captured snapshot", INK),
            // An older easld does not say which opening of the board this is, which every edit names.
            Self::Live if scene.is_some_and(|scene| scene.opening.is_none()) => (READ_ONLY, MUTED),
            Self::Live => ("Live", INK),
            Self::Closed if scene.is_none() => ("Board closed", STALE),
            Self::Closed => ("Stale: board closed", STALE),
            Self::Unavailable(_) if scene.is_some() => {
                ("Stale: board unavailable · R: Retry", STALE)
            }
            Self::Unavailable(_) => ("Board unavailable · R: Retry", STALE),
            Self::Disconnected(_) if scene.is_none() => ("Disconnected · R: Retry", STALE),
            Self::Disconnected(_) => ("Stale: disconnected · R: Retry", STALE),
            Self::Failed(_) => ("No board loaded", ERROR),
        }
    }

    /// Whether R tries the link again: it ended, or the host has no board to show.
    fn retries(&self) -> bool {
        matches!(
            self,
            Self::Disconnected(_) | Self::Unavailable(_) | Self::EmptyHost
        )
    }

    fn records_navigation(&self) -> bool {
        matches!(self, Self::Live | Self::Captured)
    }
}

pub(crate) fn open(launch: Launch, window: &mut Window, cx: &mut App) -> Entity<Viewer> {
    let config_dir = if cfg!(test) { None } else { connect::config_dir() };
    open_with_config(launch, config_dir, window, cx)
}

fn open_with_config(
    launch: Launch, config_dir: Option<PathBuf>, window: &mut Window, cx: &mut App,
) -> Entity<Viewer> {
    #[cfg(target_os = "linux")]
    let keys = X11Keys::open(window);
    cx.new(|cx: &mut Context<Viewer>| {
        let activation = cx.observe_window_activation(window, |viewer, window, cx| {
            let active = window.is_window_active();
            viewer.notifications.activation(active);
            viewer.agent_calls.window_active(active);
            viewer.sync_agent_calls(cx);
            if !active {
                viewer.attention.focus_tile = None;
                viewer.space_down = false;
                viewer.exit_mod_keys(cx);
                viewer.shortcuts.cancel_recording();
                if viewer.close_menu() || viewer.shortcuts.is_open() {
                    cx.notify();
                }
                if viewer.drag.take().is_some_and(|drag| drag.canvas()) {
                    cx.notify();
                }
                if viewer.review.drop_question() {
                    cx.notify();
                }
                if viewer.terminals.leave_window() | viewer.browsers.blur() {
                    cx.notify();
                }
                viewer.answering.blur();
                viewer.step_keys.clear();
                viewer.tile_bar.end_key_run();
            } else {
                if viewer.terminals.return_to_window(viewer.selection.single()) | viewer.changes.look_now() {
                    cx.notify();
                }
                if viewer.mods_subscription.is_some() {
                    viewer.ask_mods(easl_desktop::mods::Ask::Read, cx);
                }
            }
            #[cfg(target_os = "linux")]
            viewer.follow_keys(|keys| keys.focus(active), cx);
        });
        // What is looked at only while the window shows goes on from the next frame.
        let visibility = cx.observe_window_visibility(window, |_, visibility, _, cx| if visibility.is_visible() {
            cx.notify();
        });
        let served = !matches!(launch.source, Source::Reply(_));
        let mut viewer = Viewer::blank(served, config_dir, served && !launch.no_recent, window, cx);
        viewer._window = Some([activation, visibility]);
        #[cfg(target_os = "linux")]
        {
            viewer.keys = keys;
        }
        viewer.refresh_shortcut_menu(cx);
        if let Some(dir) = viewer.config_dir.clone() {
            let (ready, pending) = smol::channel::bounded(1);
            viewer.preferences_pending = Some(pending);
            viewer.follow_settings(dir.clone(), ready.clone(), cx);
            if served {
                viewer.mods_subscription = Some(viewer.start_mods(dir.clone(), cx));
            }
            cx.spawn_in(window, async move |this, cx| {
                let (expanded, chrome, diagonal, lasso) = smol::unblock(move || {
                    let read = |name| connect::read_preference(&dir, name);
                    (read(ZOOM_PREFERENCE) == Some(1),
                        read(CHROME_TEXT_PREFERENCE).and_then(ChromeTextSize::from_percent).unwrap_or_default(),
                        read(DIAGONAL_PREFERENCE) == Some(1),
                        read(LASSO_PREFERENCE) == Some(1))
                }).await;
                let _ = this.update_in(cx, |viewer, _, cx| {
                    viewer.chrome_text.get_or_insert(chrome);
                    viewer.diagonal_scroll.get_or_insert(diagonal);
                    viewer.lasso_selection.get_or_insert(lasso);
                    if expanded && !viewer.zoom_preference_changed {
                        viewer.set_expanded_zoom(true, [0., 0.], cx);
                    } else if diagonal || lasso {
                        viewer.refresh_shortcut_menu(cx);
                    }
                    if expanded || chrome != ChromeTextSize::default() || diagonal || lasso {
                        cx.notify();
                    }
                });
                drop(ready);
            }).detach();
        }
        if let Some(dir) = viewer.config_dir.clone().filter(|_| !launch.no_recent) {
            viewer.follow_updates(dir, cx);
        }
        if !cfg!(test) && served {
            if launch.tends_local() {
                // Before the window reaches for a host.
                viewer.manage_local(cx).detach();
            }
            viewer.start_browser_host(window, cx);
            viewer.start_agent_calls(viewer.config_dir.clone(), window, cx);
            if let Some(dir) = web_pictures::cache_dir().filter(|_| !launch.no_recent) {
                viewer.keep_pictures(dir);
            }
        }
        #[cfg(any(unix, windows))]
        {
            let daemon = viewer.connection.daemon.clone();
            cx.on_app_quit(move |_, _| {
                let daemon = daemon.clone();
                smol::unblock(move || daemon.stop())
            })
            .detach();
        }
        match launch.source {
            Source::Live(link) => {
                viewer.connection.explicit(&link);
                if let Some(id) = launch.board {
                    viewer.target = BoardTarget::Explicit(id);
                }
                viewer.connect_link(link, window, cx);
            }
            Source::Reply(path) => {
                let id = launch.board.expect("--reply requires --board");
                viewer.updates = Some(viewer.load_capture(path, id, window, cx));
            }
            Source::Auto if launch.board.is_none() => {
                viewer.availability = Availability::Unlinked;
                viewer.reopen_last(window, cx);
            }
            source @ (Source::Auto | Source::Connect) => {
                viewer.availability = Availability::Unlinked;
                viewer.open_default_host(
                    matches!(source, Source::Connect),
                    launch.board,
                    window,
                    cx,
                );
            }
        }
        viewer
    })
}

impl Viewer {
    /// One that shows nothing yet. It keeps what it is told in `config_dir`, and the boards it shows
    /// too if it `remembers` them.
    fn blank(connects: bool, config_dir: Option<PathBuf>, remembers: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let recent_dir = config_dir.as_deref().filter(|_| remembers);
        let keyboard = cx.focus_handle().tab_stop(true);
        keyboard.focus(window, cx);
        Self {
            scene: None,
            board_view: OnceCell::new(),
            miniatures: Miniatures::default(),
            point: point_at::PointAt::default(),
            kept: KeptTiles::default(),
            availability: Availability::Connecting,
            late: false,
            live: None,
            terminals: Terminals::default(),
            images: Images::default(),
            browsers: Browsers::default(),
            web: web_tiles::WebTiles::default(),
            pictures: Default::default(),
            browser_chrome: browser_chrome::Chrome::default(),
            code: CodeTiles::default(),
            file_titles: Default::default(),
            code_input: CodeInput::default(),
            code_nav: Default::default(),
            changes: ChangesTiles::default(),
            review: Default::default(),
            notes: NoteTiles::default(),
            graphs: GraphTiles::default(),
            target: BoardTarget::Discover,
            connection: Connection::new(connects, recent_dir),
            lifecycle: Default::default(),
            host: None,
            switcher: None,
            find: None,
            board_files: Default::default(),
            composer: composer::Composer::new(config_dir.as_deref()),
            inspector: None,
            overlay_click: false,
            answers: None,
            link: 0,
            updates: None,
            update: Default::default(),
            camera: Camera::default(),
            board_tabs: board_tabs::BoardTabs::new(recent_dir),
            agent_calls: Default::default(),
            notifications: notifications::Notifications::new(window.is_window_active()),
            navigation: nav_history::History::default(),
            attention: attention::Attention::default(),
            walk: walkthrough::Walk::default(),
            tile_bar: Default::default(),
            mod_chrome: Default::default(),
            mods_subscription: None,
            link_notice: None,
            reveal: None,
            selection: Selection::default(),
            entered_group: None,
            canvas_paste: Default::default(),
            work: work_panel::Work::default(),
            drawer: false,
            drawer_cursor: None,
            answering: Answering::default(),
            questions: question::Questions::default(),
            keyboard,
            shortcuts: Shortcuts::load(config_dir.as_deref().map(connect::shortcuts_path), cx),
            step_keys: Default::default(),
            menu: None,
            menus_shown: 0,
            buttons: Default::default(),
            boards: Default::default(),
            here: Default::default(),
            file_watch: Default::default(),
            picture: None,
            saved_in: None,
            #[cfg(target_os = "macos")]
            menu_follow: false,
            hide_board_chrome: false,
            space_down: false,
            tool: Tool::default(),
            drawing_style: DrawingStyle::default(),
            drag: None,
            edits: Edits::default(),
            hovered_title: None,
            wheel_zoom: None,
            bar: None,
            zoom_clamp: None,
            glide: None,
            chrome_text: None,
            diagonal_scroll: None,
            lasso_selection: None,
            zoom_preference_changed: false,
            preferences_pending: None,
            preference_write: None,
            settings_window: None,
            desktop_reset: Default::default(),
            settings_watch: None,
            settings_reload: None,
            setting_write: None,
            setting_write_revision: 0,
            config_dir,
            ink: InkTiles::default(),
            generation: 0,
            _window: None,
            #[cfg(target_os = "linux")]
            keys: None,
            #[cfg(target_os = "linux")]
            space_key: None,
            prior_input: None,
            confirmation: None,
            middle: None,
            close_up: None,
            tabbed: None,
            notice_end: None,
        }
    }
}

fn xy(point: Point<Pixels>) -> [f64; 2] {
    [point.x.into(), point.y.into()]
}

/// The board's part of the window: above the footer and beside the work panel, `panel` px wide.
fn canvas(width: f64, height: f64, panel: f64, side: Side, footer: f64) -> Frame {
    Frame {
        x: if side == Side::Left { panel } else { 0. },
        y: 0.,
        w: width - panel,
        h: (height - footer).max(0.),
    }
}

fn paints_in(bounds: Option<PaintBounds>) -> impl Fn(Frame) -> bool {
    move |frame| bounds.is_some_and(|bounds| bounds.overlaps(frame.into()))
}

/// The board area an arrow's caption chip covers at `zoom`, if it shows one there. It can reach
/// past the arrow's frame: a chip is wider than an upright segment, and sits beside a short one.
pub(crate) fn chip_bounds(object: &BoardObject) -> Option<Frame> {
    let arrow = object.arrow()?;
    caption_bounds(object.frame, arrow.path(), chip_size(arrow.caption()?))
}

fn caption_bounds(frame: Frame, path: &[[f64; 2]], size: [f32; 2]) -> Option<Frame> {
    Some(captions::bounds(chip_spot(frame, path, size)?, frame))
}

/// Whether `object`, on its board `frame`, paints anything that `paints` keeps: inside
/// its frame, with the room `paints` leaves for an arrow's head, or on an arrow's caption chip.
fn shows(object: &BoardObject, frame: Frame, paints: impl Fn(Frame) -> bool) -> bool {
    paints(frame) || chip_bounds(object).is_some_and(&paints)
}

fn shows_live_route(object: &BoardObject, frame: Frame, path: &[[f64; 2]], view: PaintBounds) -> bool {
    view.overlaps(PaintBounds::from(frame).with_path(path))
        || object.arrow().and_then(|arrow| arrow.caption()).is_some_and(|caption| {
            caption_bounds(object.frame, path, chip_size(caption))
                .is_some_and(|chip| view.overlaps(chip.into()))
        })
}

/// Whether a marquee over the screen `area` selects `object`, on its screen `frame`. A marquee
/// selects what it touches, but a group only by its header or whole: one drawn over its members
/// inside it selects them alone.
fn marquee_hits(area: Frame, object: &BoardObject, frame: Frame, camera: Camera) -> bool {
    if object.kind == Kind::Group {
        let header = Frame {
            h: frame.h.min(GROUP_HEADER * camera.zoom()),
            ..frame
        };
        return area.intersects(header)
            || (area.x <= frame.x
                && area.y <= frame.y
                && frame.x + frame.w <= area.x + area.w
                && frame.y + frame.h <= area.y + area.h);
    }
    let frame = if drawing(&object.kind) {
        Frame {
            w: frame.w.max(1.),
            h: frame.h.max(1.),
            ..frame
        }
    } else {
        frame
    };
    area.intersects(frame)
        || chip_bounds(object)
            .is_some_and(|chip| area.intersects(camera.screen_frame(chip)))
}

fn lasso_hits(area: &Polygon, object: &BoardObject, frame: Frame, camera: Camera) -> bool {
    let zoom = camera.zoom();
    if let Some(shape) = object.shape().filter(|_| object.is_ink()) {
        return area.touches_stroke(shape.ink.points(), frame, zoom);
    }
    if object.kind == Kind::Group {
        return area.touches(Frame { h: frame.h.min(GROUP_HEADER * zoom), ..frame })
            || area.encloses(frame);
    }
    area.touches(frame)
        || chip_bounds(object).is_some_and(|chip| area.touches(camera.screen_frame(chip)))
}

fn clip_point(frame: Frame, [x, y]: [f64; 2]) -> [f64; 2] {
    [x.clamp(frame.x, frame.x + frame.w), y.clamp(frame.y, frame.y + frame.h)]
}

fn in_group_scope(members: Option<&[String]>, id: &str) -> bool {
    members.is_none_or(|members| members.iter().any(|member| member == id))
}

/// How far `at` on screen is from the line between two points of the board.
fn away(at: [f64; 2], a: [f64; 2], b: [f64; 2], camera: Camera) -> f64 {
    let [x, y] = camera.world(at);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let span = dx * dx + dy * dy;
    let part = if span > 0. { (((x - a[0]) * dx + (y - a[1]) * dy) / span).clamp(0., 1.) } else { 0. };
    (x - a[0] - part * dx).hypot(y - a[1] - part * dy) * camera.zoom()
}

fn center(frame: Frame) -> [f64; 2] {
    [frame.x + frame.w / 2., frame.y + frame.h / 2.]
}

/// The scene a canvas edit can go to: a live board whose host names its opening.
fn editable<'a>(availability: &Availability, scene: &'a Option<Scene>) -> Option<&'a Scene> {
    if !matches!(availability, Availability::Live) {
        return None;
    }
    scene.as_ref().filter(|scene| scene.opening.is_some())
}

/// What the keyboard does in the drawer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AnswerMode {
    /// Nothing to answer with: a capture, or no highlighted ask.
    Idle,
    /// `A` starts an answer to the highlighted ask, or takes up the one in progress.
    Offered,
    /// An answer is composed: its keys pick and send it. With `review`, its question changed, and
    /// Enter keeps the answer for the question as it is now.
    Choosing { options: bool, review: bool },
    /// Keys type into its note.
    Typing { review: bool },
    /// The ask whose note had the keys has left: keys do nothing until Esc.
    Orphaned,
}

fn drawer_hint(drawer: bool, has_asks: bool, mode: AnswerMode) -> Option<&'static str> {
    drawer.then_some(match (has_asks, mode) {
        (_, AnswerMode::Orphaned) => "Esc: Back   ·   Question closed",
        (false, _) => "Esc: Close drawer",
        (true, AnswerMode::Idle) => "Esc: Close drawer   ·   ↑/↓: Move   ·   Enter: Select",
        (true, AnswerMode::Offered) => {
            "Esc: Close drawer   ·   ↑/↓: Move   ·   Enter: Select   ·   A: Answer"
        }
        (
            true,
            AnswerMode::Choosing {
                options: true,
                review: false,
            },
        ) => "Esc: Cancel answer   ·   ↑/↓ or 1–9: Choose   ·   Tab: Note   ·   Enter: Send",
        (
            true,
            AnswerMode::Choosing {
                options: true,
                review: true,
            },
        ) => "Esc: Cancel answer   ·   ↑/↓ or 1–9: Choose   ·   Tab: Note   ·   Enter: Keep answer",
        (
            true,
            AnswerMode::Choosing {
                options: false,
                review: false,
            },
        ) => "Esc: Cancel answer   ·   Tab: Type   ·   Enter: Send",
        (
            true,
            AnswerMode::Choosing {
                options: false,
                review: true,
            },
        ) => "Esc: Cancel answer   ·   Tab: Type   ·   Enter: Keep answer",
        (true, AnswerMode::Typing { review: false }) => {
            "Esc: Back   ·   Enter: Send   ·   Shift+Enter: New line"
        }
        (true, AnswerMode::Typing { review: true }) => {
            "Esc: Back   ·   Enter: Keep answer   ·   Shift+Enter: New line"
        }
    })
}

fn edit_hint(notice: Option<&SharedString>, tool: Tool) -> Option<SharedString> {
    match (tool.hint(), notice) {
        (Some(hint), Some(notice)) => Some(format!("{hint} · {notice}").into()),
        (Some(hint), None) => Some(hint.into()),
        (None, notice) => notice.cloned(),
    }
}

fn ask_index(asks: &[Ask], id: Option<&str>) -> Option<usize> {
    let id = id?;
    asks.iter().position(|ask| ask.id == id)
}

/// The drawer row to highlight: the cursor's ask, else `row` clamped to the list.
fn drawer_index(asks: &[Ask], cursor: Option<&str>, row: usize) -> Option<usize> {
    ask_index(asks, cursor).or_else(|| Some(row.min(asks.len().checked_sub(1)?)))
}

fn step_ask(asks: &[Ask], from: Option<&str>, previous: bool) -> Option<usize> {
    let count = asks.len();
    if count == 0 {
        return None;
    }
    Some(match (ask_index(asks, from), previous) {
        (None | Some(0), true) => count - 1,
        (Some(index), true) => index - 1,
        (None, false) => 0,
        (Some(index), false) => (index + 1) % count,
    })
}

fn select_ask(ask: &Ask, selection: &mut Selection, camera: &mut Camera, viewport: Frame) {
    selection.select(&ask.id);
    if let Some(frame) = ask.frame {
        camera.center_on(frame, viewport);
    }
}

const RETRY_KEY: &str = "r";

/// The viewer's shortcuts are bare keys, and Shift only reverses `n`: a chord such as Ctrl+H,
/// Alt+R, Cmd+Q or Shift+Q is not one of them.
fn shortcut(keystroke: &gpui::Keystroke) -> Option<&str> {
    let gpui::Modifiers {
        control,
        alt,
        shift,
        platform,
        ..
    } = keystroke.modifiers;
    let key = keystroke.key.as_str();
    (!control && !alt && !platform && (!shift || key == "n")).then_some(key)
}

/// What a key opens from the board.
#[derive(Debug, PartialEq)]
enum Opens {
    Find,
    Inspector,
}

/// Unmodified palette shortcuts are separate from the configurable menu chords.
fn opens(keystroke: &gpui::Keystroke, repeats: bool, drawer: bool) -> Option<Opens> {
    if repeats {
        return None;
    }
    palette_shortcut(shortcut(keystroke)?, drawer)
}

fn palette_shortcut(key: &str, drawer: bool) -> Option<Opens> {
    match key {
        "/" => Some(Opens::Find),
        "i" => Some(Opens::Inspector),
        "enter" if !drawer => Some(Opens::Inspector),
        _ => None,
    }
}

/// Brings `frame` into `viewport` for a jump: centered at the zoom the camera has if all of it
/// fits there with its title showing, else fitted to `viewport` (to 100% at most), or framing its
/// top at a readable zoom when fitting a tall tile's whole height would shrink it below [`BODY_ZOOM`].
fn focus(camera: &mut Camera, frame: Frame, viewport: Frame) {
    if viewport.w <= 0. || viewport.h <= 0. {
        return;
    }
    let zoom = camera.zoom();
    let screen = Frame {
        w: frame.w * zoom,
        h: frame.h * zoom,
        ..frame
    };
    // As `Camera::fit` leaves a margin.
    let room = |extent: f64| extent - 48_f64.min(extent / 2.);
    if zoom >= BODY_ZOOM && titled(screen, zoom) && screen.w <= room(viewport.w) && screen.h <= room(viewport.h) {
        camera.center_on(frame, viewport);
        return;
    }
    let mut whole = *camera;
    whole.fit(frame, viewport);
    if whole.zoom() >= BODY_ZOOM {
        *camera = whole;
        return;
    }
    let max_zoom = if zoom < BODY_ZOOM { 1. } else { zoom.min(1.) };
    let wide = (room(viewport.w) / frame.w).min(max_zoom);
    if wide > whole.zoom() {
        *camera = nav_history::show_at(*camera, frame, viewport, wide);
    } else {
        *camera = whole;
    }
}

/// How much a dialog darkens what is behind it, of 255: the board still shows.
const SCRIM: u8 = 0x66;

/// A dialog over the dimmed window, as the board switcher is: `panel`, from `top` px down. A press
/// outside it calls `dismiss`.
fn modal(panel: Div, top: f32, cx: &Context<Viewer>, dismiss: fn(&mut Viewer)) -> Div {
    popup(panel.gap_2().p_3(), top, cx, dismiss).bg(tint(0, SCRIM))
}

/// The same over a board that stays as it is.
fn popup(panel: Div, top: f32, cx: &Context<Viewer>, dismiss: fn(&mut Viewer)) -> Div {
    div()
        .absolute()
        .inset_0()
        .occlude()
        .flex()
        .justify_center()
        .items_start()
        .px_3()
        .pt(px(top))
        .pb_3()
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if event.click_count == 1 {
                    dismiss(viewer);
                    viewer.overlay_click = true;
                    cx.notify();
                }
            }),
        )
        .child(
            panel
                .w_full()
                .max_h_full()
                .flex()
                .flex_col()
                .map(style::sheet)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
        )
}

/// A dialog's first line: its `title`, and the key that dismisses it.
fn chrome_heading(title: impl IntoElement, chrome: ChromeTextSize) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().min_w_0().text_size(chrome.px(15.)).font_weight(gpui::FontWeight::SEMIBOLD).child(title))
        .child(style::key("Esc", chrome))
}

/// A dialog's filter, which has the keys: what is typed, with its caret, and what an input method
/// is `composing` in it, or else `placeholder`.
fn field(
    input: &TextInput,
    composing: Option<Composing>,
    placeholder: &'static str,
    chrome: ChromeTextSize,
    cx: &Context<Viewer>,
) -> Div {
    field_frame(true)
        // The only field, and so not ringed to tell it from another.
        .border_color(rgb(HAIRLINE))
        .h(chrome.px(32.))
        .text_size(chrome.px(13.))
        .child(text_input::render(input, composing, true, placeholder))
        .child(input_handler(cx))
}

fn field_frame(focused: bool) -> Div {
    div()
        .h(px(32.))
        .flex_none()
        .px_2()
        .flex()
        .items_center()
        .rounded(style::control())
        .border_1()
        .border_color(rgb(if focused { FOCUS_RING } else { HAIRLINE }))
        .bg(rgb(PANEL))
        .text_size(px(13.))
        .relative()
}

/// The height of a row of a dialog's list.
const LIST_ROW: f32 = 42.;

/// A row of a dialog's list, lit where the keyboard's cursor is.
fn list_row(cursor: bool) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(LIST_ROW))
        .rounded(style::control())
        .when(cursor, |row| row.bg(rgb(HIGHLIGHT)))
        .hover(|row| row.bg(rgb(HIGHLIGHT)))
        .cursor_pointer()
}

/// What a dialog's list says in place of rows.
fn no_rows(text: String) -> Div {
    div()
        .p_2()
        .text_size(px(13.))
        .text_color(rgb(MUTED))
        .child(text)
}

fn pixels(value: f64) -> Pixels {
    px(value as f32)
}

/// Whether a card whose `frame` on screen is at `zoom` has room for what makes one `w` × `h` at
/// 100%, its edges with it, which are 1 px at every zoom.
fn holds(frame: Frame, zoom: f64, w: f64, h: f64) -> bool {
    // Less what the zoom rounds off.
    let room = |side: f64, least: f64| side - 2. >= (least - 2.) * zoom - 1e-6;
    room(frame.w, w) && room(frame.h, h)
}

/// How many rows `row` high fit whole in `room`, whatever a zoom rounds off both.
fn whole_rows(room: f64, row: f64) -> usize {
    (room / row + 1e-6).floor().max(0.) as usize
}

/// Whether a card has room for its title.
fn titled(frame: Frame, zoom: f64) -> bool {
    holds(frame, zoom, 64., 20.)
}

/// Whether a tile shows what it holds under its title.
fn bodied(frame: Frame, zoom: f64) -> bool {
    titled(frame, zoom) && holds(frame, zoom, 0., PREVIEW_HEIGHT)
}

/// A card's corner radius on screen. A tile's is scaled with the board, as on macOS, and one without
/// room for its title is square.
fn radius(frame: Frame, group: bool, zoom: f64) -> f64 {
    let own = f64::from(crate::palette::corners());
    let corner = if group {
        own * 1.25
    } else if titled(frame, zoom) {
        own * zoom
    } else {
        0.
    };
    corner.min(frame.w.min(frame.h) / 2.)
}

/// The corner radius of what fills the body of a tile at `zoom`, inside its edge.
fn body_corner(zoom: f64) -> Pixels {
    pixels((f64::from(crate::palette::corners()) * zoom - 1.).max(0.))
}

fn in_card(frame: Frame, group: bool, zoom: f64, point: [f64; 2]) -> bool {
    in_rounded(frame, radius(frame, group, zoom), point)
}

/// Whether `[x, y]` lies inside `frame` with its corners rounded by `r`.
fn in_rounded(frame: Frame, r: f64, [x, y]: [f64; 2]) -> bool {
    if !frame.contains([x, y]) {
        return false;
    }
    let dx = r - (x - frame.x).min(frame.x + frame.w - x).min(r);
    let dy = r - (y - frame.y).min(frame.y + frame.h - y).min(r);
    dx * dx + dy * dy <= r * r
}

/// Where a card paints over all that is under it, on its board: a frame with its corners
/// rounded by a radius.
pub(crate) struct Opaque {
    frame: Frame,
    radius: f64,
}

impl Opaque {
    /// Whether it paints over all of `area`: over each of its corners, as both are convex.
    pub(crate) fn covers(&self, area: Frame) -> bool {
        [area.x, area.x + area.w].into_iter().all(|x| {
            [area.y, area.y + area.h]
                .into_iter()
                .all(|y| in_rounded(self.frame, self.radius, [x, y]))
        })
    }
}

/// What the card of `object`, a tile on its board `frame`, paints over whole at `zoom`: all of it
/// but the pixel round its edge, along its sides and its rounded corners alike, that GPUI may round
/// off or blend. A group, a shape or an arrow paints over nothing whole.
pub(crate) fn opaque(object: &BoardObject, frame: Frame, zoom: f64) -> Option<Opaque> {
    if drawing(&object.kind) || object.kind == Kind::Group {
        return None;
    }
    let screen = Frame {
        w: frame.w * zoom,
        h: frame.h * zoom,
        ..frame
    };
    // A card with rounded corners, less 1 px all round, is one whose corners are rounded 1 px
    // less.
    let radius = radius(screen, false, zoom);
    let edge = 1. / zoom;
    (frame.w > edge * 2. && frame.h > edge * 2.).then(|| Opaque {
        frame: Frame {
            x: frame.x + edge,
            y: frame.y + edge,
            w: frame.w - edge * 2.,
            h: frame.h - edge * 2.,
        },
        radius: (radius - 1.).max(0.) / zoom,
    })
}

/// The color of a group's or tile's 1 px edge.
///
/// A group and a titled tile have a separator as quiet as the macOS one, since their title and their
/// surface already mark them. A tile without its title has only its edge to show that it is there to
/// select, so that edge clears 3:1 against all it can sit on: the board, a group, or a tile it
/// overlaps, which shares its gray.
fn edge(group: bool, titled: bool) -> u32 {
    if group || titled { HAIRLINE } else { OUTLINE }
}

/// The device pixel boundary that GPUI rounds a logical coordinate to at `scale`: the nearest,
/// with halves down.
fn device_pixel(logical: f32, scale: f32) -> f32 {
    (logical * scale - 0.5).ceil()
}

/// What an opaque rectangle of a titled tile's surface shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Surface {
    Header,
    Body,
    Edge,
}

type SurfaceRect = ([f32; 4], Surface);

/// Where a titled tile's surface lies at display `scale`, for the tile's logical `[left, top,
/// right, bottom]`, corner `radius`, and height of its `header`, all as device pixel `[left, top,
/// right, bottom]`: a quad for each corner, top left, top right, bottom left, then bottom right,
/// and the opaque rectangles painted over them.
/// The last line of the header band is a rule, as strong as the edge.
///
/// GPUI rounds each side of a rectangle to the nearest device pixel, so at a fractional scale a
/// 1 px strip can cover one device pixel or two. GPUI's own 1 px border is the same whole number
/// of device pixels on every side of a quad, and so is each edge here.
fn surface(
    [left, top, right, bottom]: [f32; 4],
    [radius, header]: [f32; 2],
    scale: f32,
) -> ([[f32; 4]; 4], [SurfaceRect; 9]) {
    use Surface::*;
    let snap = |logical| device_pixel(logical, scale);
    let line = snap(1.).max(1.);
    let (l, t, r, b) = (snap(left), snap(top), snap(right), snap(bottom));
    // Where each corner's arc meets a straight side, and where the header band meets the body.
    let (arc_l, arc_t) = (snap(left + radius), snap(top + radius));
    let (arc_r, arc_b) = (snap(right - radius), snap(bottom - radius));
    let band = snap(top + 1. + header);
    let (near_x, near_y) = (snap(left + radius * 2.), snap(top + radius * 2.));
    let (far_x, far_y) = (snap(right - radius * 2.), snap(bottom - radius * 2.));
    let corners = [
        [l, t, near_x, near_y],
        [far_x, t, r, near_y],
        [l, far_y, near_x, b],
        [far_x, far_y, r, b],
    ];
    let rects = [
        // The header band and the body, inside the edge if any and clear of the corners' arcs.
        ([arc_l, t + line, arc_r, arc_t], Header),
        ([l + line, arc_t, r - line, band - line], Header),
        ([l + line, band - line, r - line, band], Edge),
        ([l + line, band, r - line, arc_b], Body),
        ([arc_l, arc_b, arc_r, b - line], Body),
        // The straight edges.
        ([arc_l, t, arc_r, t + line], Edge),
        ([arc_l, b - line, arc_r, b], Edge),
        ([l, arc_t, l + line, arc_b], Edge),
        ([r - line, arc_t, r, arc_b], Edge),
    ];
    (corners, rects)
}

/// A titled tile's surface: its edge, header band, and body, as GPUI would paint the tile
/// rounded and bordered under a rounded header, with far fewer pixels for a software renderer to
/// shade. GPUI shades a rounded quad in strips as wide as a corner down each whole side, and a
/// border widens them. Here a quad shades each corner, and opaque rectangles, painted after, fill
/// the rest and hide all of each corner quad but its arc. The tile must reach a whole corner below
/// its header band, so that each lower corner is all body. See `surface`.
fn tile_surface(radius: f64, header: f64, edge: u32) -> Canvas<()> {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let scale = window.scale_factor();
            let (corners, rects) = surface(
                [bounds.left(), bounds.top(), bounds.right(), bounds.bottom()].map(f32::from),
                [radius, header].map(|side| side as f32),
                scale,
            );
            // Logical bounds that GPUI rounds back to just these device pixels.
            let at = |[left, top, right, bottom]: [f32; 4]| {
                Bounds::from_corners(
                    gpui::point(px(left / scale), px(top / scale)),
                    gpui::point(px(right / scale), px(bottom / scale)),
                )
            };
            let (zero, one, r) = (px(0.), px(1.), pixels(radius));
            let (edge, header, body) = (rgb(edge), rgb(HEADER), rgb(TILE));
            // Each corner shades its arc, and the edge along it, over the color inside.
            let sides = [(true, true), (true, false), (false, true), (false, false)];
            for (corner, (top, left)) in corners.into_iter().zip(sides) {
                let radii = Corners {
                    top_left: if top && left { r } else { zero },
                    top_right: if top && !left { r } else { zero },
                    bottom_left: if !top && left { r } else { zero },
                    bottom_right: if !top && !left { r } else { zero },
                };
                let quad =
                    gpui::fill(at(corner), if top { header } else { body }).corner_radii(radii);
                window.paint_quad(quad.border_color(edge).border_widths(Edges {
                    top: if top { one } else { zero },
                    bottom: if top { zero } else { one },
                    left: if left { one } else { zero },
                    right: if left { zero } else { one },
                }));
            }
            for (rect, part) in rects {
                let color = match part {
                    Surface::Header => header,
                    Surface::Body => body,
                    Surface::Edge => edge,
                };
                window.paint_quad(gpui::fill(at(rect), color));
            }
        },
    )
}

fn drawing(kind: &Kind) -> bool {
    matches!(kind, Kind::Shape | Kind::Arrow)
}

/// The size on screen of a tile's title that is `natural` at 100%.
fn title_size(natural: Pixels, zoom: f32) -> Pixels {
    (natural * zoom).max(px(LEAST_TITLE.min(TILE_HEADER as f32 * zoom / 1.25)))
}

struct CardText {
    chrome: ChromeTextSize,
    zoom: f32,
    /// A tile's title, a group's, and the words beside them, each with what of its size at 100% that is.
    title: (Pixels, f32),
    group_title: (Pixels, f32),
    detail: (Pixels, f32),
}

impl CardText {
    fn new(chrome: ChromeTextSize, zoom: f64) -> Self {
        let scale = zoom as f32;
        let title = title_size(chrome.px(TILE_TITLE), scale);
        let detail = (chrome.px(DETAIL) * scale).max(title - px(1.)).min(title);
        let group_title = chrome.px((15. * scale).max(13.)).min(pixels(GROUP_HEADER * zoom / 1.2));
        Self {
            chrome,
            zoom: scale,
            title: (title, title / chrome.px(TILE_TITLE)),
            group_title: (group_title, group_title / chrome.px(15.)),
            detail: (detail, detail / chrome.px(DETAIL)),
        }
    }

    fn text(&self, text: impl Into<SharedString>) -> ZoomText {
        ZoomText::new(text, self.zoom)
    }

    /// Quiet words in a title bar, in one line that is cut where it has no room.
    fn words(&self, text: impl Into<SharedString>) -> Div {
        div().truncate().text_size(self.detail.0).text_color(rgb(MUTED))
            .child(ZoomText::new(text, self.detail.1))
    }
}

struct CardContent<'a> {
    terminal: Option<terminal_view::Card<'a>>,
    image: ImageArt,
    author: Option<&'a str>,
    /// The other machine that draws its page.
    place: Option<&'a str>,
    preview: Option<Div>,
    title: Option<&'a str>,
    /// What a question's title bar says at the right.
    words: Option<AnyElement>,
    controls: tile_frame::Controls,
    /// What the tile says in place of what it holds, or over it.
    notice: Option<tile_notice::Drawn>,
    /// What it shows until it has that.
    waits: Option<AnyElement>,
}

fn card(
    object: &BoardObject,
    frame: Frame,
    zoom: f64,
    text: &CardText,
    CardContent { terminal, image, preview, author, place, title, words, controls, notice, waits }: CardContent<'_>,
    window: &Window,
) -> Div {
    let group = object.kind == Kind::Group;
    let positioned = div().absolute().left(pixels(frame.x)).top(pixels(frame.y));
    let shows_body = !group && bodied(frame, zoom);
    let titled = titled(frame, zoom);
    let header = TILE_HEADER * zoom;
    let corners = radius(frame, group, zoom);
    let edge = edge(group, titled);
    let mut card = positioned
        .w(pixels(frame.w))
        .h(pixels(frame.h))
        .overflow_hidden();
    // A titled tile with a whole corner below its header paints its own surface; see
    // `tile_surface`.
    let painted = titled && !group && frame.h >= 1. + header + corners;
    card = if painted {
        // Padding takes the place of the edge, so the header and preview sit inside it.
        card.p(px(1.)).child(
            tile_surface(corners, header, edge)
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
        )
    } else {
        // A titled tile too short for a whole corner below its header is all header, as a header
        // band's square lower corners would show past the rounded ones that a click selects.
        //
        // GPUI draws a square card with a solid edge as five opaque rectangles, its inside and four
        // strips, which a software renderer fills without blending or shading, far faster than a
        // rounded card. Zoomed out, where hundreds of tiles show, every tile is square.
        card.rounded(pixels(corners)).bg(if group {
            // The board's dots show through.
            tint(INK, 0x0c)
        } else {
            rgb(if titled { HEADER } else { TILE })
        })
        .border_1().border_color(rgb(edge))
    };
    if titled {
        let title: SharedString = short_line(&tile_frame::name(object, title)).into();
        let snapshot: Option<SharedString> = match &image {
            _ if place.is_some() => place.map(overview::drawn_on),
            _ if notice.is_some() || waits.is_some() || !image_tiles::rendered(&object.kind) => None,
            ImageArt::Local(_, label) => label.clone(),
            ImageArt::Preview(..) => Some("Snapshot".into()),
            _ => Some("Snapshot unavailable".into()),
        };
        let gap = pixels(8. * zoom);
        let author = author.and_then(|name| {
            // What the bar's ends and the mark take, at 100%.
            let (sides, title_size, weight) = if group {
                (28., text.group_title.0, gpui::FontWeight::SEMIBOLD)
            } else {
                (f64::from(tile_frame::LEFT + tile_frame::end(controls.cross.is_some()) + 14. + tile_frame::GAP), text.title.0, gpui::FontWeight::MEDIUM)
            };
            let detail = text.chrome.px(DETAIL);
            let mut style = window.text_style();
            // As wide as at 100%, and then as large as it is.
            let measure = |label: SharedString, size, style: &gpui::TextStyle| {
                let run = style.to_run(label.len());
                window.text_system().layout_line(label, detail, &[run], None).width.ceil() * (size / detail)
            };
            let mut space = pixels(frame.w - sides * zoom - 2.);
            if controls.level.is_some() {
                space -= gap + measure("200%".into(), text.detail.0, &style);
            }
            if let Some(snapshot) = &snapshot {
                space -= gap + measure(snapshot.clone(), text.detail.0, &style);
            }
            if space < px(160. * text.zoom) {
                return None;
            }
            let shown = short_line(name);
            let shortened = shown != name;
            let label: SharedString = format!("by {shown}").into();
            let natural = measure(label.clone(), text.detail.0, &style);
            style.font_weight = weight;
            let width = author_width(natural, measure(title.clone(), title_size, &style), space);
            let mark = text.words(label).ml_auto().w(width).flex_none();
            Some(if width < natural || shortened {
                let name: SharedString = name.to_owned().into();
                mark.id(SharedString::from(format!("author-mark:{}", object.id)))
                    .tooltip(move |_, cx| cx.new(|_| drawing_toolbar::Tip(name.clone(), detail)).into())
                    .into_any_element()
            } else {
                mark.into_any_element()
            })
        });
        let title = div().truncate()
            .child(ZoomText::new(title, if group { text.group_title.1 } else { text.title.1 }))
            .when(author.is_some(), |title| title.min_w_0().mr(gap));
        card = card.child(if group {
            // As on macOS, the title band scales with the board. Its text scales too, but never
            // below a tile title's size.
            div()
                .h(pixels(GROUP_HEADER * zoom))
                .px(pixels(14. * zoom))
                .flex()
                .items_center()
                .child(
                    title
                        .text_size(text.group_title.0)
                        .line_height(gpui::relative(1.2))
                        .font_weight(gpui::FontWeight::SEMIBOLD),
                )
                .children(author)
        } else {
            let title = title.text_size(text.title.0).font_weight(gpui::FontWeight::MEDIUM);
            let words = words
                .or_else(|| if object.kind == Kind::Terminal { terminal_view::words(object, terminal.as_ref(), text) } else { None })
                .or_else(|| (snapshot.is_some() || author.is_some()).then(|| {
                    div().flex().items_center().gap(gap).children(snapshot.map(|label| text.words(label).when(author.is_some(), |label| label.flex_none())))
                        .children(author).into_any_element()
                }));
            let mut mark = tile_frame::mark(object, terminal.as_ref());
            if notice.as_ref().is_some_and(|notice| notice.broken) {
                mark.1 = ERROR;
            }
            tile_frame::bar(mark, title, words, controls, text, pixels(header))
        });
        if shows_body {
            let strip = notice.as_ref().map_or(0., |notice| notice.strip);
            let below = |body: Frame| Frame { y: body.y + strip, h: (body.h - strip).max(0.), ..body };
            let (alone, over) = notice.map_or((None, None), |notice| {
                if notice.over { (None, Some(notice.element)) } else { (Some(notice.element), None) }
            });
            card = if let Some(notice) = alone {
                card.child(notice)
            } else if let Some(content) = terminal.as_ref().and_then(|card| card.content(body_corner(zoom), frame, zoom, strip)) {
                card.child(content)
            } else if let ImageArt::Preview(image, span) = image {
                let mut body = below(image_body(frame, zoom));
                let caption = object.image_caption.as_deref()
                    .filter(|_| body.h >= 2. * IMAGE_CAPTION * zoom)
                    .map(|caption| {
                        let height = IMAGE_CAPTION * zoom;
                        body.h -= height;
                        div().absolute().left_0().right_0().bottom_0().h(pixels(height)).px(pixels(10. * zoom))
                            .line_height(pixels(height)).text_size(pixels(12. * zoom)).text_color(rgb(MUTED))
                            .truncate().child(text.text(short_line(caption)))
                    });
                card.child(image_tiles::paint(image, body, body_corner(zoom), span * zoom as f32)).children(caption)
            } else if let Some(preview) = preview {
                // A page is painted under the strip itself, as only it can follow the tile's corners.
                let page = matches!(object.kind, Kind::Browser | Kind::Html | Kind::Video);
                card.child(if strip == 0. || page { preview } else {
                    div().absolute().top(pixels(strip)).left_0().right_0().bottom(px(1.)).overflow_hidden().child(preview)
                })
            } else if let ImageArt::Local(Some(image), _) = image {
                let body = image_body(frame, zoom);
                card.child(web_tiles::backdrop(&object.kind, &image, below(body), body_corner(zoom)))
                    .child(image_tiles::paint_stretched(image, body, strip, body_corner(zoom), 1.))
            } else if let Some(waits) = waits {
                card.child(waits)
            } else {
                card.child(body(object, frame, zoom))
            }
            .children(over);
        }
    }
    card
}

fn author_width(natural: Pixels, title: Pixels, space: Pixels) -> Pixels {
    natural.min((space - title - px(8.)).max(space * 0.35))
}

/// Swift's `LocalImage.captionHeight`: the one-line strip under an image, at 100%.
const IMAGE_CAPTION: f64 = 24.;

/// What a tile's edge and its header leave of it, from the tile's own left top.
fn image_body(frame: Frame, zoom: f64) -> Frame {
    let header = TILE_HEADER * zoom;
    Frame { x: 1., y: 1. + header, w: frame.w - 2., h: frame.h - header - 2. }
}

fn graph_body(frame: Frame, zoom: f64) -> Frame {
    let body = image_body(frame, zoom);
    Frame { x: frame.x + body.x, y: frame.y + body.y, ..body }
}

fn short_line(text: &str) -> String {
    // No more of it than 200 characters and a line's end can take.
    text[..text.floor_char_boundary(802)]
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// The height that a tile `height` px high on screen has for its text: inside its edges, 1 px each
/// at every zoom, and under its header.
fn text_room(height: f64, zoom: f64) -> f64 {
    height - 2. - (TILE_HEADER + PREVIEW_GAP) * zoom
}

/// How many whole rows of body text fit there: at least one, for a tile tall enough to show a
/// preview at all.
fn body_rows(height: f64, zoom: f64) -> usize {
    whole_rows(text_room(height, zoom), PREVIEW_LINE * zoom).clamp(1, BODY_ROWS)
}

/// What a tile's body says where its props give nothing to show: its kind, but nothing for a
/// note, which shows its Markdown and so nothing where that shows nothing, such as only blank
/// lines or an empty fence, nor for a page or a video, whose header says why it does not show.
fn placeholder(object: &BoardObject) -> Option<&str> {
    (object.kind != Kind::Note && !image_tiles::rendered(&object.kind)).then(|| object.kind.as_str())
}

/// A tile's lines under its header. They stay inside its edge, 8 px in from each side, so that
/// they never reach a rounded corner, and end on a whole row so that none is cut in half.
fn body(object: &BoardObject, frame: Frame, zoom: f64) -> Div {
    let rows = body_rows(frame.h, zoom);
    let room = Room { width: (frame.w / zoom - 18.) as f32, zoom: zoom as f32 };
    let text = div()
        .px(pixels(8. * zoom))
        .pt(pixels(PREVIEW_GAP * zoom))
        .text_size(pixels(12. * zoom))
        .line_height(pixels(PREVIEW_LINE * zoom))
        .text_color(rgb(MUTED));
    let Some(body) = object.body() else {
        return text.truncate().children(placeholder(object).map(|hint| room.text(hint)));
    };
    let hint = body.hint.as_deref().filter(|_| rows > 1);
    let budget = rows - usize::from(hint.is_some());
    text.child(lines(body, budget, room)).children(hint.map(|hint| {
        div()
            .h(room.rows(1))
            .truncate()
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(rgb(INK))
            .child(room.text(hint))
    }))
}

/// How wide the lines of a tile's body are at 100%, and the zoom that they are drawn at.
#[derive(Clone, Copy)]
struct Room {
    width: f32,
    zoom: f32,
}

impl Room {
    fn text(self, text: &str) -> ZoomText {
        ZoomText::new(text.to_owned(), self.zoom).room(self.width)
    }

    fn rows(self, rows: usize) -> Pixels {
        px(rows as f32 * PREVIEW_LINE as f32 * self.zoom)
    }
}

/// Up to `budget` rows of a body's lines, as its font sets them.
fn lines(body: &Body, budget: usize, room: Room) -> Div {
    match body.font {
        BodyFont::Mono => div().font_family(settings::mono()).text_size(px(11. * room.zoom)).children(
            body.lines.iter().take(budget).map(|line| div().h(room.rows(1)).truncate().child(room.text(line))),
        ),
        BodyFont::Prose => {
            // Paragraphs wrap, and the block ends on a whole row, as each paragraph is whole
            // rows tall. Each takes a row at least, a blank line of fenced code too, so no
            // more than `budget` of them show.
            div()
                .max_h(room.rows(budget))
                .overflow_hidden()
                .children(body.lines.iter().take(budget).map(|line| div().min_h(room.rows(1)).child(room.text(line))))
        }
    }
}

/// The strokes of an arrow, in screen pixels from the top left of its frame.
#[derive(Debug, PartialEq)]
struct ArrowArt {
    /// The line, ending where its head begins.
    line: Vec<[f32; 2]>,
    /// The head: the end of one of its strokes, its tip, and the end of the other.
    head: Option<[[f32; 2]; 3]>,
}

/// How large an arrow's caption chip is on the board, `[width, height]`: as its text, which wraps at
/// `CAPTION_WIDTH`.
fn chip_size(caption: &str) -> [f32; 2] {
    const LETTER: f32 = 7.5;
    const ROW: usize = ((CAPTION_WIDTH - 18.) / LETTER) as usize;
    let (mut rows, mut widest) = (0, 0);
    for line in caption.split('\n') {
        rows += 1;
        let mut used = 0;
        for word in line.split(' ').map(|word| word.chars().count()) {
            used = match used {
                0 => word,
                _ if used + 1 + word <= ROW => used + 1 + word,
                _ => {
                    rows += 1;
                    word
                }
            };
            widest = widest.max(used.min(ROW));
            while used > ROW {
                rows += 1;
                used -= ROW;
            }
        }
    }
    [widest as f32 * LETTER + 18., CAPTION_ROW * rows as f32 + 2.]
}

/// Where the caption chip of an arrow whose frame is `frame` goes, on its route `path`, for a chip
/// that is `size` large: `[left, top, width, height]` on the board from the frame's top left. As on the host, a chip on the middle of the route's longest segment must
/// stay 12 px clear of the head's tip and 6 px clear of the tail. Else it sits beside that
/// segment, `CAPTION_CLEARANCE` px off its line, above it or right of an upright one, or else on
/// the other side: the first of them that keeps that far off every segment, and so off the head,
/// which reaches less far from its own. None does where no segment is `CAPTION_SEGMENT` px long,
/// or where the route crowds both sides.
fn chip_spot(frame: Frame, path: &[[f64; 2]], size: [f32; 2]) -> Option<captions::Chip> {
    let local = |[x, y]: [f64; 2]| [(x - frame.x) as f32, (y - frame.y) as f32];
    let (a, b, length) = path
        .windows(2)
        .map(|pair| {
            let (a, b) = (local(pair[0]), local(pair[1]));
            (a, b, (b[0] - a[0]).hypot(b[1] - a[1]))
        })
        .filter(|&(_, _, length)| length >= CAPTION_SEGMENT)
        .max_by(|a, b| a.2.total_cmp(&b.2))?;
    let [w, h] = size;
    let middle = [(a[0] + b[0]) / 2., (a[1] + b[1]) / 2.];
    let near = |[x, y]: [f32; 2], margin: f32| {
        (middle[0] - x).abs() < w / 2. + margin && (middle[1] - y).abs() < h / 2. + margin
    };
    let (tail, tip) = (local(path[0]), local(path[path.len() - 1]));
    if !near(tip, 12.) && !near(tail, 6.) {
        return Some([middle[0] - w / 2., middle[1] - h / 2., w, h]);
    }
    let normal = if (b[0] - a[0]).abs() < 0.5 {
        [1., 0.]
    } else {
        let normal = [(a[1] - b[1]) / length, (b[0] - a[0]) / length];
        if normal[1] > 0. {
            normal.map(|value| -value)
        } else {
            normal
        }
    };
    let lift = normal[0].abs() * w / 2. + normal[1].abs() * h / 2. + CAPTION_CLEARANCE;
    [1., -1.]
        .map(|side| {
            let center = [
                middle[0] + normal[0] * lift * side,
                middle[1] + normal[1] * lift * side,
            ];
            [center[0] - w / 2., center[1] - h / 2., w, h]
        })
        .into_iter()
        .find(|&chip| {
            path.windows(2)
                .all(|pair| gap(chip, local(pair[0]), local(pair[1])) > CAPTION_CLEARANCE - 0.5)
        })
}

/// The middle of the caption of an arrow whose frame is `frame`, on its route `path`, on the board from
/// the frame's top left.
fn caption_middle(frame: Frame, path: &[[f64; 2]], caption: &str) -> Option<[f64; 2]> {
    if let Some([x, y, w, h]) = chip_spot(frame, path, chip_size(caption)) {
        return Some([f64::from(x + w / 2.), f64::from(y + h / 2.)]);
    }
    let length = |pair: &&[[f64; 2]]| (pair[1][0] - pair[0][0]).hypot(pair[1][1] - pair[0][1]);
    let pair = path.windows(2).max_by(|a, b| length(a).total_cmp(&length(b)))?;
    Some([(pair[0][0] + pair[1][0]) / 2. - frame.x, (pair[0][1] + pair[1][1]) / 2. - frame.y])
}

/// How near the segment from `a` to `b` comes to the rectangle `[left, top, width, height]`: 0
/// where it touches it.
fn gap([left, top, w, h]: [f32; 4], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (right, bottom) = (left + w, top + h);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    // The part of the segment, from 0 to 1 along it, between each pair of the rectangle's sides.
    let (mut enter, mut leave) = (0_f32, 1_f32);
    for (toward, room) in [
        (-dx, a[0] - left),
        (dx, right - a[0]),
        (-dy, a[1] - top),
        (dy, bottom - a[1]),
    ] {
        if toward == 0. {
            if room < 0. {
                (enter, leave) = (1., 0.);
            }
        } else if toward < 0. {
            enter = enter.max(room / toward);
        } else {
            leave = leave.min(room / toward);
        }
    }
    if enter <= leave {
        return 0.;
    }
    // Apart, the nearest points are a corner and the segment, or an end and the rectangle.
    let to_segment = |[x, y]: [f32; 2]| {
        let span = dx * dx + dy * dy;
        let t = if span > 0. {
            (((x - a[0]) * dx + (y - a[1]) * dy) / span).clamp(0., 1.)
        } else {
            0.
        };
        (x - (a[0] + t * dx)).hypot(y - (a[1] + t * dy))
    };
    let to_rect = |[x, y]: [f32; 2]| {
        (left - x)
            .max(x - right)
            .max(0.)
            .hypot((top - y).max(y - bottom).max(0.))
    };
    [[left, top], [right, top], [left, bottom], [right, bottom]]
        .map(to_segment)
        .into_iter()
        .chain([a, b].map(to_rect))
        .fold(f32::INFINITY, f32::min)
}

/// The head of an arrow that ends at `tip`, coming from `from`: the ends of its two strokes round the
/// tip, `length` long. `None` for a segment too short to have a direction.
fn arrowhead(from: [f32; 2], tip: [f32; 2], length: f32) -> Option<[[f32; 2]; 3]> {
    let (dx, dy) = (tip[0] - from[0], tip[1] - from[1]);
    if !(dx.hypot(dy) > 0.01 && length > 0.) {
        return None;
    }
    let angle = dy.atan2(dx);
    let end = |angle: f32| [tip[0] - length * angle.cos(), tip[1] - length * angle.sin()];
    Some([end(angle - HEAD_SPREAD), tip, end(angle + HEAD_SPREAD)])
}

/// The route of an arrow whose frame is `frame`, drawn at `zoom`, with its head. The head scales with
/// the board, and is at most half as long as the last segment.
fn arrow_art(frame: Frame, path: &[[f64; 2]], zoom: f64) -> Option<ArrowArt> {
    let line: Vec<[f32; 2]> = path
        .iter()
        .map(|point| {
            [
                ((point[0] - frame.x) * zoom) as f32,
                ((point[1] - frame.y) * zoom) as f32,
            ]
        })
        .collect();
    let [.., from, tip] = line[..] else { return None };
    let reach = (tip[0] - from[0]).hypot(tip[1] - from[1]);
    let head = arrowhead(from, tip, (ARROW_HEAD * zoom as f32).min(reach / 2.));
    Some(ArrowArt { line, head })
}

fn point_in(origin: gpui::Point<Pixels>, [x, y]: [f32; 2]) -> gpui::Point<Pixels> {
    gpui::point(origin.x + px(x), origin.y + px(y))
}

/// A canvas over `frame`, `reach` px past it on every side, whose `paint` gets the screen
/// position of the frame's top left corner.
fn artwork(
    frame: Frame,
    reach: f64,
    paint: impl FnOnce(gpui::Point<Pixels>, &mut Window) + 'static,
) -> Canvas<()> {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            paint(
                gpui::point(
                    bounds.origin.x + pixels(reach),
                    bounds.origin.y + pixels(reach),
                ),
                window,
            )
        },
    )
    .absolute()
    .left(pixels(-reach))
    .top(pixels(-reach))
    .w(pixels(frame.w + reach * 2.))
    .h(pixels(frame.h + reach * 2.))
}

fn stroke(width: f32) -> PathBuilder {
    PathBuilder::stroke(px(width))
}

/// A line without corners, like a pen's.
fn round_stroke(width: f32) -> PathBuilder {
    PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..StrokeOptions::default()
    }))
}

fn paint(window: &mut Window, path: Result<gpui::Path, impl Sized>, color: u32) {
    // A path that cannot be built, such as a stroke of no length, draws nothing.
    if let Ok(path) = path {
        window.paint_path(path, rgb(color));
    }
}

fn polyline(
    origin: gpui::Point<Pixels>,
    points: impl IntoIterator<Item = [f32; 2]>,
    width: f32,
) -> PathBuilder {
    let mut line = stroke(width);
    for (index, point) in points.into_iter().enumerate() {
        if index == 0 {
            line.move_to(point_in(origin, point));
        } else {
            line.line_to(point_in(origin, point));
        }
    }
    line
}

/// An ellipse inscribed in a `w` × `h` box at `origin`, inset by `inset` on each side.
fn ellipse(
    mut path: PathBuilder,
    origin: gpui::Point<Pixels>,
    [w, h]: [f32; 2],
    inset: f32,
) -> PathBuilder {
    let (rx, ry) = ((w / 2. - inset).max(0.), (h / 2. - inset).max(0.));
    let (left, right, middle) = (
        point_in(origin, [w / 2. - rx, h / 2.]),
        point_in(origin, [w / 2. + rx, h / 2.]),
        gpui::point(px(rx), px(ry)),
    );
    path.move_to(left);
    path.arc_to(middle, px(0.), false, true, right);
    path.arc_to(middle, px(0.), false, true, left);
    path.close();
    path
}

fn interior(fill: Fill, color: u32) -> Option<gpui::Rgba> {
    match (fill, color) {
        (Fill::None, _) => None,
        (Fill::Semi, INK) => Some(rgb(PANEL)),
        (Fill::Solid, INK) => Some(rgb(TILE)),
        (Fill::Semi, color) => Some(tint(color, 0x24)),
        (Fill::Solid, color) => Some(tint(color, 0xd9)),
    }
}

/// Where the text of a rectangle or an ellipse goes in it.
fn label_room(frame: Frame, zoom: f64, ellipse: bool) -> Frame {
    let (x, y) = if ellipse {
        (frame.w * 0.15 + 4. * zoom, frame.h * 0.15 + 2. * zoom)
    } else {
        (8. * zoom, 4. * zoom)
    };
    Frame { x, y, w: frame.w - x * 2., h: frame.h - y * 2. }
}

/// A rectangle's or ellipse's own text, centered, in the rows that fit whole: an ellipse's is
/// kept inside the box inscribed in it.
fn shape_label(lines: &[Box<str>], frame: Frame, zoom: f64, ellipse: bool, color: u32) -> Option<Div> {
    let Frame { x: inset_x, y: inset_y, w, h } = label_room(frame, zoom, ellipse);
    let line = PREVIEW_LINE * zoom;
    let rows = whole_rows(h, line);
    (w / zoom >= 24. - 1e-6 && rows >= 1).then(|| {
        div()
            .absolute()
            .left(pixels(inset_x))
            .top(pixels(inset_y))
            .w(pixels(w))
            .h(pixels(h))
            .flex()
            .flex_col()
            .justify_center()
            .text_center()
            .text_size(pixels(13. * zoom))
            .line_height(pixels(line))
            .text_color(rgb(color))
            .child(div().max_h(pixels(rows as f64 * line)).overflow_hidden().children(lines.iter().map(|text| {
                div().min_h(pixels(line)).child(ZoomText::new(text.to_string(), zoom as f32).room((w / zoom) as f32))
            })))
    })
}

fn drawing_bounds(frame: Frame) -> Div {
    div()
        .absolute()
        .left(pixels(frame.x))
        .top(pixels(frame.y))
        .w(pixels(frame.w.max(1.)))
        .h(pixels(frame.h.max(1.)))
}

fn ellipse_art(frame: Frame, fill: Option<gpui::Rgba>, color: u32, width: f32) -> Canvas<()> {
    let size = [frame.w.max(1.) as f32, frame.h.max(1.) as f32];
    artwork(frame, 0., move |origin, window| {
        if let Some(fill) = fill
            && let Ok(path) = ellipse(PathBuilder::fill(), origin, size, 0.).build()
        {
            window.paint_path(path, fill);
        }
        paint(
            window,
            ellipse(stroke(width), origin, size, width / 2.).build(),
            color,
        );
    })
}

fn drawing_preview(draft: DrawingDraft<'_>, camera: Camera, style: DrawingStyle) -> Div {
    let world = draft.frame();
    let frame = camera.screen_frame(world);
    let bounds = drawing_bounds(frame);
    let color = drawing_color(style.color);
    let fill = interior(style.fill, color);
    match draft {
        DrawingDraft::Shape(ShapeTool::Rect, _) => bounds
            .when_some(fill, |rect, fill| rect.bg(fill))
            .border(px(line_width(camera.zoom()))).border_color(rgb(color)),
        DrawingDraft::Shape(ShapeTool::Ellipse, _) => bounds.child(ellipse_art(frame, fill, color, line_width(camera.zoom()))),
        DrawingDraft::Shape(ShapeTool::Text, _) => bounds.border_1().border_color(rgb(color)),
        DrawingDraft::Arrow { path, .. } => bounds.children(
            arrow_art(world, &path, camera.zoom()).map(|art| arrow_line(&art, frame, ArrowLook {
                zoom: camera.zoom(), color, cased: style.color == easl_desktop::DrawingColor::Default, selected: false,
            })),
        ),
    }
}

fn freehand_preview(points: impl Iterator<Item = [f64; 2]>, color: u32, width: f32, lasso: bool) -> Canvas<()> {
    let mut points = points.map(|[x, y]| [x as f32, y as f32]).peekable();
    let first = points.next().unwrap();
    let origin = gpui::point(px(0.), px(0.));
    let path = if points.peek().is_none() && !lasso {
        ink_dot(point_in(origin, first), width)
    } else if lasso {
        let mut path = polyline(origin, std::iter::once(first).chain(points), width);
        path.close();
        path.build().ok()
    } else {
        pen_line(origin, std::iter::once(first).chain(points), width).build().ok()
    };
    gpui::canvas(|_, _, _| {}, move |_, (), window, _| {
        if let Some(path) = path {
            window.paint_path(path, rgb(color));
        }
    }).absolute().size_full()
}

/// A dot as wide as the pen that made it.
fn ink_dot(at: gpui::Point<Pixels>, width: f32) -> Option<gpui::Path> {
    let r = px(width / 2.);
    ellipse(PathBuilder::fill(), gpui::point(at.x - r, at.y - r), [width; 2], 0.).build().ok()
}

/// The line of a pen `width` px wide through `points`, without corners.
fn pen_line(origin: gpui::Point<Pixels>, points: impl IntoIterator<Item = [f32; 2]>, width: f32) -> PathBuilder {
    let mut line = round_stroke(width);
    let mut points = points.into_iter().map(|point| point_in(origin, point)).peekable();
    if let Some(first) = points.next() {
        line.move_to(first);
    }
    while let Some(point) = points.next() {
        match points.peek() {
            Some(next) => line.curve_to(gpui::point((point.x + next.x) / 2., (point.y + next.y) / 2.), point),
            None => line.line_to(point),
        }
    }
    line
}

/// An arrow whose box on the board is `world`, which is at `frame` on screen, along `path`. A selected
/// one glows along its line, so that its caption and its head stay readable.
fn drawn_arrow(
    arrow: &easl_desktop::Arrow, world: Frame, frame: Frame, path: &[[f64; 2]], zoom: f64, selected: bool,
    aside: Option<captions::Aside>,
) -> Div {
    let bounds = drawing_bounds(frame);
    // Too small to draw a route in.
    if tiny(frame) {
        return bounds;
    }
    let (caption, color) = (arrow.caption(), drawing_color(arrow.color));
    let Some(art) = arrow_art(world, path, zoom) else { return bounds };
    let look = ArrowLook { zoom, color, cased: arrow.color == easl_desktop::DrawingColor::Default, selected };
    let on_line = caption.and_then(|caption| chip_spot(world, path, chip_size(caption)));
    // Where its caption has room on it, a line of code that scrolled has it there again.
    let aside = aside.filter(|_| path == arrow.path() || on_line.is_none());
    let chip = aside.map(|aside| aside.chip).or(on_line);
    let zoom = zoom as f32;
    bounds.child(arrow_line(&art, frame, look))
        .children(aside.and_then(|aside| captions::leader(&art.line, frame, aside, zoom, color)))
        .children(chip.zip(caption).map(|(chip, caption)| caption_chip(caption, chip, zoom, color)))
}

/// A shape on its frame. Ink strokes are drawn with the rest of their layer in `ink`.
fn drawn_shape(object: &BoardObject, frame: Frame, zoom: f64, selected: bool, moving: bool) -> Div {
    let mut bounds = drawing_bounds(frame);
    let Some(shape) = object.shape() else { return bounds };
    let (color, width) = (drawing_color(shape.color), line_width(zoom));
    let outline = |width: f32| {
        div().absolute().top_0().left_0().size_full().border(px(width)).border_color(rgb(color))
    };
    // Too small to draw a curve in: its bounds stay as the outline of a square. A stroke of one point
    // is still a dot.
    let tiny = tiny(frame);
    let mark = (shape.kind == ShapeKind::Ink).then(|| ink_mark(&shape.ink, zoom, tiny)).flatten();
    if !tiny || mark.is_some() {
        match shape.kind {
            ShapeKind::Rect | ShapeKind::Unknown => {
                if let Some(fill) = interior(shape.fill, color) {
                    bounds = bounds.bg(fill);
                }
                bounds = bounds.child(outline(width)).children(shape_label(&shape.text, frame, zoom, false, color));
            }
            ShapeKind::Ellipse => {
                bounds = bounds.child(ellipse_art(frame, interior(shape.fill, color), color, width))
                    .children(shape_label(&shape.text, frame, zoom, true, color));
            }
            ShapeKind::Text => bounds = bounds.children(text_block(&shape.text, shape.text_size, frame, zoom, color)),
            ShapeKind::Ink if moving => {
                let (points, width) = (shape.ink.drawn(zoom), ink::pen_width(zoom));
                bounds = bounds.child(artwork(frame, arrow_reach(zoom), move |origin, window| {
                    let scale = |[x, y]: [f32; 2]| [x * zoom as f32, y * zoom as f32];
                    let path = match mark {
                        Some(ink::InkMark::Dot(point)) => ink_dot(point_in(origin, scale(point)), width),
                        Some(ink::InkMark::Line) => {
                            pen_line(origin, points.iter().copied().map(scale), width).build().ok()
                        }
                        None => None,
                    };
                    if let Some(path) = path {
                        window.paint_path(path, rgb(color));
                    }
                }));
            }
            ShapeKind::Ink => {}
        }
    } else {
        bounds = bounds.child(outline(1.));
    }
    // Clear of the shape's own line.
    bounds.when(selected, |bounds| bounds.child(
        div().absolute().top(px(-4.)).left(px(-4.)).right(px(-4.)).bottom(px(-4.)).border(px(1.5)).border_color(rgb(ACCENT)),
    ))
}

/// How an arrow draws beside its line.
#[derive(Clone, Copy)]
struct ArrowLook {
    zoom: f64,
    color: u32,
    /// It keeps clear of what it runs over, whatever color that has.
    cased: bool,
    selected: bool,
}

fn arrow_line(art: &ArrowArt, frame: Frame, look: ArrowLook) -> Canvas<()> {
    let (line, head) = (art.line.clone(), art.head);
    let width = line_width(look.zoom);
    artwork(frame, arrow_reach(look.zoom), move |origin, window| {
        let mut draw = |width: f32, color: gpui::Rgba| {
            let mut path = round_stroke(width);
            for part in [&line[..], head.as_ref().map_or(&[], |head| &head[..])] {
                for (index, &point) in part.iter().enumerate() {
                    if index == 0 {
                        path.move_to(point_in(origin, point));
                    } else {
                        path.line_to(point_in(origin, point));
                    }
                }
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        };
        if look.selected {
            draw(width + 6., tint(ACCENT, 0x59));
        } else if look.cased {
            draw(width + 2., tint(BOARD, 0xa0));
        }
        draw(width, rgb(look.color));
    })
}

/// The ink a frame shows, by layer: see `Shown`.
type InkLayers = Vec<(usize, Vec<(Arc<RenderImage>, [i64; 2])>)>;

/// A layer of ink, over the board: each of its tiles' images, at its top left corner in display
/// pixels from the board's on screen. See `InkTiles`.
fn ink_layer(tiles: Vec<(Arc<RenderImage>, [i64; 2])>) -> Canvas<()> {
    gpui::canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let scale = window.scale_factor();
            let origin =
                [bounds.origin.x, bounds.origin.y].map(|at| (f32::from(at) * scale).round());
            let side = px(ink::TILE as f32 / scale);
            for (image, [x, y]) in tiles {
                let at = gpui::point(
                    px((origin[0] + x as f32) / scale),
                    px((origin[1] + y as f32) / scale),
                );
                let tile = Bounds::new(at, gpui::size(side, side));
                // A tile is far smaller than any atlas's texture, so it always finds room.
                let _ = window.paint_image(tile, tile, Corners::default(), image, 0, false);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A text shape's own `lines`, at its `size` times 20 px times the zoom, wrapped at the width of
/// its `frame` on screen, as on the host. It shows the whole lines that fit the frame's height and
/// nothing where not one does.
fn text_block(lines: &[Box<str>], size: f64, frame: Frame, zoom: f64, color: u32) -> Option<Div> {
    let natural = text_measure::SHAPE_TEXT * size;
    let size = (natural * zoom).min(400.);
    let line = size * text_measure::SHAPE_LINE;
    let rows = whole_rows(frame.h, line);
    (rows >= 1).then(|| {
        let scale = size / natural;
        let room = (frame.w / scale) as f32;
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .max_h(pixels(rows as f64 * line))
            .overflow_hidden()
            .text_size(pixels(size))
            .line_height(pixels(line))
            .text_color(rgb(color))
            .children(lines.iter().map(|line| div().child(ZoomText::new(line.to_string(), scale as f32).room(room))))
    })
}

/// An arrow's caption, in its color, on a `chip` of the board's: see `chip_spot`.
fn caption_chip(caption: &str, chip: captions::Chip, zoom: f32, color: u32) -> Div {
    let px = |length: f32| px(length * zoom);
    let [left, top, width, height] = chip.map(px);
    div()
        .absolute()
        .left(left)
        .top(top)
        .w(width)
        .h(height)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex_none()
                .max_w(px(CAPTION_WIDTH))
                .px(px(8.))
                .rounded(px(5.))
                .border(px(1.))
                .border_color(tint(color, captions::faded(0x99, zoom)))
                .bg(rgb(BOARD))
                .text_size(px(CAPTION_TEXT))
                .line_height(px(CAPTION_ROW))
                .text_color(rgb(color))
                .text_center()
                .child(ZoomText::new(caption.to_owned(), zoom).room(CAPTION_WIDTH - 18.)),
        )
}

impl Viewer {
    fn read_error(err: TransportError) -> String {
        eprintln!("board.get failed: {err}");
        err.to_string()
    }

    fn load_capture(
        &self,
        path: PathBuf,
        board: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let preferences = self.preferences_pending.clone();
        let load = cx.background_executor().spawn(async move {
            read_reply(&path, &board)
                .map(Scene::from_snapshot)
                .map_err(Self::read_error)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = load.await;
            if let Some(preferences) = preferences {
                let _ = preferences.recv().await;
            }
            let _ = this.update_in(cx, |viewer, window, cx| {
                viewer.availability = match result {
                    Ok(scene) => {
                        viewer.install(scene, viewer.viewport(window));
                        Availability::Captured
                    }
                    Err(error) => Availability::Failed(error),
                };
                viewer.sync_note_previews();
                cx.notify();
            });
        })
    }

    fn connect_link(&mut self, link: Link, window: &mut Window, cx: &mut Context<Self>) {
        self.set_surface_link(&link, cx);
        if let Some(follower) = &mut self.live {
            follower.set_link(link);
        } else {
            self.live = Some(Follower::new(link));
        }
        self.connect(window, cx);
    }

    fn set_surface_link(&mut self, link: &Link, cx: &mut Context<Self>) {
        self.terminals.set_link(link, cx);
        self.images.link = Some(link.clone());
        self.browsers.link = Some(link.clone());
        self.web.link = Some(link.clone());
        self.code.link = Some(link.clone());
        self.changes.link = Some(link.clone());
        self.notes.link = Some(link.clone());
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.board_tabs.cancel_retry();
        self.reset_input("Connection changed", self.scene.is_some());
        let Some(live) = &mut self.live else {
            return;
        };
        live.set_viewer(self.composer.viewer());
        self.availability = Availability::Connecting;
        self.late = false;
        // Closes the last link's updates, which ends its worker; the next link waits for that.
        self.updates = None;
        let (receive, host, answers, worker) = live.connect(self.target.clone());
        if let BoardTarget::Explicit(id) | BoardTarget::Listed(OpenBoard { id, .. }) = self.target.clone() {
            self.read_pictures(&id, window, cx);
        }
        self.terminals.set_signals_host(host.clone(), cx);
        self.host = Some(host);
        self.link += 1;
        self.answers = Some(answers);
        self.sync_previews(window);
        self.sync_browser_streams(window, cx);
        // Detached, so that each worker reaches its end, where it reaps any relay it ran.
        cx.background_executor().spawn(worker).detach();
        self.receive_board_updates(receive, window, cx);
    }

    fn receive_board_updates(
        &mut self, receive: smol::channel::Receiver<BoardUpdate>, window: &mut Window, cx: &mut Context<Self>,
    ) {
        let preferences = self.preferences_pending.clone();
        let link = self.link;
        self.updates = Some(cx.spawn_in(window, async move |this, cx| {
            // The connection can open in parallel, but the first fit needs the saved size of the footer and the panel.
            if let Some(preferences) = preferences {
                let _ = preferences.recv().await;
            }
            while let Ok(update) = receive.recv().await {
                let first = this.update_in(cx, |viewer, window, cx| {
                    (viewer.view_first(&update, cx), viewer.pictures_first(&update, window, cx))
                });
                if let Ok((view, pictures)) = first {
                    if let Some(view) = view {
                        view.await;
                    }
                    if let Some(pictures) = pictures {
                        pictures.await;
                    }
                }
                if this
                    .update_in(cx, |viewer, window, cx| {
                        if viewer.link != link || viewer.draining_link(link) {
                            if viewer.update_draining_board(link, update) {
                                cx.notify();
                            }
                            return;
                        }
                        if let BoardUpdate::Late(late) = update {
                            viewer.host_is_late(late, cx);
                            return;
                        }
                        if matches!(viewer.availability, Availability::Switching)
                            && !matches!(
                                &update,
                                BoardUpdate::Selected(_)
                                    | BoardUpdate::Ended(_)
                                    | BoardUpdate::ComposerReceipts(_)
                            )
                        {
                            return;
                        }
                        if viewer.skip_closed_board(&update, window, cx) {
                            cx.notify();
                            return;
                        }
                        viewer.availability = match update {
                            BoardUpdate::RestoreRefused { root, message } => {
                                if viewer.connection.local() {
                                    viewer.lifecycle.refused(root, message);
                                    cx.notify();
                                }
                                return;
                            }
                            BoardUpdate::Sample(scene) => viewer.install_board_sample(scene, window, cx),
                            BoardUpdate::AttentionSample(_) | BoardUpdate::Late(_) => return,
                            BoardUpdate::Revalidated => viewer.revalidate_board(),
                            BoardUpdate::Closed => {
                                viewer.forget_active_notifications();
                                viewer.board_tabs.retry_succeeded();
                                viewer.reset_edits("Board closed");
                                Availability::Closed
                            }
                            BoardUpdate::Unavailable(err) => {
                                viewer.forget_active_notifications();
                                viewer.board_tabs.lose_attention(
                                    matches!(&err, TransportError::Server { code, .. } if code == "not_found"),
                                );
                                viewer.board_tabs.retry_succeeded();
                                viewer.reset_edits("Board unavailable");
                                let error = err.to_string();
                                viewer.host_failed(&error, cx);
                                Availability::Unavailable(error)
                            }
                            BoardUpdate::Selected(board) => {
                                if let Some(board) = board {
                                    viewer.target = BoardTarget::Listed(board);
                                    Availability::Connecting
                                } else {
                                    viewer.board_tabs.retry_succeeded();
                                    viewer.board_tabs.reopening = false;
                                    if !matches!(viewer.target, BoardTarget::HostOnly) {
                                        viewer.connection.ready(None, None);
                                    }
                                    Availability::EmptyHost
                                }
                            }
                            BoardUpdate::DiscoveryFailed(err) => {
                                viewer.board_tabs.retry_succeeded();
                                let error = err.to_string();
                                viewer.host_failed(&error, cx);
                                Availability::Unavailable(error)
                            }
                            BoardUpdate::Ended(err) => {
                                viewer.forget_active_notifications();
                                viewer.reset_input("Disconnected", true);
                                viewer.host = None;
                                if let Some(switcher) = &mut viewer.switcher {
                                    switcher.fail_loading(err.to_string());
                                }
                                // Find lists the board as it was: it goes with the link.
                                viewer.find = None;
                                eprintln!("board stream failed: {err}");
                                let error = err.to_string();
                                let manual = viewer.connection.connect_pending();
                                viewer.host_failed(&error, cx);
                                if !manual {
                                    if viewer.board_tabs.reopening_failed() {
                                        viewer.show_unreached(error.clone(), window, cx);
                                    }
                                    viewer.schedule_board_retry(window, cx);
                                }
                                Availability::Disconnected(error)
                            }
                            BoardUpdate::BrowserDrawers { board, drawers } => {
                                if viewer.scene.as_ref().is_some_and(|scene| scene.board == board) {
                                    viewer.images.renderer_changed();
                                    viewer.refresh_snapshots(window, cx);
                                    let (redraw, dialog) = viewer.browsers.drawers(drawers, window);
                                    if dialog {
                                        viewer.sync_browser_dialog(window, cx);
                                    }
                                    if redraw || dialog {
                                        cx.notify();
                                    }
                                }
                                return;
                            }
                            BoardUpdate::ComposerReceipts(receipts) => {
                                let mut changed = false;
                                for receipt in receipts {
                                    changed |= viewer.composer.apply_receipt(
                                        &receipt.event,
                                        &receipt.viewer,
                                        &receipt.terminal,
                                        &receipt.ids,
                                    );
                                }
                                if changed {
                                    cx.notify();
                                }
                                return;
                            }
                            BoardUpdate::CodeLocation { epoch, request, result } => {
                                viewer.checked_go_to_code(epoch, request, result, window, cx);
                                return;
                            }
                            BoardUpdate::Edited { epoch, result } => {
                                let current = viewer
                                    .scene
                                    .as_ref()
                                    .is_some_and(|scene| scene.epoch == epoch);
                                if current && viewer.edits.busy() {
                                    if let Some(edit) = viewer.scene.as_ref().and_then(|scene| viewer.edits.goes_on(&result, scene)) {
                                        viewer.send_edit(edit);
                                        cx.notify();
                                        return;
                                    }
                                    let disconnected = matches!(result, Err(TransportError::Unconfirmed | TransportError::Unsent));
                                    let finished = viewer.edits.finish(result);
                                    viewer.reveal_canvas_paste(&finished, window);
                                    match &finished {
                                        Finished::Changes(id) => viewer.show_new(id, window),
                                        Finished::Browser(id) => {
                                            viewer.show_new(id, window);
                                            viewer.attention.focus_tile = Some(id.clone());
                                        }
                                        Finished::Terminal(id) => viewer.terminal_opened(id, window),
                                        Finished::Code(id) => viewer.code_opened(id, window),
                                        Finished::Editor(id) => viewer.editor_opened(id, window),
                                        Finished::Closed(after) => viewer.tiles_closed(after, window),
                                        Finished::Ends { direction, at, terminals } => {
                                            viewer.ask_to_end(*direction, *at, terminals.clone(), window, cx);
                                        }
                                        _ => viewer.finish_edit(finished),
                                    }
                                    if disconnected {
                                        viewer.edits.pause("Disconnected");
                                    } else {
                                        viewer.drain_edits();
                                    }
                                    cx.notify();
                                }
                                return;
                            }
                        };
                        viewer.follow_asked_tab(window, cx);
                        viewer.sync_attention_tabs(window, cx);
                        viewer.sync_work(cx);
                        viewer.resume_prompts(cx);
                        viewer.sync_previews(window);
                        viewer.sync_browser_streams(window, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn install_board_sample(&mut self, scene: Scene, window: &mut Window, cx: &mut Context<Self>) -> Availability {
        let closed = scene.closed;
        let continued = matches!(self.availability, Availability::Live)
            && self.scene.as_ref().is_some_and(|old| old.board == scene.board && old.epoch == scene.epoch);
        if self.scene.as_ref().is_none_or(|old| old.board != scene.board) {
            self.connection.ready(Some(&scene.board), Some(&scene.root));
            self.ask_machines(cx);
        }
        self.install(scene, self.viewport(window));
        self.composer.read_archive(cx);
        self.open_all(cx);
        self.observe_active_notifications(continued, window, cx);
        self.board_tabs.retry_succeeded();
        if closed { Availability::Closed } else { Availability::Live }
    }

    fn revalidate_board(&mut self) -> Availability {
        self.board_tabs.retry_succeeded();
        self.board_tabs.revalidate_attention();
        Availability::Live
    }

    /// Waits for the links, terminal attaches, and clipboard helpers to stop before quitting.
    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        // The window has closed, so no key is its, and the application quits once this ends.
        self.save_board_viewport();
        let viewports = self.board_tabs.stop();
        let prompts = self.composer.save_archives();
        let agent_calls = self.agent_calls.stop();
        let notifications = self.notifications.stop();
        let preferences = self.preference_write.take();
        let setting = self.setting_write.take();
        self.settings_watch = None;
        self.code_input = CodeInput::default();
        #[cfg(target_os = "linux")]
        {
            self.keys = None;
        }
        self.updates = None;
        let texts = self.write_last_texts();
        self.edits.reset("Window closed");
        if let Some(notice) = self.edits.footer_notice() {
            eprintln!("{notice}");
        }
        self.answers = None;
        self.browser_chrome.reset();
        let images = self.images.stop();
        let terminals = self.terminals.stop(&self.browsers);
        let browsers = self.browsers.stop();
        let work = self.work.stop();
        let web = self.web.stop();
        let code = self.code.stop();
        let code_nav = self.code_nav.stop();
        let changes = self.changes.stop();
        let review = self.review.stop(self.edits.take_changes());
        let notes = self.notes.stop();
        let stopped = self.live.take().map(|live| live.stopped());
        let clipboard = clipboard::stop(cx);
        #[cfg(any(unix, windows))]
        let daemon = self.connection.daemon.clone();
        async move {
            if let Some(texts) = texts {
                texts.await;
            }
            if let Some(stopped) = stopped {
                stopped.await;
            }
            terminals.await;
            images.await;
            web.await;
            browsers.await;
            work.await;
            code.await;
            code_nav.await;
            changes.await;
            review.await;
            notes.await;
            clipboard.await;
            viewports.await;
            prompts.await;
            agent_calls.await;
            if let Some(notifications) = notifications {
                notifications.await;
            }
            if let Some(write) = preferences {
                write.await;
            }
            if let Some(write) = setting {
                write.await;
            }
            #[cfg(any(unix, windows))]
            smol::unblock(move || daemon.stop()).await;
        }
    }

    fn viewport(&self, window: &Window) -> Frame {
        self.canvas_for(window, self.work.open)
    }

    fn compact_footer(&self, width: Pixels) -> bool {
        let chrome = self.chrome_text();
        chrome != ChromeTextSize::default() && width <= chrome.px(440.)
    }

    fn footer_height(&self, width: Pixels) -> f64 {
        if self.hide_board_chrome {
            return 0.;
        }
        let base = if self.slim_footer() {
            footer::SLIM
        } else if self.live.is_some() && self.compact_footer(width) {
            FOOTER + 20.
        } else {
            FOOTER
        };
        base * f64::from(self.chrome_text().percent()) / 100.
    }

    fn canvas_for(&self, window: &Window, panel: bool) -> Frame {
        self.mod_layout(self.canvas_base(window, panel)).board
    }

    fn canvas_base(&self, window: &Window, panel: bool) -> Frame {
        let size = window.viewport_size();
        let width = f64::from(size.width);
        let panel = if panel { self.work.open_width(width) } else { 0. };
        canvas(width, size.height.into(), panel, self.work.side(), self.footer_height(size.width))
    }

    /// The top and bottom taken by the Prompt and tile bar, including on a board about to open.
    fn composer_insets(&self, scene: Option<&Scene>, viewport: Frame) -> [f64; 2] {
        let shown = (scene.is_some() || self.scene.is_some()) && self.composer_wanted();
        let above = shown.then(|| self.top_prompt(scene, viewport)).flatten();
        let bar = self.tile_bar_height(scene, shown && above.is_none());
        if !shown { return [0., bar]; }
        let row = self.mod_prompt_height(viewport).map_or(0., f64::from);
        let prompt = self.composer.height(scene, self.chrome_text()) + row;
        if let Some(top) = above { [top - viewport.y + prompt, bar] } else { [0., prompt + bar] }
    }

    fn clear_of_prompt(&self, scene: Option<&Scene>, viewport: Frame) -> Frame {
        let [top, bottom] = self.composer_insets(scene, viewport);
        Frame { y: viewport.y + top, h: (viewport.h - top - bottom).max(0.), ..viewport }
    }

    fn composer_visible(&self) -> bool {
        self.scene.is_some() && self.composer_wanted()
    }

    /// Whether a board has the bar over it.
    fn composer_wanted(&self) -> bool {
        self.composer.focused() || !self.hide_board_chrome
            && (settings::get().prompt_bar == settings::PromptBar::Always || self.composer.in_use())
    }

    /// Whether no tile waits for content of its own.
    fn previews_idle(&self) -> bool {
        self.images.idle() && self.code.idle() && self.changes.idle() && self.notes.idle() && self.miniatures.idle()
    }

    fn navigation_viewport(&self, window: &Window) -> Frame {
        self.clear_of_prompt(None, self.viewport(window))
    }

    /// The part of `viewport` that no toolbar and no prompt bar is over.
    fn clear_of_chrome(&self, viewport: Frame) -> Frame {
        self.clear_of_chrome_on(None, viewport)
    }

    /// The same over `scene`, a board that is about to be shown.
    fn clear_of_chrome_on(&self, scene: Option<&Scene>, viewport: Frame) -> Frame {
        let [top, bottom] = self.composer_insets(scene, viewport);
        let top = top.max(self.top_chrome_bottom(scene, viewport));
        Frame { y: viewport.y + top, h: (viewport.h - top - bottom).max(0.), ..viewport }
    }

    fn sync_previews(&mut self, window: &mut Window) {
        let scene = self.scene.as_ref().filter(|scene| {
            matches!(self.availability, Availability::Live) && !scene.closed && scene.opening.is_some()
        });
        let scope = scene.map(|scene| (self.link, scene.epoch));
        let retained = self.scene.as_ref();
        let tabs = &self.board_tabs;
        self.images.sync(
            retained.map(|scene| (self.link, scene.epoch)), self.generation, retained,
            |link, board| tabs.holds(link, board),
            |image| drop(window.drop_image(image)),
        );
        if !matches!(self.availability, Availability::Live) || retained.is_some_and(|scene| scene.closed) {
            self.images.pause();
        }
        if retained.is_some() && matches!(self.availability, Availability::Connecting | Availability::Disconnected(_)) {
            self.code.pause();
            self.changes.pause();
            self.notes.pause_pictures();
        } else {
            for (id, from, to) in self.code.sync(scope, self.generation, scene) {
                self.code_input.revise(&id, from, to);
            }
            self.changes.sync(scope, scene);
            self.sync_note_previews();
        }
        self.code_nav.keep(|board| self.board_tabs.has_history_board(board));
    }

    fn refresh_snapshots(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.scene.as_ref().filter(|scene| {
            matches!(self.availability, Availability::Live) && !scene.closed
        }) else {
            return;
        };
        let viewport = self.viewport(window);
        let scale = window.scale_factor();
        let camera = self.camera;
        let preview = self.edits.preview_with(self.drag.as_ref());
        let drawn_here = self.web.draws();
        let miniatures = &self.miniatures;
        self.images.refresh(scene, |object| {
            if drawn_here || !image_tiles::rendered(&object.kind) {
                return None;
            }
            let frame = object.drawable_frame()?;
            // A host snapshot cannot follow an uncommitted move or resize.
            if preview.is_some_and(|gesture| gesture.shown(object, frame) != frame) {
                return None;
            }
            let shown = camera.screen_frame(frame);
            // From afar only for the tile's picture, which is as sharp as a tile that can be read.
            let zoom = camera.zoom().max(BODY_ZOOM);
            if camera.zoom() < BODY_ZOOM && !miniatures.lacks(object) {
                return None;
            }
            let frame = Frame { w: frame.w * zoom, h: frame.h * zoom, ..shown };
            let body = graph_body(frame, zoom);
            (bodied(frame, zoom) && viewport.intersects(shown) && viewport.intersects(body))
                .then(|| image_tiles::snapshot_tier(body, scale))
        }, window, cx);
    }

    fn sync_browser_streams(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scene = self.scene.as_ref().filter(|scene| {
            matches!(self.availability, Availability::Live) && !scene.closed
        });
        if self.browsers.sync(scene.map(|scene| (self.link, scene.epoch)), window) {
            self.sync_browser_dialog(window, cx);
        }
        if let Some(scene) = &self.scene {
            self.browsers.forget(scene, window);
        }
        self.sync_web(window);
    }

    fn sync_note_previews(&mut self) {
        self.notes.sync(self.link, self.generation, self.scene.as_ref());
        if !matches!(self.availability, Availability::Live) || self.scene.as_ref().is_some_and(|scene| scene.closed) {
            self.notes.pause_pictures();
        }
    }

    fn install(&mut self, mut scene: Scene, viewport: Frame) {
        self.keep_wheel_zoom(&mut scene);
        self.follow_streamed_popup(&scene, viewport);
        self.terminals.install(&scene);
        self.browsers.prune(&scene);
        if scene.closed {
            self.reset_edits("Board closed");
        } else if self
            .scene
            .as_ref()
            .is_some_and(|old| old.epoch != scene.epoch)
        {
            self.reset_input("Board reopened", matches!(self.availability, Availability::Connecting));
        }
        self.edits.install(&scene);
        if let Some(Err(notice)) = self.drag.as_mut().map(|drag| self.edits.rebase(drag, &scene)) {
            self.drag = None;
            self.edits.notice = Some(notice.into());
        }
        if self.scene.is_none() {
            self.arrive_board(&scene, viewport);
        }
        let local = self.live.as_ref().is_some_and(|live| !matches!(live.link(), Link::Relay(_)));
        self.file_titles.install(&scene, local);
        self.board_tabs.install_attention(&scene);
        self.attention.install(&scene, self.scene.as_ref());
        self.selection.install(&scene);
        if self.entered_group.is_some() {
            if let Some(group) = self.active_group(&scene) {
                if self.selection.retain_members(group.members())
                    && matches!(self.drag, Some(Drag::Object(_)))
                {
                    self.drag = None;
                }
            } else {
                self.entered_group = None;
            }
        }
        // An answer outlives its ask only until the snapshot that shows the ask gone.
        self.answering
            .install(&scene.asks, (self.link, scene.epoch));
        let old_focus = ask_index(self.open_asks(), self.drawer_cursor.as_deref());
        // Find keeps its cursor on the object that it was on, if that still matches.
        let found = self
            .find
            .as_ref()
            .zip(self.scene.as_ref())
            .and_then(|(find, old)| Some(find.current(old)?.id.clone()));
        let scene = self.scene.insert(scene);
        self.board_view.take();
        self.graphs.sync(self.link, Some(scene));
        if let Some(find) = &mut self.find {
            find.reindex(scene, found.as_deref());
        }
        let selected = self.selection.single();
        self.composer
            .sync_scene(scene, selected, self.live.as_ref().map(Follower::link));
        if self
            .inspector
            .as_mut()
            .is_some_and(|inspector| !inspector.refresh(scene))
        {
            self.inspector = None;
        }
        self.sync_browser_chrome();
        self.generation += 1;
        if self.work.open && (self.drawer_cursor.is_some() || self.drawer && !self.work.highlighted()) {
            let asks = self.open_asks();
            // An ask that leaves hands its row to the one that takes its place.
            let focus = drawer_index(asks, self.drawer_cursor.as_deref(), old_focus.unwrap_or(0));
            if old_focus != focus
                || self.drawer_cursor.as_ref() != focus.map(|index| &asks[index].id)
            {
                self.focus_drawer(focus);
            }
        }
        self.refresh_go_to();
    }

    fn open_asks(&self) -> &[Ask] {
        self.scene.as_ref().map_or(&[], |scene| &scene.asks)
    }

    /// Puts the keys in the work panel, which opens for it, or takes them out.
    fn set_drawer(&mut self, open: bool) {
        self.drawer = open;
        if open {
            self.work.open = true;
            self.attention.focus_tile = None;
            self.terminals.blur();
            self.browsers.blur();
            self.drag = None;
            self.tool = Tool::Select;
        }
        if !open {
            self.attention.focus_ask = None;
            // A drawer that opens again must not find the keyboard typing into a note.
            self.answering.release();
        }
        if open {
            self.focus_drawer(drawer_index(self.open_asks(), self.selection.single(), 0));
        } else if !self.work.open {
            self.focus_drawer(None);
        }
    }

    fn focus_drawer(&mut self, index: Option<usize>) {
        let id = index.map(|index| &self.open_asks()[index].id);
        if self.drawer_cursor.as_ref() != id {
            self.drawer_cursor = id.cloned();
        }
        // An answer keeps the keys only while its row is highlighted.
        self.answering.highlight(self.drawer_cursor.as_deref());
        self.work.follow_ask(self.drawer_cursor.as_deref());
    }

    fn activate_ask(&mut self, index: usize, viewport: Frame) {
        let ask = &self.scene.as_ref().unwrap().asks[index];
        select_ask(ask, &mut self.selection, &mut self.camera, viewport);
        self.reveal_selected();
        self.reconcile_group_selection();
        if self.drawer {
            self.focus_drawer(Some(index));
        }
    }

    fn context_frame(&self, id: &str) -> Option<Frame> {
        self.scene.as_ref()?.ask_context_target(id)?.1
    }

    fn show_link_target(&mut self, id: &str, frame: Frame, window: &Window) {
        self.show_link_target_with_prompt(id, frame, window, false);
    }

    fn show_link_target_with_prompt(&mut self, id: &str, frame: Frame, window: &Window, reserve_prompt: bool) {
        self.clear_walk();
        let board = self.viewport(window);
        let viewport = if reserve_prompt || self.composer_visible() && self.top_prompt(None, board).is_some() {
            self.clear_of_prompt(None, board)
        } else { board };
        let mut destination = nav_history::reveal(self.camera, frame, viewport);
        let shown = destination.screen_frame(frame);
        if let Some(toolbar) = self.view_below_toolbar(board, shown) {
            let y = toolbar.y.max(viewport.y);
            let clear = Frame { y, h: (viewport.y + viewport.h - y).max(0.), ..viewport };
            if shown.w <= clear.w && shown.h <= clear.h {
                // It keeps its zoom, though it has less room around it: the text of a tile is sharpest at 100%.
                destination.center_on(frame, clear);
            } else {
                destination = nav_history::reveal(self.camera, frame, clear);
            }
        }
        self.navigation.jump(
            &mut self.camera,
            &mut self.selection,
            destination,
            id,
            self.availability.records_navigation(),
        );
        self.reconcile_group_selection();
        self.reveal_selected();
        self.terminals.blur();
        self.browsers.blur();
        self.link_notice = None;
    }

    fn reveal_selected(&mut self) {
        self.reveal = self.scene.as_ref().zip(self.selection.single())
            .filter(|_| self.availability.records_navigation())
            .map(|(scene, id)| scene_chrome::Reveal::new(self.link, scene, id));
    }

    fn open_note_link(&mut self, source: &str, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.tool != Tool::Select || self.space_down || self.drag.is_some()
            || self.dialogs().into_iter().any(|open| open) || self.drawer
        {
            return;
        }
        self.release_composer();
        let target = (|| {
            let scene = self.scene.as_ref().filter(|_| matches!(self.availability, Availability::Live))
                .ok_or("The source board is not open.")?;
            let target = nav_history::Target::note(url).ok_or("Invalid object link.")?;
            let object = target.resolve(scene, source)?;
            let frame = object.drawable_frame().filter(|_| scene.objects.iter().any(|shown| shown.id == object.id))
                .ok_or("The linked object is not visible on this board.")?;
            Ok((object.id.clone(), frame))
        })();
        match target {
            Ok((id, frame)) => {
                self.show_link_target(&id, frame, window);
                self.acknowledge_selection(false, cx);
                self.keyboard.focus(window, cx);
            }
            Err(message) => self.link_notice = Some((source.to_owned(), message)),
        }
        cx.notify();
    }

    fn history_destination(&self, step: nav_history::Step) -> Option<nav_history::Destination> {
        self.navigation.destination(step, |key| self.board_tabs.has_history_board(key))
    }

    fn navigate(&mut self, step: nav_history::Step, window: &mut Window, cx: &mut Context<Self>) {
        if self.navigation_takes_text()
            || self.drag.is_some()
            || !self.availability.records_navigation()
            || self.board_tabs.landing.is_some()
        {
            return;
        }
        let Some(dest) = self.history_destination(step) else { return };
        if let Some(board) = self.navigation.destination_board(dest).cloned()
            && self.board_tabs.active_key() != Some(&board)
        {
            self.land_on_tab(board, attention::Landing::History(step), window, cx);
            return;
        }
        self.finish_navigation(dest, window, cx);
    }

    fn finish_navigation(&mut self, dest: nav_history::Destination, window: &mut Window, cx: &mut Context<Self>) {
        use nav_history::Focus;

        let focus = self.navigation.focus(dest);
        let code = self.navigation.code(dest);
        let anchor = center(self.viewport(window));
        let Some(scene) = &self.scene else { return };
        self.navigation.apply(dest, &mut self.camera, &mut self.selection, scene, anchor);
        self.reconcile_group_selection();
        self.clear_walk();
        self.leave_tile(window, cx);
        match &focus {
            Some(Focus::Typing) => {
                self.set_drawer(false);
                self.focus_attention_selection();
                self.finish_attention_focus(window);
            }
            Some(Focus::Drawer { cursor, toured_ask }) => {
                self.set_drawer(true);
                self.focus_drawer(drawer_index(self.open_asks(), cursor.as_deref(), 0));
                self.attention.focus_ask = toured_ask.as_ref().filter(|id| {
                    self.selection.single() == Some(id.as_str()) && Self::open_ask(&self.scene, id).is_some()
                }).cloned();
            }
            Some(Focus::Canvas) => self.set_drawer(false),
            None => {}
        }
        if let Some((id, view)) = code {
            self.code.restore(&id, view);
        }
        self.acknowledge_selection(matches!(focus, Some(Focus::Typing)), cx);
        self.link_notice = None;
        cx.notify();
    }

    fn navigation_takes_text(&self) -> bool {
        self.dialogs().into_iter().any(|open| open)
            || self.composer.focused()
            || self.code_input.finding()
            || self.filters_changes()
            || self.code_input.dragging()
            || !matches!(self.answering.keys(), Keys::Browse)
    }

    fn clear_walk(&mut self) {
        self.walk.clear();
        if matches!(self.edits.notice.as_deref(), Some("First step" | "Last step")) {
            self.edits.notice = None;
        }
    }

    /// What a key or a command does counts from where the last step leads.
    pub(super) fn finish_glide(&mut self) {
        if let Some(glide) = self.glide.take() {
            glide.finish(&mut self.camera);
        }
    }

    fn step_walkthrough(
        &mut self,
        heading: walkthrough::Heading,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use walkthrough::{Destination, Heading};

        if !self.availability.records_navigation()
            || self.navigation_takes_text()
            || self.drawer
            || self.space_down
            || self.drag.is_some()
            || self.edits.preview().is_some()
            || self.terminals.pointer_active()
            || self.browsers.dragging()
            || self.zoom_clamp.is_some()
        {
            return false;
        }
        let viewport = self.navigation_viewport(window);
        if viewport.w <= 0. || viewport.h <= 0. {
            return false;
        }
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else {
            return false;
        };
        let Some(target) = self.walk.step(scene, &self.selection, heading, self.camera.world(center(viewport))) else {
            return true;
        };
        let (object, authored) = match target {
            Destination::Tile(object) => (object, false),
            Destination::Stop(object) => (object, true),
            Destination::End => {
                let notice = if heading == Heading::Left { "First step" } else { "Last step" };
                if self.edits.notice.as_deref() != Some(notice) {
                    self.edits.notice = Some(notice.into());
                    cx.notify();
                }
                return true;
            }
        };
        let Some(destination) = nav_history::present(self.camera, scene, object, viewport, authored) else {
            return true;
        };
        self.terminals.cancel_scroll(&self.browsers);
        self.glide = nav_history::Glide::new(self.camera, destination, viewport);
        self.navigation.jump(&mut self.camera, &mut self.selection, destination, &object.id, true);
        self.reconcile_group_selection();
        self.leave_tile(window, cx);
        if matches!(self.availability, Availability::Live)
            && let Some(object) = self.selection.single().and_then(|id| self.scene.as_ref()?.object(id))
        {
            let zoom = self.camera.zoom();
            match object.kind {
                Kind::Terminal => self.terminals.focus_ready(&object.id, zoom),
                Kind::Browser => self.browsers.focus_ready(object, self.camera.screen_frame(object.frame), zoom),
                _ => {}
            }
        }
        if matches!(self.edits.notice.as_deref(), Some("First step" | "Last step")) {
            self.edits.notice = None;
        }
        self.link_notice = None;
        cx.notify();
        self.acknowledge_selection(self.terminals.typing().is_some(), cx);
        true
    }

    fn can_answer(&self) -> bool {
        // A picture has the buttons that the window has.
        self.answers.is_some() || self.picture.is_some()
    }

    fn answer_mode(&self) -> AnswerMode {
        match self.answering.keys() {
            Keys::Orphaned => return AnswerMode::Orphaned,
            Keys::Compose { ask, typing, .. } => {
                if let Some(ask) = self.open_asks().iter().find(|open| &open.id == ask)
                    && let Some(draft) = self.answering.draft(&ask.id)
                {
                    let review = self.answering.review(ask).is_some();
                    if *typing {
                        return AnswerMode::Typing { review };
                    }
                    if !draft.busy() {
                        return AnswerMode::Choosing {
                            options: !ask.options.is_empty(),
                            review,
                        };
                    }
                }
            }
            Keys::Browse => {}
        }
        if self.can_answer() && self.drawer_cursor.is_some() {
            AnswerMode::Offered
        } else {
            AnswerMode::Idle
        }
    }

    /// The open ask `id`, borrowed apart from the rest of the viewer.
    fn open_ask<'a>(scene: &'a Option<Scene>, id: &str) -> Option<&'a Ask> {
        scene.as_ref()?.asks.iter().find(|ask| ask.id == id)
    }

    /// `A`: starts an answer to the highlighted ask, or takes up the one in progress. It sends
    /// nothing.
    fn begin_answer(&mut self) {
        if !self.can_answer() {
            return;
        }
        let Some(id) = self.drawer_cursor.clone() else {
            return;
        };
        if let Some(ask) = Self::open_ask(&self.scene, &id) {
            self.answering.place = Place::Panel;
            self.answering.begin(ask);
            self.reveal(&id);
        }
    }

    /// Scrolls the drawer so that the whole of the highlighted ask's row shows: an answer in
    /// progress makes its row taller than the ask's detail.
    fn reveal(&self, ask_id: &str) {
        if self.drawer_cursor.as_deref() == Some(ask_id) {
            self.work.reveal();
        }
    }

    /// A click on an option picks it, or unpicks it. It sends nothing.
    fn click_option(&mut self, ask_id: &str, option_id: &str) {
        if !self.can_answer() {
            return;
        }
        let Some(ask) = Self::open_ask(&self.scene, ask_id) else {
            return;
        };
        if let Some(index) = ask.options.iter().position(|option| option.id == option_id) {
            self.answering.click_option(ask, index);
            if self.answering.composing(ask_id) {
                self.yield_to_ask();
            }
            self.reveal(ask_id);
        }
    }

    /// A click on the note puts the keyboard in it.
    fn click_note(&mut self, ask_id: &str) {
        if !self.can_answer() {
            return;
        }
        if let Some(ask) = Self::open_ask(&self.scene, ask_id) {
            self.answering.click_note(ask);
            self.yield_to_ask();
            self.reveal(ask_id);
        }
    }

    fn yield_to_ask(&mut self) {
        self.release_composer();
        self.terminals.blur();
        self.browsers.blur();
    }

    fn release_composer(&mut self) -> bool {
        self.prior_input = None;
        let focused = self.composer.focused();
        if focused {
            self.composer.close();
        }
        focused
    }

    /// Composer is the input owner only when no higher dialog already has the keys and IME.
    pub(super) fn composer_owns_input(&self) -> bool {
        self.composer.focused() && !self.dialogs().into_iter().any(|open| open)
    }

    fn capture_prior(&self) -> Option<SavedInput> {
        let scene = self.scene.as_ref()?;
        let selected = self.selection.single();
        let owner = if let Some(id) = self.terminals.typing().filter(|id| Some(*id) == selected) {
            PriorInput::Terminal(id.to_owned())
        } else if let Some(ticket) = self.browsers.typing_ticket(selected) {
            PriorInput::Browser(ticket)
        } else if let Keys::Compose { ask, typing, .. } = self.answering.keys() {
            PriorInput::Ask {
                id: ask.clone(),
                typing: *typing,
            }
        } else {
            return None;
        };
        Some(SavedInput {
            view: (self.link, scene.epoch),
            board: scene.board.clone(),
            owner,
        })
    }

    pub(super) fn restore_prior(&mut self) {
        self.latch_key();
        if let Some(saved) = self.prior_input.take() {
            self.restore_input(saved);
        }
    }

    fn restore_input(&mut self, saved: SavedInput) {
        if !self.scene.as_ref().is_some_and(|scene| {
            !scene.closed && (self.link, scene.epoch) == saved.view && scene.board == saved.board
        }) {
            return;
        }
        match saved.owner {
            PriorInput::Terminal(id)
                if self.selection.single() == Some(id.as_str())
                    && self.scene.as_ref().and_then(|scene| scene.object(&id))
                        .is_some_and(|object| object.kind == Kind::Terminal) =>
            {
                self.type_in_terminal(id)
            }
            PriorInput::Browser(ticket) => {
                self.browsers.resume_typing(ticket, self.selection.single())
            }
            PriorInput::Ask { id, typing }
                if match self.answering.place {
                    Place::Panel => self.drawer_cursor.as_deref() == Some(&id),
                    Place::Tile => self.selection.single() == Some(id.as_str()),
                } =>
            {
                self.answering.resume(&id, typing);
            }
            _ => {}
        }
    }

    /// One reconcile of parked receipts on this live connection. No timer while offline.
    pub(super) fn resume_prompts(&mut self, cx: &mut Context<Self>) {
        if self.host.is_none()
            || !matches!(
                self.availability,
                Availability::Live | Availability::Closed | Availability::EmptyHost
            )
        {
            return;
        }
        let Some((ticket, calls)) = self
            .live
            .as_ref()
            .and_then(|live| self.composer.take_resume(live.link(), self.link))
        else {
            return;
        };
        self.pump_composer(ticket, calls, cx);
    }

    /// The Answer button: sends, or keeps an answer for a question that changed, as Enter does.
    fn confirm(&mut self, ask_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ask) = Self::open_ask(&self.scene, ask_id) else {
            return;
        };
        if let Act::Send(id) = self.answering.confirm(ask) {
            self.submit(&id, window, cx);
        }
    }

    /// Why an answer failed, in the user's words. One that went unsent because the host closed
    /// the board, or closed it and opened it again after the answer was composed in `view`, says
    /// so.
    fn failure(&self, error: &TransportError, view: View) -> String {
        match (error, &self.availability) {
            (TransportError::Unsent, Availability::Closed) => {
                "Not sent: the board is closed".into()
            }
            (TransportError::Unsent, _)
                if view.0 == self.link && view != self.answering.view() =>
            {
                "Not sent: the board reopened".into()
            }
            _ => explain(error),
        }
    }

    /// Sends the answer drafted for `id`: the one request the viewer writes besides reading the
    /// board. The host's reply, an `object.update` that the viewer awaits off the UI thread, is
    /// all that shows in the drawer until the board itself shows the ask gone.
    fn submit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        // The view that the board shows, which the answer was composed or kept in.
        let view = self.answering.view();
        // Whether the link can take an answer comes first: one that cannot go copies none of its
        // note.
        let live = matches!(self.availability, Availability::Live)
            && view.0 == self.link
            && self.scene.as_ref().is_some_and(|scene| !scene.closed);
        let Some(answers) = self.answers.clone().filter(|_| live) else {
            let problem = self.failure(&TransportError::Unsent, view);
            self.answering.settle(id, Err(problem));
            return;
        };
        let Some(answer) =
            Self::open_ask(&self.scene, id).and_then(|ask| self.answering.answer(ask))
        else {
            return;
        };
        let board = self.board_tabs.active_key().cloned();
        let step = self.edits.question_step();
        let task = cx.spawn_in(window, {
            let id = id.to_owned();
            async move |this, cx| {
                let result = answers.submit(answer, step.clone()).await;
                let _ = this.update_in(cx, |viewer, _, cx| {
                    if result.is_ok() {
                        viewer.edits.question_landed(&step);
                    }
                    let outcome = result.map(drop).map_err(|error| {
                        eprintln!("answer to {id} failed: {error}");
                        viewer.failure(&error, view)
                    });
                    if viewer.settle_board_answer(board.as_ref(), &id, outcome) {
                        viewer.reveal(&id);
                        cx.notify();
                    }
                });
            }
        });
        self.answering.sending(id, task);
    }

    /// Reads the clipboard off the UI thread for the paste `target`, and hands its text, made
    /// ready off the UI thread too, to [`Answering::paste`], which places it in the note that
    /// asked for it. Pastes do not wait for each other: each lands where it was asked for.
    fn paste(&mut self, target: PasteTarget, cx: &mut Context<Self>) {
        let pasted = clipboard::text(cx, target.session(), target.id());
        cx.spawn(async move |this, cx| {
            let pasted = pasted.await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.answering.paste(target, pasted) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Puts `text`, which a Cut took from a field, on the clipboard off the UI thread. If the
    /// clipboard does not take it in time, `back` hands it back to the field, where the Cut keeps
    /// its place, else it says that the clipboard took it with None, in `window`. `back` returns
    /// whether what shows changed.
    pub(super) fn cut(
        window: &Window,
        cx: &mut Context<Self>,
        text: String,
        back: impl FnOnce(&mut Self, Option<String>, &mut Window, &mut Context<Self>) -> bool + 'static,
    ) {
        let written = clipboard::write(cx, text.clone());
        cx.spawn_in(window, async move |this, cx| {
            let lost = (!written.await).then_some(text);
            let _ = this.update_in(cx, |viewer, window, cx| {
                if back(viewer, lost, window, cx) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// A key that opened or closed a dialog does nothing more until it comes up, though X11
    /// reports its repeats as presses of their own: a held `i`, `/`, `b`, or Enter opens once,
    /// and neither closes what it opened nor types into it.
    fn key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_glide();
        self.agent_calls.acted();
        if self.point_key(&event.keystroke.key, cx) {
            return cx.stop_propagation();
        }
        let Some((held, key_id)) = self.held(event) else {
            if self.step_keys.contains(&StepKeyId::new(event.native_key_code, &event.keystroke.key))
                || self.dialogs().into_iter().any(|open| open)
                || self.composer.focused()
                || self.answering.typing_note().is_some()
                || self.edits.texts.open.is_some()
                || self.code_input.finding()
                || self.filters_changes()
                || self.terminals.typing().is_some()
                || self.browsers.typing(self.selection.single())
            {
                cx.stop_propagation();
            }
            return;
        };
        if held && self.repeat_tile_step_key(event, &key_id, self.keyboard.is_focused(window), window, cx) {
            return;
        }
        // Mod buttons keep the viewer's focus and pass every key through held(), including X11.
        if self.mod_key(event, held, window, cx) {
            return cx.stop_propagation();
        }
        if self.confirmation.is_some() {
            cx.stop_propagation();
            if !held && self.confirmation_key(&event.keystroke, cx) {
                self.latch_key();
                cx.notify();
            }
            return;
        }
        if self.browsers.dialog().is_some() {
            let held = self.answering.held(&event.keystroke, held);
            self.browser_dialog_key(&typed_key(event), held, window, cx);
            return;
        }
        if !held {
            self.attention.focus_tile = None;
            if !self.answers_discard(event) && self.review.drop_question() {
                cx.notify();
            }
        }
        let dialogs = self.dialogs();
        let key = &event.keystroke;
        let dialog_open = dialogs.into_iter().any(|open| open);
        let composing = !dialog_open && self.composer.focused();
        // A chord that is set anew is only that.
        if dialog_open && !held && !self.shortcuts.is_open() && self.app_shortcut(key) == Some(Action::Quit) {
            cx.stop_propagation();
            return window.remove_window();
        }
        // Their own chords type nothing, so they also act from a text. One that the user set might.
        if self.default_tile_step_key(event, held, key_id.clone(), self.keyboard.is_focused(window), window, cx) {
            return;
        }
        if !dialog_open && !composing && self.question_text_key(event, cx) {
            return;
        }
        // Before every shortcut that a character or the text's own chords could be.
        if !dialog_open && !composing && self.text_key(event, held, window, cx) {
            return;
        }
        let in_terminal = !dialog_open && !composing && self.terminals.typing().is_some()
            && self.terminals.typing() == self.selection.single();
        let action = if dialog_open || (composing && !key.modifiers.modified()) {
            None
        } else if in_terminal {
            self.shortcuts.lookup_from_terminal(key)
        } else {
            // The chords that a terminal leaves to the app mean the same on the board.
            self.app_shortcut(key).filter(|action| !action.is_drawing()).or_else(|| {
                self.shortcuts.lookup_from_terminal(key).filter(|_| self.browser_typing(window).is_none())
            })
        };
        if !dialog_open
            && self.tool == Tool::Move
            && shortcut(key) == Some("escape")
            && self.drag.as_ref().is_some_and(Drag::canvas)
        {
            cx.stop_propagation();
            if !held {
                self.cancel_tool(cx);
                self.latch_key();
            }
            return;
        }
        // The default Write Prompt chord deliberately opens even from a typing tile or ask, and any
        // chord that a terminal leaves to the app does from there.
        if action == Some(Action::WritePrompt)
            && if in_terminal { !self.tile_editing_shortcut(key, window) } else { self.shortcuts.is_default(Action::WritePrompt) }
        {
            cx.stop_propagation();
            if !held {
                self.app_action(Action::WritePrompt, window, cx);
            }
            return;
        }
        if let Some(action @ (Action::HideBoardChrome | Action::IncreaseChromeTextSize
            | Action::DecreaseChromeTextSize | Action::ResetChromeTextSize
            | Action::AllowDiagonalBoardScrolling | Action::LassoSelection)) = action
            && self.keyboard.is_focused(window)
            && matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
            && !self.tile_editing_shortcut(key, window)
            && !self.code_input.finding()
            && !self.filters_changes()
            && self.answering.typing_note().is_none()
        {
            cx.stop_propagation();
            if !held {
                self.app_action(action, window, cx);
                self.capture_navigation_key(event);
            }
            return;
        }
        if action == Some(Action::GoTo)
            && !held
            && self.keyboard.is_focused(window)
            && matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
            && !self.tile_editing_shortcut(key, window)
            && self.open_go_to(window, cx)
        {
            self.capture_navigation_key(event);
            cx.stop_propagation();
            return;
        }
        let attention_action = match action {
            Some(Action::GoToNextNeedsYou | Action::ClearAttention) => true,
            Some(Action::NavigateBack | Action::NavigateForward) => {
                let step = if action == Some(Action::NavigateBack) {
                    nav_history::Step::Back
                } else {
                    nav_history::Step::Forward
                };
                self.history_destination(step).is_some_and(|dest| self.navigation.is_attention(dest))
            }
            _ => false,
        };
        if attention_action
            && !self.navigation_takes_text()
            && self.keyboard.is_focused(window)
            && matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
            && !self.tile_editing_shortcut(key, window)
        {
            if !held {
                self.app_action(action.unwrap(), window, cx);
                self.capture_navigation_key(event);
            }
            cx.stop_propagation();
            return;
        }
        if !dialog_open
            && self.board_tab_key(key, held, window, cx)
        {
            return;
        }
        if composing {
            if let Some(action @ (Action::MentionCurrent | Action::RemoveLastMention | Action::PasteMentions)) = action
                && self.shortcuts.is_default(action)
            {
                cx.stop_propagation();
                if !held {
                    self.app_action(action, window, cx);
                }
                return;
            }
            if action == Some(Action::Address) {
                cx.stop_propagation();
                if !held {
                    self.app_action(Action::Address, window, cx);
                    if self.browser_chrome.active() {
                        self.latch_key();
                    }
                }
                return;
            }
            let typed = typed_key(event);
            let held = self.answering.held(&event.keystroke, held);
            if (typed.modifiers.control != typed.modifiers.platform)
                && !typed.modifiers.alt
                && !typed.modifiers.shift
                && !typed.modifiers.function
                && typed.key == "r"
                && (self.availability.retries()
                    || self.board_tabs.reconnecting()
                    || self.live.as_ref().is_some_and(|live| self.composer.checking(live.link())))
            {
                cx.stop_propagation();
                if !held {
                    self.connect(window, cx);
                    cx.notify();
                }
            } else if held && (typed.key == "escape"
                || (typed.key == "enter" && (typed.modifiers.control || typed.modifiers.platform)))
            {
                cx.stop_propagation();
            } else {
                self.composer_key(&typed, window, cx);
            }
            return;
        }
        if self.shortcuts.is_open() {
            cx.stop_propagation();
            self.shortcut_key(key, held, cx);
        } else if self.settings_window.is_some() {
            cx.stop_propagation();
            self.settings_key(key, held, window, cx);
        } else if self.menu.is_some() {
            cx.stop_propagation();
            self.menu_key(&event.keystroke, held, window, cx);
        } else if self.browser_chrome.active() {
            let held = self.answering.held(&event.keystroke, held);
            self.browser_chrome_key(&typed_key(event), held, window, cx);
        } else if dialog_open {
            self.take_key(event, held, window, cx);
        } else if !held && self.context_menu_key(key, window) {
            cx.stop_propagation();
            self.context_menu_from_key(window, cx);
        } else if !held && key.key == "f10" && !key.modifiers.modified() && !key.modifiers.shift && self.board_has_keys(window) {
            cx.stop_propagation();
            self.app_menu_from_key(window, cx);
        } else if (action.is_none() || !key.modifiers.modified()) && self.keep_early_key(event, held, window) {
            cx.stop_propagation();
        } else {
            let heading = action.and_then(Action::walk_heading);
            if let Some(heading) = heading
                && !held
                && !self.answering.repeats(key)
                && self.keyboard.is_focused(window)
                && matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
                && !self.tile_editing_shortcut(key, window)
            {
                if self.code_key(event, held, false, window, cx) {
                    return;
                }
                if self.step_walkthrough(heading, window, cx) {
                    self.capture_navigation_key(event);
                    cx.stop_propagation();
                    return;
                }
            }
            // Rebound tile-step chords must not steal physical editing shortcuts or AltGr text from a focused tile.
            let action = action.filter(|action| {
                !action.goes_through_tiles()
                    || (matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
                        && !self.tile_editing_shortcut(key, window))
            });
            let zoom = matches!(action, Some(Action::ZoomContentIn | Action::ZoomContentOut | Action::ResetContentZoom));
            // From a terminal only what acts there got this far.
            let tile_command = zoom || action == Some(Action::LeaveTile)
                || in_terminal && heading.is_none() && action.is_some()
                || action.is_some_and(Action::acts_from_tile)
                || matches!(action, Some(Action::Address | Action::ReloadPage))
                    && self.browser_typing(window).is_some();
            if self.browser_find_key(event, held, action == Some(Action::Find), window, cx) {
                return;
            }
            // The physical editing chords still belong to the tile after a canvas rebind.
            if (!tile_command || Replay::shortcut(key).is_some())
                && (self.terminal_key(event, held, window, cx) || self.browser_key(event, held, window, cx))
            {
                return;
            }
            if self.code_key(event, held, action == Some(Action::Find), window, cx)
                || self.changes_key(event, held, window, cx)
            {
                return;
            }
            if let Some(action) = action.filter(|_| heading.is_none())
                && self.keyboard.is_focused(window)
                && (matches!(self.answering.keys(), Keys::Browse) || zoom && self.answering.place == Place::Tile
                    || action == Action::Quit && self.answering.typing_note().is_none())
            {
                cx.stop_propagation();
                if action.goes_through_tiles() {
                    if !held {
                        self.begin_tile_step_key(event, key_id, action, false, window, cx);
                    }
                } else if !held && !self.answering.repeats(key) {
                    self.app_action(action, window, cx);
                }
            } else {
                self.take_key(event, held, window, cx);
            }
        }
        if self.dialogs() != dialogs {
            self.latch_key();
        }
    }

    fn capture_navigation_key(&mut self, event: &gpui::KeyDownEvent) {
        self.step_keys.capture(StepKeyId::new(event.native_key_code, &event.keystroke.key));
        #[cfg(target_os = "linux")]
        if let Some(keys) = &mut self.keys {
            keys.capture_press();
        }
    }

    /// Owns repeats of a physical key that began a tile-step or preset-zoom chord until key-up,
    /// so lifting modifiers early never leaks bare or partial keys into a focused surface.
    fn repeat_tile_step_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        key_id: &StepKeyId<'_>,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((action, from_text)) = self.step_keys.tile_step(key_id) else {
            return false;
        };
        cx.stop_propagation();
        let dialog_open = self.dialogs().into_iter().any(|open| open);
        let chord_matches = !dialog_open
            && self.confirmation.is_none()
            && self.browsers.dialog().is_none()
            && focused
            && if from_text {
                self.app_shortcut(&event.keystroke) == Some(action)
                    && self.shortcuts.is_default(action)
            } else {
                (self.app_shortcut(&event.keystroke) == Some(action)
                    || self.shortcuts.lookup_from_terminal(&event.keystroke) == Some(action))
                    && matches!(typed_key(event), std::borrow::Cow::Borrowed(_))
                    && !self.tile_editing_shortcut(&event.keystroke, window)
                    && !self.composer.focused()
                    && self.edits.texts.open.is_none()
                    && !self.code_input.finding()
                    && !self.filters_changes()
                    && matches!(self.answering.keys(), Keys::Browse)
            };
        if chord_matches {
            self.step_key(action, true, window, cx);
        } else {
            self.demote_tile_step_key(event, key_id);
        }
        true
    }

    /// Runs a default Hyper+arrow tile/preset-zoom shortcut from any focused board, text, or link surface.
    fn default_tile_step_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        held: bool,
        key_id: StepKeyId<'static>,
        focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.dialogs().into_iter().any(|open| open)
            || self.confirmation.is_some()
            || self.browsers.dialog().is_some()
            || !focused
        {
            return false;
        }
        let Some(action) = self
            .app_shortcut(&event.keystroke)
            .filter(|action| action.goes_through_tiles())
            .filter(|&action| self.shortcuts.is_default(action))
        else {
            return false;
        };
        cx.stop_propagation();
        if !held {
            self.begin_tile_step_key(event, key_id, action, true, window, cx);
        }
        true
    }

    fn begin_tile_step_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        id: StepKeyId<'static>,
        action: Action,
        from_text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_glide();
        self.step_key(action, false, window, cx);
        // Leaving a note editor latches its closing key; keep an owned repeating chord unlatched.
        self.answering.lift();
        #[cfg(target_os = "linux")]
        let x11_code = self.keys.as_mut().and_then(|keys| {
            keys.unlatch_last();
            keys.last_press()
        });
        let key_up = StepKeys::owned(StepKeyId::new(event.native_key_code, &event.keystroke.key));
        self.step_keys.own_tile_step(HeldTileStep {
            id,
            key_up,
            #[cfg(target_os = "linux")]
            x11_code,
            action,
            from_text,
        });
    }

    fn demote_tile_step_key(&mut self, event: &gpui::KeyDownEvent, id: &StepKeyId<'_>) {
        if let Some(held) = self.step_keys.take_tile_step(id) {
            self.step_keys.capture(held.key_up);
            self.tile_bar.end_key_run();
        }
        self.capture_navigation_key(event);
    }

    fn tile_editing_shortcut(&self, key: &gpui::Keystroke, window: &Window) -> bool {
        let selected = self.selection.single();
        if self.terminals.typing().is_some_and(|id| Some(id) == selected) {
            let m = key.modifiers;
            let primary = m.control != m.platform && !m.alt && !m.shift && !m.function;
            crate::terminal::release_focus(key)
                || terminal_view::terminal_clipboard_key(key, "c")
                || terminal_view::terminal_clipboard_key(key, "v")
                || Replay::shortcut(key).is_some()
                || primary && matches!(key.key.as_str(), "a" | "c" | "v" | "x")
        } else {
            self.browser_typing(window).is_some() && browser_tiles::editing_shortcut(key)
        }
    }

    fn key_up(&mut self, event: &gpui::KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let id = StepKeyId::new(event.native_key_code, &key.key);
        let tile_step_up = self.step_keys.release_tile_step(&id);
        if tile_step_up {
            self.tile_bar.end_key_run();
        }
        let step_up = self.step_keys.release(&id);
        if tile_step_up || step_up {
            cx.stop_propagation();
        } else {
            self.browser_key_up(key, window, cx);
            self.terminal_key_up(key, window);
        }
        self.answering.key_up(key);
        if key.key == "space" {
            self.space_down = false;
        }
        self.settle_keys(cx);
    }

    /// A key opened or closed a dialog, or armed a deferred choice. Ignore it until key-up.
    fn latch_key(&mut self) {
        Self::latch_keys(
            &mut self.answering,
            #[cfg(target_os = "linux")]
            &mut self.keys,
        );
    }

    fn latch_keys(
        answering: &mut Answering,
        #[cfg(target_os = "linux")] keys: &mut Option<X11Keys>,
    ) {
        answering.latch();
        #[cfg(target_os = "linux")]
        if let Some(keys) = keys {
            keys.latch();
        }
    }

    /// Whether `event` repeats a key held down, or None if its press was captured by a Step or a
    /// dialog. X11 reports a repeat as a press, and GPUI drops some releases, so there
    /// the window's own record of its keys says, by keycode ([`X11Keys`]), and a press that
    /// repeats nothing lifts the answers' latch from the key that it held: that key came up, or
    /// another went down. Elsewhere the platform reports repeats, and Step captures match
    /// only the native key code (or the exact name for events without a code).
    fn held(&mut self, event: &gpui::KeyDownEvent) -> Option<(bool, StepKeyId<'static>)> {
        let step_key = StepKeyId::new(event.native_key_code, &event.keystroke.key);
        let picker = self.find.as_ref().and_then(Find::go_to_session);
        #[cfg(target_os = "linux")]
        if self.keys.is_some() {
            use crate::keyboard::KeyDown;

            let press = self.with_keys(|keys| keys.press(&event.keystroke));
            self.browser_releases();
            match press {
                // A true overflow has already applied the dropped prefix, including releases.
                // Don't route an unpaired callback as a fresh shortcut.
                Some(KeyDown::Overflow) => return None,
                Some(KeyDown::Observed(press)) => {
                    if event.keystroke.key == "space" {
                        self.space_key = Some(press.code);
                    }
                    if press.latched {
                        return None;
                    }
                    let id = StepKeyId::Physical(event.native_key_code.unwrap_or(u32::from(press.code)));
                    if !press.repeat {
                        if self.step_keys.release_tile_step(&id) || self.step_keys.release_tile_step(&step_key) {
                            self.tile_bar.end_key_run();
                        }
                        self.step_keys.release(&step_key);
                        self.answering.lift();
                    }
                    return self.step_keys.picker_press(id.clone(), picker, press.repeat)
                        .then_some((press.repeat, id));
                }
                _ if event.keystroke.key == "space" => self.space_key = None,
                _ => {}
            }
        }
        let id = StepKeys::owned(step_key);
        if !event.is_held {
            if self.step_keys.release_tile_step(&id) {
                self.tile_bar.end_key_run();
            }
            self.step_keys.release(&id);
        } else if self.step_keys.contains(&id) {
            return None;
        }
        (self.step_keys.picker_press(id.clone(), picker, event.is_held)
            && !self.answering.latched(&event.keystroke)).then_some((event.is_held, id))
    }

    /// Takes the releases that the window's own record of its keys has before its next press or
    /// click, once GPUI has reported a key going up or the modifiers changing, which every release
    /// that GPUI drops is followed by: Space comes up there even when GPUI drops its release.
    fn settle_keys(&mut self, _cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        self.follow_keys(X11Keys::settle, _cx);
    }

    /// Follows the window's own record of its keys with `follow`: Space comes up there, as of
    /// what it has taken, even when GPUI drops its release.
    #[cfg(target_os = "linux")]
    fn follow_keys(&mut self, follow: impl FnOnce(&mut X11Keys) -> Result<(), ConnectionError>, cx: &mut Context<Self>) {
        let space = self.space_key;
        let up = self.with_keys(|keys| {
            follow(keys)?;
            Ok(space.is_some_and(|code| !keys.is_down(code)))
        });
        if let Some(keys) = &self.keys
            && self.step_keys.prune_x11_tile_steps(|code| keys.is_down(code))
        {
            self.tile_bar.end_key_run();
        }
        self.browser_releases();
        if up == Some(true) {
            self.space_key = None;
            self.space_down = false;
            self.browser_space_up(cx);
        }
    }

    /// `f` of the window's own record of its keys, if it has one. One whose connection fails is
    /// dropped, and keys then act as GPUI reports them.
    #[cfg(target_os = "linux")]
    fn with_keys<T>(
        &mut self,
        f: impl FnOnce(&mut X11Keys) -> Result<T, ConnectionError>,
    ) -> Option<T> {
        match f(self.keys.as_mut()?) {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!(
                    "X11 stopped sending the window's keys to the viewer's own connection \
                     ({error}): GPUI can drop a release read with another key's"
                );
                self.keys = None;
                self.space_key = None;
                None
            }
        }
    }

    /// Takes the window's own record of its keys to each click before anything else takes the
    /// click, a dialog included, and reads what came there on each scroll: Space held down over a
    /// drag is down for it, though it comes up before GPUI reports the click.
    #[cfg(target_os = "linux")]
    fn follow_clicks(cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let click = cx.listener(|viewer, _: &MouseDownEvent, _, cx| {
            viewer.follow_keys(X11Keys::click, cx);
        });
        let scroll = cx.listener(|viewer, _: &gpui::ScrollEvent, _, _| {
            viewer.with_keys(X11Keys::drain);
        });
        gpui::canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        click(event, window, cx);
                    }
                });
                window.on_mouse_event(move |event: &gpui::ScrollEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        scroll(event, window, cx);
                    }
                });
            },
        )
        .absolute()
    }

    fn dialogs(&self) -> [bool; 11] {
        [
            self.settings_window.is_some(),
            self.switcher.is_some(),
            self.find.is_some(),
            self.inspector.is_some(),
            self.connection.sheet.is_some(),
            self.lifecycle.showing(),
            self.browsers.dialog().is_some(),
            self.shortcuts.is_open(),
            self.browser_chrome.active(),
            self.menu.is_some(),
            self.confirmation.is_some(),
        ]
    }

    /// Tab: to the next link of the selected note, or to the next tile.
    fn board_tab(
        &mut self,
        key: &gpui::Keystroke,
        repeats: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = key.modifiers;
        if self.drawer || self.tool != Tool::Select || self.drag.is_some()
            || key.key != "tab" || mods.platform || mods.control || mods.alt || mods.function
        {
            return false;
        }
        if !repeats {
            let from_link = !self.keyboard.is_focused(window);
            match (mods.shift, from_link) {
                (false, _) => window.focus_next(cx),
                (true, true) => window.focus_prev(cx),
                (true, false) => {}
            }
            // The board comes before the links.
            if self.keyboard.is_focused(window) && !(mods.shift && from_link) {
                self.step_tile(mods.shift, window, cx);
            }
        }
        true
    }

    fn take_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A field takes AltGr's character as typed text, never as a Ctrl chord.
        let typed = typed_key(event);
        if self.connection.sheet.is_some() {
            let held = self.answering.held(&event.keystroke, held);
            self.connect_key(&typed, held, window, cx);
            return;
        }
        if self.lifecycle.showing() {
            self.lifecycle_key(&typed, held, window, cx);
            return;
        }
        if self.switcher.is_some() {
            let held = self.answering.held(&event.keystroke, held);
            self.switcher_key(&typed, held, window, cx);
            return;
        }
        if self.find.is_some() {
            let go_to = self.find.as_ref().is_some_and(find::Find::is_go_to);
            let asked = [self.app_shortcut(&event.keystroke), self.shortcuts.lookup_from_terminal(&event.keystroke)];
            let field = asked.into_iter().flatten().find(|action| matches!(action, Action::GoTo | Action::OpenFileAsCode));
            if go_to && matches!(typed, std::borrow::Cow::Borrowed(_)) && let Some(field) = field {
                cx.stop_propagation();
                if !held {
                    if field == Action::GoTo { self.open_go_to(window, cx) } else { self.open_code_picker(window, cx) };
                    self.capture_navigation_key(event);
                }
            } else {
                let held = self.answering.held(&event.keystroke, held);
                self.find_key(&typed, held, window, cx);
            }
            return;
        }
        if self.inspector.is_some() {
            let held = self.answering.held(&event.keystroke, held);
            self.inspector_key(&event.keystroke, held, window, cx);
            return;
        }
        // X11 reports a key held down as presses of its own, which the answers' latch tells apart.
        let repeats = held || self.answering.repeats(&event.keystroke);
        if !repeats && matches!(self.answering.keys(), Keys::Browse)
            && self.attention.focus_ask.as_deref().is_some_and(|id| {
                self.drawer_cursor.as_deref() == Some(id) && self.selection.single() == Some(id)
            })
            && shortcut(&typed).is_some_and(|key| matches!(key.as_bytes(), [b'1'..=b'9']))
            && self.drawer_cursor.as_deref().and_then(|id| Self::open_ask(&self.scene, id))
                .is_some_and(|ask| !ask.options.is_empty())
        {
            self.begin_answer();
        }
        if !repeats && matches!(self.answering.keys(), Keys::Browse) && self.keyboard.is_focused(window)
            && self.label_fresh(&typed, window, cx)
        {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        self.answering.follow_selection(self.selection.single());
        if !repeats && self.take_up_tile(&typed) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let asks = self.scene.as_ref().map_or(&[][..], |scene| &scene.asks);
        match self.answering.key(asks, &typed, held) {
            Act::Pass => {}
            Act::Input | Act::Kept => return,
            Act::Changed => {
                cx.stop_propagation();
                if let Some(id) = self.drawer_cursor.clone() {
                    self.reveal(&id);
                }
                if let Keys::Compose { ask, .. } = self.answering.keys() {
                    self.reveal_on_tile(ask);
                }
                cx.notify();
                return;
            }
            Act::Send(id) => {
                cx.stop_propagation();
                self.submit(&id, window, cx);
                self.reveal(&id);
                cx.notify();
                return;
            }
            Act::Paste(target) => {
                cx.stop_propagation();
                self.paste(target, cx);
                cx.notify();
                return;
            }
            Act::Copy(text) => {
                cx.stop_propagation();
                clipboard::write(cx, text).detach();
                cx.notify();
                return;
            }
            Act::Cut(text, target) => {
                cx.stop_propagation();
                let board = self.board_tabs.active_key().cloned();
                Self::cut(window, cx, text, move |viewer, lost, _, _| {
                    viewer.board_tabs.settle_cut(
                        &mut viewer.answering,
                        board.as_ref(),
                        target,
                        lost.map(Pasted::exact),
                    )
                });
                cx.notify();
                return;
            }
        }
        let mods = event.keystroke.modifiers;
        if self.drawer && event.keystroke.key == "tab" && (!mods.modified() || mods == gpui::Modifiers::shift()) {
            cx.stop_propagation();
            if !repeats {
                self.step_work_button(mods.shift);
                cx.notify();
            }
            return;
        }
        if self.board_tab(&event.keystroke, repeats, window, cx) {
            cx.stop_propagation();
            return;
        }
        if let Some(open) = opens(&event.keystroke, repeats, self.drawer) {
            cx.stop_propagation();
            if event.keystroke.key == "enter" && matches!(self.answering.keys(), Keys::Browse)
                && (self.web_enter(window, cx) || self.text_enter(window, cx) || self.enter_node(window, cx) || self.enter_tile(window))
            {
                return cx.notify();
            }
            // Neither takes the keys from an answer being composed.
            if matches!(self.answering.keys(), Keys::Browse) {
                match open {
                    Opens::Find => self.open_find(window, cx),
                    Opens::Inspector => self.inspect_selection(),
                }
                cx.notify();
            }
            return;
        }
        let blocked = repeats
            || self.drawer
            || self.space_down
            || matches!(self.drag, Some(Drag::Pan(_)))
            || !self.keyboard.is_focused(window)
            || !matches!(self.answering.keys(), Keys::Browse);
        if !blocked
            && !event.keystroke.modifiers.function
            && shortcut(&event.keystroke) == Some(RETRY_KEY)
            && matches!(self.availability, Availability::Live)
            && let Some(id) = self.selection.single()
            && self.terminals.retry(id)
        {
            cx.notify();
            return;
        }
        if !blocked && shortcut(&event.keystroke) == Some(RETRY_KEY) && (self.browsers.retry() | self.web.retry()) {
            cx.notify();
            return;
        }
        if !blocked
            && let Some(tool) = self.app_shortcut(&event.keystroke)
                .and_then(|action| app_menu::tool(action, self.edit_scene().is_some()))
        {
            if tool != self.tool {
                self.set_tool(tool);
                cx.notify();
            }
            return;
        }
        let key = &event.keystroke;
        let zoom_in = !key.modifiers.control && !key.modifiers.alt && !key.modifiers.platform
            && (key.key == "=" || key.key == "+" || key.key_char.as_deref() == Some("+"));
        if zoom_in || shortcut(key) == Some("-") {
            if !self.drag.as_ref().is_some_and(Drag::canvas) {
                self.zoom_step(zoom_in, self.viewport(window), cx);
            }
            return;
        }
        let Some(key) = shortcut(&event.keystroke) else {
            return;
        };
        if key == "space" {
            if let Some(at) = Drag::cancel_canvas(&mut self.drag) {
                self.drag = Some(Drag::Pan(at));
                cx.notify();
            }
            self.space_down = true;
            return;
        }
        if key == RETRY_KEY
            && !repeats
            && (self.availability.retries()
                || self.board_tabs.reconnecting()
                || self
                    .live
                    .as_ref()
                    .is_some_and(|live| self.composer.checking(live.link())))
        {
            self.connect(window, cx);
            cx.notify();
            return;
        }
        if key == "escape" && !repeats && self.tool != Tool::Select {
            self.cancel_tool(cx);
            return;
        }
        if self.drag.as_ref().is_some_and(Drag::canvas) {
            if key == "escape" {
                Drag::cancel_canvas(&mut self.drag);
                self.edits.notice = Some("Drag canceled.".into());
                cx.notify();
            } else if key == "h" && !repeats {
                self.set_drawer(true);
                cx.notify();
            }
            return;
        }
        let viewport = self.viewport(window);
        match key {
            "a" if self.drawer && !repeats => self.begin_answer(),
            key @ ("1" | "2" | "3" | "4") if self.zoom_clamp.is_none() => {
                self.zoom_level(Camera::ZOOM_PRESETS[usize::from(key.as_bytes()[0] - b'1')], viewport);
            }
            "home" => self.fit_board(viewport),
            key @ ("left" | "right") if self.drawer && !repeats && self.work.highlighted() => self.fold_work(key == "left", cx),
            "left" | "right" | "up" | "down" if !self.drawer && self.step_node(key) => {}
            "left" | "right" => {
                self.camera.pan([if key == "left" { 64. } else { -64. }, 0.]);
                return self.redraw(cx);
            }
            key @ ("up" | "down" | "k" | "j") if self.drawer => self.step_work(matches!(key, "up" | "k")),
            "up" | "down" => {
                self.camera.pan([0., if key == "up" { 64. } else { -64. }]);
                return self.redraw(cx);
            }
            "enter" if self.drawer && !repeats => self.activate_work(window, cx),
            "n" => {
                let previous = event.keystroke.modifiers.shift;
                let Some(index) = step_ask(self.open_asks(), self.selection.single(), previous)
                else {
                    return;
                };
                self.activate_ask(index, viewport);
            }
            "b" if !repeats => return self.app_action(Action::OpenBoard, window, cx),
            "escape" if self.drawer => self.toggle_work(cx),
            "escape" if self.hide_board_chrome && !repeats => {
                return self.app_action(Action::HideBoardChrome, window, cx);
            }
            "e" if !self.drawer && !repeats => self.edit_selected(window, cx),
            "delete" | "backspace" if !blocked && self.drag.is_none() => {
                self.close_tiles(false, window, cx);
            }
            "escape" if !repeats && self.drop_node() => {}
            "escape" if self.entered_group.is_some() && !repeats => self.entered_group = None,
            "escape" if !repeats && self.selection.len() > 0 => {
                self.selection.clear();
                self.edits.stroke_notice = None;
            }
            "h" if !repeats => self.toggle_work(cx),
            _ => return,
        }
        cx.notify();
    }

    fn leave_tile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_text();
        self.attention.focus_tile = None;
        self.attention.focus_ask = None;
        self.code_input = CodeInput::default();
        self.review.leave();
        self.questions.picked = None;
        self.release_composer();
        self.answering.release();
        self.terminals.blur();
        self.browsers.blur();
        self.leave_page();
        self.keyboard.focus(window, cx);
    }

    fn set_tool(&mut self, tool: Tool) -> bool {
        if self.tool != tool {
            self.release_composer();
            self.terminals.cancel_scroll(&self.browsers);
            if matches!(tool, Tool::Draw | Tool::Shape(_) | Tool::Arrow) {
                self.selection.clear();
            }
        }
        self.tool = tool;
        if tool != Tool::Select {
            self.edits.notice = None;
        }
        Drag::cancel_canvas(&mut self.drag).is_some()
    }

    fn cancel_tool(&mut self, cx: &mut Context<Self>) {
        if self.set_tool(Tool::Select) {
            self.edits.notice = Some("Drag canceled.".into());
        }
        cx.notify();
    }

    fn active_group<'a>(&self, scene: &'a Scene) -> Option<&'a BoardObject> {
        let group = scene.object(self.entered_group.as_deref()?)?;
        (group.kind == Kind::Group && !group.archived() && group.drawable_frame().is_some())
            .then_some(group)
    }

    fn reconcile_group_selection(&mut self) {
        if self.entered_group.is_some()
            && self.scene.as_ref().and_then(|scene| self.active_group(scene)).is_none_or(|group| {
                self.selection.ids().any(|id| !in_group_scope(Some(group.members()), id))
            })
        {
            self.entered_group = None;
        }
    }

    fn enter_selected_group(&mut self, window: &Window) {
        let Some(group) = self.scene.as_ref()
            .filter(|scene| !scene.closed)
            .and_then(|scene| scene.object(self.selection.single()?))
            .filter(|group| group.kind == Kind::Group && !group.archived())
        else { return };
        let Some(frame) = group.drawable_frame() else { return };
        self.entered_group = Some(group.id.clone());
        self.selection.clear();
        self.camera.fit(frame, self.navigation_viewport(window));
    }

    fn select_all(&mut self) {
        let Some(scene) = self.scene.as_ref().filter(|scene| !scene.closed) else { return };
        let members = self.active_group(scene).map(BoardObject::members);
        self.selection.replace(scene.objects.iter().filter(|object| {
            object.kind != Kind::Group && object.drawable_frame().is_some()
                && in_group_scope(members, &object.id)
        }).map(|object| object.id.as_str()));
        self.edits.stroke_notice = None;
    }

    /// Whether a tile that is over `object` covers `at` on screen, and the handle of `object` there.
    fn covered(&self, scene: &Scene, object: &BoardObject, at: [f64; 2]) -> bool {
        scene.objects.iter().rev().take_while(|over| over.id != object.id).any(|over| {
            !drawing(&over.kind) && over.kind != Kind::Group
                && over.drawable_frame().is_some_and(|frame| in_card(self.camera.screen_frame(frame), false, self.camera.zoom(), at))
        })
    }

    /// The object at `point` where the viewer draws it: moved by `preview`, a move commit's
    /// gesture until the host's snapshot has it.
    fn object_at<'a>(
        scene: &'a Scene,
        camera: Camera,
        hit: CanvasHit,
        preview: Option<Moves<'_>>,
        point: [f64; 2],
        members: Option<&[String]>,
    ) -> Option<&'a BoardObject> {
        let shown = |object: &BoardObject, frame| preview.map_or(frame, |moved| moved.shown(object, frame));
        scene
            .objects
            .iter()
            .rev()
            .find(|object| {
                let group = object.kind == Kind::Group;
                if drawing(&object.kind)
                    || (hit == CanvasHit::Bind
                        && (group || matches!(object.kind, Kind::Unknown(_))))
                {
                    return false;
                }
                let Some(frame) = object.drawable_frame() else {
                    return false;
                };
                let frame = camera.screen_frame(shown(object, frame));
                let zoom = camera.zoom();
                in_card(frame, group, zoom, point)
                    && (!group || point[1] < frame.y + GROUP_HEADER * zoom)
                    && in_group_scope(members, &object.id)
            })
            .or_else(|| {
                if matches!(hit, CanvasHit::Select { shapes: false }) {
                    return None;
                }
                scene.objects.iter().rev().find(|object| {
                    if object.kind != Kind::Shape || !in_group_scope(members, &object.id) {
                        return false;
                    }
                    let frame = camera.screen_frame(shown(object, object.frame));
                    if let Some(shape) = object.shape().filter(|_| object.is_ink()) {
                        if hit == CanvasHit::Bind {
                            return false;
                        }
                        let local = [(point[0] - frame.x) / camera.zoom(), (point[1] - frame.y) / camera.zoom()];
                        return shape.ink.hits(local, 5. / camera.zoom());
                    }
                    if !frame.contains(point) {
                        return false;
                    }
                    if !matches!(hit, CanvasHit::Select { .. })
                        && object
                            .shape()
                            .is_some_and(|shape| shape.kind == ShapeKind::Ellipse)
                    {
                        let [x, y] = center(frame);
                        let dx = (point[0] - x) / (frame.w / 2.);
                        let dy = (point[1] - y) / (frame.h / 2.);
                        return dx * dx + dy * dy <= 1.;
                    }
                    true
                })
            })
            .or_else(|| {
                (hit == CanvasHit::Move).then_some(())?;
                scene.objects.iter().rev().find(|object| {
                    object.kind == Kind::Group
                        && in_card(
                            camera.screen_frame(object.frame),
                            true,
                            camera.zoom(),
                            point,
                        )
                        && in_group_scope(members, &object.id)
                })
            })
    }

    fn edit_scene(&self) -> Option<&Scene> {
        self.writable_scene().filter(|_| !self.drawer)
    }

    /// The board that a press can edit, also while the work panel has the keys.
    fn writable_scene(&self) -> Option<&Scene> {
        if self.draining_current_board() || self.dialogs().into_iter().any(|open| open) {
            return None;
        }
        editable(&self.availability, &self.scene)
    }

    fn reset_edits(&mut self, reason: &str) {
        self.reset_input(reason, false);
    }

    fn reset_input(&mut self, reason: &str, reconnecting: bool) {
        if self.find.as_ref().is_some_and(Find::is_go_to) {
            self.find = None;
        }
        self.code_input = CodeInput::default();
        self.board_tabs.landing = None;
        self.navigation = nav_history::History::default();
        self.navigation.board = self.board_tabs.active_key().cloned();
        self.attention.reset();
        self.clear_walk();
        self.link_notice = None;
        if !reconnecting {
            self.entered_group = None;
        }
        if reconnecting {
            self.terminals.suspend(&self.browsers);
            self.browsers.suspend();
        } else {
            self.terminals.reset(&self.browsers);
            self.browsers.blur();
        }
        self.browser_chrome.reset();
        self.menu = None;
        self.tool = Tool::Select;
        // A tile stays under the pointer while the link comes back.
        if !(reconnecting && matches!(self.drag, Some(Drag::Object(_)))) && self.drag.take().is_some_and(|drag| drag.canvas()) {
            self.edits.notice = Some(format!("{reason}. Drag canceled.").into());
        }
        if reconnecting {
            self.edits.pause(reason);
        } else {
            self.edits.reset(reason);
        }
    }

    fn replay_board_edit(&mut self, replay: Replay) {
        if self.edit_scene().is_some() {
            self.edits.queue_replay(replay);
            self.drain_edits();
        } else {
            self.edits.notice = Some("Board editing is unavailable.".into());
        }
    }

    fn drain_edits(&mut self) {
        self.edits.texts.held = self.drag.as_ref().is_some_and(Drag::canvas);
        if let Some(edit) = editable(&self.availability, &self.scene)
            .and_then(|scene| self.edits.next_queued_edit(scene))
        {
            self.send_edit(edit);
        }
    }

    /// What just happened is said long enough to read. What still goes on, and an outcome that
    /// nobody knows, stay.
    fn end_notice(&mut self, cx: &mut Context<Self>) {
        let passing = |notice: &&SharedString| !notice.ends_with('…') && self.edits.unknown_outcome().is_none();
        let notice = self.edits.notice.as_ref().filter(passing);
        if notice == self.notice_end.as_ref().map(|(ending, _)| ending) {
            return;
        }
        self.notice_end = notice.cloned().map(|notice| {
            let read = std::time::Duration::from_millis(4000 + 50 * notice.chars().count() as u64);
            let (timer, ending) = (cx.background_executor().timer(read), notice.clone());
            let end = cx.spawn(async move |this, cx| {
                timer.await;
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.edits.notice.as_ref() == Some(&ending) {
                        viewer.edits.notice = None;
                        cx.notify();
                    }
                });
            });
            (notice, end)
        });
    }

    fn send_edit(&mut self, edit: Edit) {
        // The same words after this edit are news again.
        self.notice_end = None;
        let result = self
            .host
            .as_ref()
            .ok_or(TransportError::Unsent)
            .and_then(|host| host.edit(edit));
        if let Err(error) = result {
            let finished = self.edits.finish(Err(error));
            self.edits.pause("Disconnected");
            self.finish_edit(finished);
        }
    }

    /// Has the host do `action`, after what it does now and what waits for that.
    fn author(&mut self, action: easl_desktop::EditAction) {
        self.edits.queue_author(action);
        self.drain_edits();
    }

    fn pick_drag(&mut self, position: [f64; 2], clicks: usize, shift: bool) -> Option<Drag> {
        let board = self.scene.as_ref()?;
        let browse = matches!(self.answering.keys(), Keys::Browse);
        let shift = shift && browse;
        let members = self.active_group(board).map(BoardObject::members);
        let scene = self.edit_scene();
        let moves = self.edits.preview();
        let shown = |object: &BoardObject| moves.map_or(object.frame, |moves| moves.shown(object, object.frame));
        let zoom = self.camera.zoom();
        match self.tool {
            Tool::Select => {}
            Tool::Move => {
                let scene = scene?;
                let object = Self::object_at(scene, self.camera, CanvasHit::Move, moves, position, members)?;
                if !movable(object) {
                    return None;
                }
                let gesture = if self.selection.len() > 1 && self.selection.contains(&object.id) {
                    Gesture::multi(scene, &self.selection, object, position, zoom)
                } else {
                    Gesture::new(scene, object, position, zoom, None)
                };
                return Some(Drag::Object(gesture.after(moves, object)));
            }
            Tool::Shape(kind) => {
                scene?;
                return Some(Drag::Draw(DrawGesture::shape(kind, position)));
            }
            Tool::Arrow => {
                let object = self.bind_at(scene?, position);
                return Some(Drag::Draw(DrawGesture::arrow(position, object)));
            }
            Tool::Draw => {
                scene?;
                self.edits.begin_ink();
                return Some(Drag::Ink(Freehand::new(position)));
            }
        }
        if !shift
            && let Some(scene) = scene
            && let Some(object) = self.selection.single().and_then(|id| scene.object(id))
            && resizable(object)
            && !object.archived()
            && in_group_scope(members, &object.id)
            && let Some(handle) = Handle::at(self.camera.screen_frame(shown(object)), position)
            && !self.covered(scene, object, position)
        {
            return Some(Drag::Object(Gesture::new(
                scene,
                object,
                position,
                zoom,
                Some(handle),
            ).after(moves, object)));
        }
        if !shift && let Some((arrow, end)) = scene.and_then(|scene| self.aim_at(scene, position)) {
            return Some(Drag::Aim(Aim { id: arrow.id.clone(), rev: arrow.rev, end, pointer: Pointer::new(position) }));
        }
        let hit = self.arrow_at(board, position).or_else(|| Self::object_at(
            board,
            self.camera,
            CanvasHit::Select {
                shapes: scene.is_some(),
            },
            moves,
            position,
            members,
        ));
        if shift && (hit.is_some() || !self.lasso_selection()) {
            if let Some(object) = hit {
                self.selection.toggle(&object.id);
            }
            return None;
        }
        let Some(object) = hit else {
            if browse && self.lasso_selection() {
                return Some(Drag::Lasso(Lasso::new(position, shift)));
            }
            if browse {
                return Some(Drag::Marquee(Pointer::new(position)));
            }
            self.selection.clear();
            return None;
        };
        let writable = scene.filter(|_| movable(object));
        if browse && self.selection.len() > 1 && self.selection.contains(&object.id) {
            return Some(match writable {
                Some(scene) => Drag::Object(Gesture::multi(
                    scene,
                    &self.selection,
                    object,
                    position,
                    zoom,
                ).after(moves, object)),
                None => Drag::Click(Pointer::new(position), object.id.clone()),
            });
        }
        let drag =
            writable.map(|scene| Drag::Object(Gesture::new(scene, object, position, zoom, None).after(moves, object)));
        self.selection.select(&object.id);
        if clicks == 1 {
            self.edits.stroke_notice = None;
        }
        drag
    }

    fn drawing_draft<'a>(
        &self,
        gesture: &DrawGesture,
        scene: &'a Scene,
        viewport: Frame,
    ) -> Option<DrawingDraft<'a>> {
        gesture.draft(self.camera, scene, |point| {
            viewport.contains(point).then(|| self.bind_at(scene, point)).flatten()
        })
    }

    /// What an arrow's end binds to at `at` on screen: the object there, or else the nearest one that is
    /// hardly away.
    fn bind_at<'a>(&self, scene: &'a Scene, at: [f64; 2]) -> Option<&'a BoardObject> {
        let members = self.active_group(scene).map(BoardObject::members);
        let moves = self.edits.preview();
        Self::object_at(scene, self.camera, CanvasHit::Bind, moves, at, members).or_else(|| {
            scene.objects.iter().filter(|object| {
                !matches!(object.kind, Kind::Group | Kind::Arrow | Kind::Unknown(_)) && !object.is_ink() && in_group_scope(members, &object.id)
            }).filter_map(|object| {
                let frame = object.drawable_frame()?;
                let Frame { x, y, w, h } = self.camera.screen_frame(moves.map_or(frame, |moves| moves.shown(object, frame)));
                let away = (x - at[0]).max(at[0] - x - w).max(0.).hypot((y - at[1]).max(at[1] - y - h).max(0.));
                (away <= ARROW_SNAP).then_some((object, away))
            }).min_by(|(_, a), (_, b)| a.total_cmp(b)).map(|(object, _)| object)
        })
    }

    /// The path of an arrow to a line of code, which goes where its tile shows that line.
    fn code_path<'a>(&self, object: &BoardObject, find: impl Fn(&str) -> Option<&'a BoardObject>) -> Option<Vec<[f64; 2]>> {
        let zoom = self.camera.zoom();
        object.arrow()?.with_code_anchors(|id, line| {
            let y = self.code.anchor(id, line, || {
                let code = find(id)?;
                CodeLayout::new(code, self.camera.screen_frame(code.frame), zoom)
            })?;
            Some(self.camera.world([0., y])[1])
        })
    }

    /// The arrow at `at` on screen, by its line or its caption, unless a tile or a filled shape that is over
    /// it there covers it.
    fn arrow_at<'a>(&self, scene: &'a Scene, at: [f64; 2]) -> Option<&'a BoardObject> {
        self.arrow_in(scene, at, self.active_group(scene).map(BoardObject::members))
    }

    /// The same, of only the arrows among `members`, if there are some.
    fn arrow_in<'a>(&self, scene: &'a Scene, at: [f64; 2], members: Option<&[String]>) -> Option<&'a BoardObject> {
        let zoom = self.camera.zoom();
        let captions = self.board_view.get().map(|index| index.captions(&scene.objects));
        for (index, object) in scene.objects.iter().enumerate().rev() {
            let Some(arrow) = object.arrow() else {
                let covers = match object.shape() {
                    Some(shape) => shape.fill != Fill::None && self.camera.screen_frame(object.frame).contains(at),
                    None => object.drawable_frame().is_some_and(|frame| in_card(self.camera.screen_frame(frame), false, zoom, at)),
                };
                if covers && object.kind != Kind::Group {
                    return None;
                }
                continue;
            };
            if !in_group_scope(members, &object.id) {
                continue;
            }
            let live = self.code_path(object, |id| scene.object(id));
            let path = live.as_deref().unwrap_or(arrow.path());
            let aside = captions.and_then(|captions| captions.get(index)).map(|aside| aside.chip);
            let chip = aside.or_else(|| chip_spot(object.frame, path, chip_size(arrow.caption()?)));
            let on_chip = chip.is_some_and(|chip| self.camera.screen_frame(captions::bounds(chip, object.frame)).contains(at));
            let near = ARROW_SLACK + f64::from(line_width(zoom)) / 2.;
            if on_chip || path.windows(2).any(|pair| away(at, pair[0], pair[1], self.camera) <= near) {
                return Some(object);
            }
        }
        None
    }

    /// Where the handles of a selected arrow along `path` are on screen: at its ends, if it is long enough.
    fn aim_handles(&self, path: &[[f64; 2]]) -> Option<[[f64; 2]; 2]> {
        let ends = [*path.first()?, *path.last()?].map(|[x, y]| {
            let at = self.camera.screen_frame(Frame { x, y, w: 0., h: 0. });
            [at.x, at.y]
        });
        ((ends[0][0] - ends[1][0]).hypot(ends[0][1] - ends[1][1]) >= LEAST_AIM).then_some(ends)
    }

    /// The selected arrow, and which of its ends has its handle at `at`.
    fn aim_at<'a>(&self, scene: &'a Scene, at: [f64; 2]) -> Option<(&'a BoardObject, usize)> {
        let object = self.selection.single().and_then(|id| scene.object(id)).filter(|_| self.tool == Tool::Select)?;
        let path = self.code_path(object, |id| scene.object(id));
        let handles = self.aim_handles(path.as_deref().or_else(|| Some(object.arrow()?.path()))?)?;
        // The head first, where both are near.
        [1, 0].into_iter().find(|&end| (handles[end][0] - at[0]).hypot(handles[end][1] - at[1]) <= 8.).map(|end| (object, end))
    }

    /// The arrow whose end the user drags, and what that end binds to where it is.
    fn aimed<'a>(&self, scene: &'a Scene, aim: &Aim, viewport: Frame) -> Option<(Reroute<'a>, Option<&'a BoardObject>)> {
        let at = clip_point(viewport, aim.at());
        let arrow = scene.object(&aim.id)?;
        let object = self.bind_at(scene, at).filter(|object| !arrow.arrow().is_some_and(|arrow| arrow.binds(1 - aim.end, &object.id)));
        let reroute = arrow.aimed(aim.end, object.ok_or(self.camera.world(at)), |id| scene.object(id))?;
        Some((reroute, object))
    }

    fn press_board(&mut self, event: &MouseDownEvent, position: [f64; 2], window: &mut Window, cx: &mut Context<Self>) {
        self.attention.focus_tile = None;
        self.edits.stroke_pressed = self.edits.stroke_failure;
        if !self.space_down && self.tool == Tool::Select {
            self.clear_walk();
        }
        self.review.leave();
        (self.edits.texts.fresh, self.tabbed) = (None, None);
        if self.bar_press(event, cx) {
            return;
        }
        if self.text_press(event, window, cx) || self.question_press(event, true, window, cx) {
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
            return;
        }
        // An arrow is over what it runs across, and so are the handles at its ends.
        let on_arrow = self.tool == Tool::Select && !self.space_down
            && self.scene.as_ref().is_some_and(|scene| self.aim_at(scene, position).is_some() || self.arrow_at(scene, position).is_some());
        if on_arrow {
            self.leave_tile(window, cx);
        } else if self.code_press(event, window, cx) || self.changes_press(event, window, cx) || self.node_press(event, window, cx) {
            self.edits.stroke_notice = None;
            self.acknowledge_selection(false, cx);
            return;
        }
        // A Move press does not go through the content handlers, including their blur paths.
        if self.tool != Tool::Move && !on_arrow {
            let mut event = event.clone();
            if self.web_press(&event, window, cx) {
                // The page never saw the click that selected its tile.
                event.click_count = 1;
            }
            let event = &event;
            if self.browser_press(event) {
                self.terminals.blur();
                self.edits.stroke_notice = None;
                self.acknowledge_selection(false, cx);
                cx.notify();
                return;
            }
            if self.terminal_press(event, cx) {
                if self.terminals.typing().is_some() {
                    self.edits.stroke_notice = None;
                }
                cx.notify();
                return;
            }
        }
        if self.double_clicks(event) && self.double_click(position, window, cx) {
            self.drag = None;
            return;
        }
        let pan = self.space_down;
        self.drag = Drag::press(pan, position, || {
            self.pick_drag(position, event.click_count, event.modifiers.shift)
                .or_else(|| (self.tool == Tool::Move).then_some(Drag::Pan(position)))
        });
        if self.answering.leave_tile(self.selection.single()) {
            cx.notify();
        }
        if self.drag.as_ref().is_some_and(Drag::canvas) {
            self.terminals.cancel_scroll(&self.browsers);
        }
        if !pan {
            cx.notify();
            if self.tool == Tool::Select {
                if self.drag.is_none() && self.scene.is_some() {
                    self.edits.stroke_notice = None;
                }
                self.acknowledge_selection(false, cx);
            }
        }
    }

    fn press_terminal_button(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialogs().into_iter().any(|open| open) || !self.viewport(window).contains(xy(event.position)) {
            return;
        }
        if !self.middle_press(event) {
            self.press_button(event, window, cx);
        }
    }

    fn press_button(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.drawer && event.button == MouseButton::Right {
            self.set_drawer(false);
        }
        if self.browser_press(event) {
            self.terminals.blur();
            self.acknowledge_selection(false, cx);
            cx.notify();
        } else if self.terminal_press(event, cx) {
            self.code_input = CodeInput::default();
            self.release_composer();
            self.browsers.blur();
            self.keyboard.focus(window, cx);
        } else if event.button == MouseButton::Right {
            self.context_press(event, window, cx);
        }
    }

    fn release_terminal_button(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.middle_release(event, window, cx) && !self.terminal_release(event, window, cx) {
            self.browser_release(event, cx);
        }
    }

    fn release_drag(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.point_release(xy(event.position), window, cx) {
            return;
        }
        if self.size_work(event.position.x.into(), false, cx) {
            return;
        }
        if self.bar_move(xy(event.position), false, cx) {
            return;
        }
        if self.terminal_release(event, window, cx) || self.code_drag(event.position, false, window, cx)
            || self.changes_drag(event.position, false, window, cx)
            || self.question_drag(event.position, false, cx)
            || self.browser_release(event, cx)
        {
            return;
        }
        let at = xy(event.position);
        match self.drag.take() {
            Some(Drag::Object(mut gesture)) => {
                gesture.motion(at);
                if let Some(id) = gesture.clicked() {
                    if self.tool == Tool::Select {
                        self.selection.select(id);
                        if self.edits.stroke_failure == self.edits.stroke_pressed {
                            self.edits.stroke_notice = None;
                        }
                    }
                } else if gesture.still() {
                    self.text_click(window, cx);
                } else {
                    self.edits.queue_move(gesture);
                    self.drain_edits();
                }
            }
            Some(Drag::Draw(mut gesture)) => {
                gesture.pointer.motion(at);
                let viewport = self.viewport(window);
                if viewport.contains(at)
                    && let Some(scene) = self.edit_scene()
                    && let Some(draft) = self.drawing_draft(&gesture, scene, viewport)
                {
                    if let DrawingDraft::Shape(ShapeTool::Text, frame) = draft {
                        self.tool = Tool::Select;
                        self.new_shape_text(frame, !gesture.pointer.clicked(), window, cx);
                    } else if let Some(action) = draft.action(self.drawing_style) {
                        self.tool = Tool::Select;
                        self.author(action);
                    }
                }
            }
            Some(Drag::Aim(mut aim)) => {
                aim.pointer.motion(at);
                let viewport = self.viewport(window);
                if !aim.pointer.clicked()
                    && let Some(scene) = self.edit_scene()
                    && let Some((_, object)) = self.aimed(scene, &aim, viewport)
                {
                    let to = aim.binding(object, self.camera.world(clip_point(viewport, at)));
                    self.edits.queue_aim(aim, to);
                    self.drain_edits();
                }
            }
            Some(Drag::Ink(mut path)) => {
                if self.edit_scene().is_some() {
                    path.motion(clip_point(self.viewport(window), at));
                    self.edits.queue_ink(path.stroke(self.camera, self.drawing_style));
                    self.drain_edits();
                } else {
                    self.edits.warn_stroke("Stroke not saved.");
                }
            }
            Some(Drag::Lasso(mut lasso)) => {
                lasso.motion(at, self.viewport(window));
                self.edits.stroke_notice = None;
                if lasso.clicked() {
                    if !lasso.toggle {
                        self.selection.clear();
                    }
                } else if let Some(area) = Polygon::new(lasso.path.points())
                    && let Some(scene) = &self.scene
                {
                    let camera = self.camera;
                    let preview = self.edits.preview();
                    let members = self.active_group(scene).map(BoardObject::members);
                    let mut hits = scene.objects.iter().filter_map(|object| {
                        let frame = object.drawable_frame()?;
                        let frame = preview.map_or(frame, |gesture| gesture.shown(object, frame));
                        (in_group_scope(members, &object.id)
                            && lasso_hits(&area, object, camera.screen_frame(frame), camera))
                            .then_some(object.id.as_str())
                    });
                    if lasso.toggle {
                        for id in hits {
                            self.selection.toggle(id);
                        }
                    } else if let Some(first) = hits.next() {
                        self.selection.replace(std::iter::once(first).chain(hits));
                    } else if !area.slender() {
                        self.selection.clear();
                    }
                    self.acknowledge_selection(false, cx);
                }
            }
            Some(Drag::Control(mut pointer, id, control)) => {
                pointer.motion(at);
                if pointer.clicked() {
                    self.title_control(id, control, window, cx);
                }
            }
            Some(Drag::Click(mut pointer, id)) => {
                pointer.motion(at);
                if pointer.clicked() && self.selection.contains(&id) {
                    self.selection.select(&id);
                    if self.edits.stroke_failure == self.edits.stroke_pressed {
                        self.edits.stroke_notice = None;
                    }
                }
            }
            Some(Drag::Marquee(mut pointer)) => {
                pointer.motion(at);
                self.edits.stroke_notice = None;
                if let Some(area) = pointer.bounds(self.viewport(window))
                    && let Some(scene) = &self.scene
                {
                    let camera = self.camera;
                    let preview = self.edits.preview();
                    let members = self.active_group(scene).map(BoardObject::members);
                    self.selection
                        .replace(scene.objects.iter().filter_map(|object| {
                            let frame = object.drawable_frame()?;
                            let frame =
                                preview.map_or(frame, |gesture| gesture.shown(object, frame));
                            (marquee_hits(area, object, camera.screen_frame(frame), camera)
                                && in_group_scope(members, &object.id)).then_some(object.id.as_str())
                        }));
                    self.acknowledge_selection(false, cx);
                } else {
                    self.selection.clear();
                }
            }
            _ => return,
        }
        cx.notify();
    }

    fn move_drag(&mut self, event: &gpui::MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.point_move(event, window, cx) {
            return;
        }
        if self.size_work(event.position.x.into(), event.dragging(), cx) {
            return;
        }
        if self.middle_move(event, cx) {
            return;
        }
        if std::mem::take(&mut self.review.redrawn) || self.title_under_pointer(window) != self.hovered_title.as_deref() {
            cx.notify();
        }
        if self.bar_move(xy(event.position), event.dragging(), cx) {
            return;
        }
        if !event.dragging() {
            self.bar_hover(xy(event.position), cx);
        }
        if self.terminal_move(event, cx) || self.code_drag(event.position, event.dragging(), window, cx)
            || self.changes_drag(event.position, event.dragging(), window, cx)
            || self.question_drag(event.position, event.dragging(), cx)
            || self.browser_move(event, window, cx)
        {
            return;
        }
        if !event.dragging() {
            if self.drag.take().is_some_and(|drag| drag.canvas()) {
                cx.notify();
            }
            return;
        }
        let end = xy(event.position);
        if let Some(Drag::Control(pointer, id, _)) = &mut self.drag {
            if !pointer.motion(end) {
                return;
            }
            let (start, id) = (pointer.start(), std::mem::take(id));
            self.leave_tile(window, cx);
            // Not another tile, if someone moved this one away just now.
            let there = self.scene.as_ref().and_then(|scene| {
                let members = self.active_group(scene).map(BoardObject::members);
                Self::object_at(scene, self.camera, CanvasHit::Select { shapes: true }, self.edits.preview(), start, members)
            });
            let same = there.is_some_and(|object| object.id == id);
            self.drag = if same { self.pick_drag(start, 1, false) } else { None };
        }
        let freehand_viewport = matches!(self.drag, Some(Drag::Ink(_) | Drag::Lasso(_)))
            .then(|| self.viewport(window));
        match &mut self.drag {
            Some(Drag::Pan(start)) if *start != end => {
                self.camera.pan([end[0] - start[0], end[1] - start[1]]);
                *start = end;
                return self.redraw(cx);
            }
            Some(Drag::Object(gesture)) => {
                if !gesture.motion(end) {
                    return;
                }
                self.text_select(event.position, window, cx);
            }
            Some(Drag::Draw(gesture)) => {
                if !gesture.pointer.motion(end) {
                    return;
                }
            }
            Some(Drag::Marquee(pointer)) => {
                if !pointer.motion(end) {
                    return;
                }
            }
            Some(Drag::Aim(aim)) => {
                if !aim.pointer.motion(end) {
                    return;
                }
            }
            Some(Drag::Ink(path)) => {
                if !path.motion(clip_point(freehand_viewport.unwrap(), end)) {
                    return;
                }
            }
            Some(Drag::Lasso(lasso)) => {
                if !lasso.motion(end, freehand_viewport.unwrap()) {
                    return;
                }
            }
            Some(Drag::Click(pointer, ..)) => {
                pointer.motion(end);
                return;
            }
            Some(Drag::Text(at)) if *at != end => {
                *at = end;
                self.text_drag(event.position);
            }
            _ => return,
        }
        cx.notify();
    }

    fn toggle_zoom_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dialogs().into_iter().any(|open| open) {
            self.change_zoom_limit(window, cx);
        }
    }

    fn change_zoom_limit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = center(self.viewport(window));
        let enabled = !self.expanded_zoom();
        if !enabled && self.camera.zoom() > 1. {
            self.zoom_clamp = Some((Instant::now(), self.camera.zoom()));
            self.refresh_shortcut_menu(cx);
        } else {
            self.zoom_clamp = None;
            self.set_expanded_zoom(enabled, anchor, cx);
        }
        self.zoom_preference_changed = true;
        self.save_preference(ZOOM_PREFERENCE, u16::from(enabled));
        cx.notify();
    }

    /// Shows the settings in `dir` now, which `ready` tells, and after every change.
    fn follow_settings(&mut self, dir: PathBuf, ready: smol::channel::Sender<()>, cx: &mut Context<Self>) {
        let mut ready = Some(ready);
        let (settings_reload, reload) = smol::channel::bounded(1);
        self.settings_reload = Some(settings_reload);
        self.settings_watch = Some(cx.spawn(async move |this, cx| {
            let mut watch = settings::watch(dir.clone(), settings::WatchFiles::Settings).await;
            loop {
                let from = dir.clone();
                let (refreshed, read) = smol::unblock(move || {
                    if let Some((watch, _)) = &mut watch { watch.refresh(); }
                    (watch, settings::load(&from, &crate::ghostty::Places::here()))
                }).await;
                watch = refreshed;
                let shown = this.update(cx, |viewer, cx| match read {
                    // A drag writes when it ends. Do not replace its appearance mid-gesture.
                    Ok(_) if viewer.settings_window.as_ref().is_some_and(|window| window.dragged()) => {}
                    Ok(read) => {
                        viewer.see_kept(&read, cx);
                        viewer.show_settings(read, cx);
                    }
                    Err(error) => {
                        viewer.edits.notice = Some(error.into());
                        cx.notify();
                    }
                });
                if shown.is_err() { return; }
                ready.take();
                let changed = if let Some((_, changes)) = &watch {
                    smol::future::or(changes.recv(), reload.recv()).await
                } else {
                    reload.recv().await
                };
                if changed.is_err() { return; }
            }
        }));
    }

    fn show_settings(&mut self, settings: settings::Settings, cx: &mut Context<Self>) {
        if settings::install(settings, false) {
            settings::dress_window(cx);
            cx.refresh_windows();
            cx.notify();
        }
    }

    fn chrome_text(&self) -> ChromeTextSize {
        self.chrome_text.unwrap_or_default()
    }

    fn adjust_chrome_text(&mut self, action: Action) {
        let current = self.chrome_text();
        let next = current.adjusted(action);
        if next != current || self.chrome_text.is_none() && action == Action::ResetChromeTextSize {
            self.set_chrome_text(next);
        }
    }

    fn set_chrome_text(&mut self, size: ChromeTextSize) {
        self.chrome_text = Some(size);
        self.save_preference(CHROME_TEXT_PREFERENCE, size.percent());
    }

    fn diagonal_scrolling(&self) -> bool {
        self.diagonal_scroll.unwrap_or(false)
    }

    fn toggle_diagonal_scrolling(&mut self, cx: &App) {
        let enabled = !self.diagonal_scrolling();
        self.diagonal_scroll = Some(enabled);
        self.save_preference(DIAGONAL_PREFERENCE, u16::from(enabled));
        self.refresh_shortcut_menu(cx);
    }

    fn lasso_selection(&self) -> bool {
        self.lasso_selection.unwrap_or(false)
    }

    fn toggle_lasso_selection(&mut self, cx: &App) {
        let enabled = !self.lasso_selection();
        self.lasso_selection = Some(enabled);
        if matches!(self.drag, Some(Drag::Lasso(_) | Drag::Marquee(_))) {
            Drag::cancel_canvas(&mut self.drag);
        }
        self.save_preference(LASSO_PREFERENCE, u16::from(enabled));
        self.refresh_shortcut_menu(cx);
    }

    fn save_preference(&mut self, name: &'static str, value: u16) {
        let Some(dir) = self.config_dir.clone() else { return };
        let previous = self.preference_write.take();
        self.preference_write = Some(smol::spawn(async move {
            if let Some(previous) = previous {
                previous.await;
            }
            if let Err(error) = smol::unblock(move || connect::write_preference(&dir, name, value)).await {
                eprintln!("Couldn't save {name}: {error}");
            }
        }));
    }

    fn set_expanded_zoom(&mut self, enabled: bool, anchor: [f64; 2], cx: &App) {
        self.camera.set_expanded_zoom(enabled, anchor);
        if !enabled {
            self.board_tabs.clamp_cameras(anchor);
        }
        self.refresh_shortcut_menu(cx);
    }

    /// The box on the board round what is selected.
    fn selected_frame(&self) -> Option<Frame> {
        let scene = self.scene.as_ref()?;
        self.selection.ids().filter_map(|id| scene.object(id)?.drawable_frame()).reduce(following::union)
    }

    /// Shows the selection at `zoom`, or else what is in the middle of `viewport`.
    pub(super) fn zoom_level(&mut self, zoom: f64, viewport: Frame) {
        match self.selected_frame() {
            Some(frame) => self.camera = nav_history::show_at(self.camera, frame, self.clear_of_chrome(viewport), zoom),
            None => self.camera.zoom_to(zoom, center(viewport)),
        }
    }

    /// Shows the selection, or else what is in the middle of `viewport`, at the next of a few round levels.
    pub(super) fn zoom_to_preset(&mut self, larger: bool, viewport: Frame) {
        const PERCENT: [f64; 9] = [25., 50., 75., 100., 125., 150., 200., 300., 400.];
        let now = (self.camera.zoom() * 100.).round();
        let next = if larger {
            PERCENT.into_iter().find(|&level| level > now)
        } else {
            PERCENT.into_iter().rev().find(|&level| level < now)
        };
        if let Some(level) = next {
            self.zoom_level(level / 100., viewport);
        }
    }

    /// Zooms to the next level: about what shows of the selection, which so stays in view, or else about
    /// the middle of `viewport`.
    pub(super) fn zoom_step(&mut self, larger: bool, viewport: Frame, cx: &mut Context<Self>) {
        let Some(zoom) = self.camera.next_level(larger).filter(|_| self.zoom_clamp.is_none()) else { return };
        let before = self.camera.zoom();
        let clear = self.clear_of_chrome(viewport);
        let seen = self.selected_frame().and_then(|frame| {
            let shown = self.camera.screen_frame(frame);
            let (x, y) = (shown.x.max(clear.x), shown.y.max(clear.y));
            let (w, h) = ((shown.x + shown.w).min(clear.x + clear.w) - x, (shown.y + shown.h).min(clear.y + clear.h) - y);
            (w > 0. && h > 0.).then_some((frame, Frame { x, y, w, h }))
        });
        self.camera.zoom_to(zoom, center(seen.map_or(viewport, |(_, seen)| seen)));
        if self.camera.zoom() == before {
            return;
        }
        if let Some((frame, _)) = seen {
            self.camera = nav_history::pan_to(self.camera, frame, clear);
        }
        self.redraw(cx);
    }

    fn zoom_by(&mut self, factor: f64, anchor: [f64; 2], window: &mut Window, cx: &mut Context<Self>) {
        if self.zoom_clamp.is_some() {
            return;
        }
        let zoom = self.camera.zoom();
        let min = zoom.min(Camera::ZOOM_PRESETS[0]);
        let next = zoom * factor;
        // As far out as in again is 100%, whatever the products round to.
        let next = if (next - 1.).abs() < 1e-6 { 1. } else { next };
        if zoom < BODY_ZOOM && next > zoom {
            self.prepare_web_at(anchor, window, cx);
        }
        self.camera.zoom_to(next.max(min), anchor);
        if self.camera.zoom() != zoom {
            self.redraw(cx);
        }
    }

    /// The board's ink in `viewport`, as much as one frame draws.
    fn show_ink(&mut self, viewport: Frame, window: &mut Window) -> ink::Shown<Arc<RenderImage>> {
        let Some(scene) = &self.scene else { return ink::Shown { layers: Vec::new(), pending: false } };
        let preview = self.edits.preview_with(self.drag.as_ref());
        let hidden = self.picture.iter().flat_map(|picture| picture.hidden.iter().map(String::as_str));
        self.ink.exclude(preview.into_iter().flat_map(Moves::moving_ink).chain(hidden));
        self.ink.show(
            ink::InkScene {
                objects: &scene.objects,
                generation: self.generation,
            },
            self.camera,
            viewport,
            window.scale_factor(),
            |pixels| {
                let side = ink::TILE as u32;
                let buffer = image::RgbaImage::from_raw(side, side, pixels)
                    .expect("a tile's pixels fill it");
                Arc::new(RenderImage::new([image::Frame::new(buffer)]))
            },
            |image| {
                // It only takes the image out of the atlas, and does not fail.
                let _ = window.drop_image(image);
            },
        )
    }

    /// The board, with the layers of `ink` among its objects, and the footer's status.
    fn draw_board(&mut self, viewport: Frame, ink: InkLayers, window: &mut Window, cx: &mut Context<Self>) -> (Div, String) {
        let chrome = self.chrome_text();
        self.point_again(window);
        let notice_width = chrome.px(560.).min(pixels(viewport.w - 48.).max(px(0.)));
        let message = |title: &'static str, detail: &str, failed| message(title, detail, failed, notice_width, chrome);
        let scene = div().relative().flex_1().overflow_hidden();
        let Some(board) = &self.scene else {
            self.board_view.take();
            self.reveal = None;
            let notice = match &self.availability {
                Availability::Unlinked => message("Connecting…", "Looking for local easld", false),
                _ if self.board_tabs.reconnecting() => message("Reconnecting…", "R: Retry now", false),
                Availability::EmptyHost if matches!(self.target, BoardTarget::HostOnly) => {
                    message("No board selected", "Choose + to open a board", false)
                }
                Availability::EmptyHost => {
                    let actions: &[_] = if self.connection.local() {
                        &[Action::NewBoard, Action::OpenBoardFolder, Action::OpenRemote]
                    } else {
                        &[Action::OpenBoard, Action::OpenRemote]
                    };
                    self.starts("No open boards", actions, viewport.w, chrome, cx)
                }
                Availability::Connecting if matches!(self.target, BoardTarget::Discover) => {
                    message(
                        "Finding open boards…",
                        "Reading the host's board list",
                        false,
                    )
                }
                Availability::Unavailable(err)
                | Availability::Disconnected(err)
                | Availability::Failed(err) => message("Could not read board", err, true),
                Availability::Closed => {
                    message("Host closed board", "Waiting for it to reopen", false)
                }
                _ => message("Opening board…", "", false),
            };
            let place = div().absolute().top_0().bottom_0().left(pixels(viewport.x)).w(pixels(viewport.w));
            return (scene.bg(rgb(BOARD)).child(place.flex().items_center().justify_center().child(notice)), String::new());
        };
        let plain = self.picture.as_ref().is_some_and(|picture| picture.plain);
        let scene = if plain { scene.bg(rgb(BOARD)) } else { scene.child(scene_chrome::dot_grid(self.camera)) };
        let zoom = self.camera.zoom();
        let card_text = CardText::new(chrome, zoom);
        let view = PaintBounds::viewport(self.camera, viewport);
        let paints = paints_in(view);
        let index = self.board_view.get_or_init(|| BoardView::new(&board.objects));
        let can_fetch = self.images.begin();
        let captions = index.captions(&board.objects);
        self.web.begin(self.camera.world(center(viewport)));
        self.code.begin();
        self.code.measure(window.text_system());
        self.changes.begin();
        let scale = window.scale_factor();
        let mut previews = Vec::new();
        let mut sources = Vec::new();
        let mut browsers = Vec::new();
        let mut diffs = Vec::new();
        let mut notes = Vec::new();
        let mut diagrams = Vec::new();
        let mut pictures = Vec::new();
        let mut quotes = Vec::new();
        let can_read_notes = matches!(self.availability, Availability::Live) && !board.closed;
        let changes_keys = self.changes_keys().map(str::to_owned);
        let mut changes_in_view = false;
        let mut in_view = 0;
        let mut files_in_view = false;
        let mut graphs = Vec::new();
        let mut aims = None;
        let marquee = match &self.drag {
            Some(Drag::Marquee(pointer)) => pointer.bounds(viewport),
            _ => None,
        };
        let group = self.active_group(board);
        let members = group.map(BoardObject::members);
        let mut selected = marquee.is_none().then(|| {
            index.object(&board.objects, self.selection.single()?)
        }).flatten();
        let mut selected_count = marquee.map_or(self.selection.len(), |_| 0);
        let browser_typing = self.browsers.typing(self.selection.single());
        let resize = self.tool == Tool::Select
            && marquee.is_none()
            && selected_count == 1
            && self.terminals.typing().is_none()
            && !browser_typing
            && matches!(self.answering.keys(), Keys::Browse)
            && self.edits.texts.open.is_none()
            && self.edit_scene().is_some();
        let preview = self.edits.preview_with(self.drag.as_ref());
        let following = match &self.drag {
            Some(Drag::Aim(aim)) => self.aimed(board, aim, viewport).map(|(reroute, _)| Following::aimed(&reroute, board)),
            _ => None,
        }.or_else(|| Some(Following::new(preview?, board, |id| index.object(&board.objects, id), |tile, line| {
            let y = self.code.anchor(&tile.object.id, line, || CodeLayout::new(tile.object, self.camera.screen_frame(tile.frame), zoom))?;
            Some(self.camera.world([0., y])[1])
        })));
        let mut candidates = view.map_or_else(Vec::new, |view| index.candidates(&board.objects, view, preview, following.as_ref()));
        let objects = candidates.iter().map(|&i| &board.objects[i]);
        self.notes.begin(board.objects.len(), objects, |object| {
            let Some(frame) = object.drawable_frame() else { return false };
            let frame = preview.map_or(frame, |gesture| gesture.shown(object, frame));
            zoom >= BODY_ZOOM && NoteLayout::new(self.camera.screen_frame(frame), zoom, object.content_zoom)
                .is_some_and(|layout| viewport.intersects(layout.rows))
        });
        let mut children: Vec<AnyElement> = Vec::with_capacity(candidates.len() + ink.len());
        let mut choices = Vec::new();
        let far = zoom < BODY_ZOOM && self.picture.is_none();
        let mut browser_pixels = viewport.w * viewport.h;
        self.miniatures.begin((self.link, board.epoch), zoom, |id| index.object(&board.objects, id).is_some(), |image| {
            drop(window.drop_image(image));
        });
        // A screen reader is told of what is drawn.
        let keeps = self.picture.is_none() && !window.is_a11y_active();
        if keeps {
            let under = self.tile_under(xy(window.mouse_position()), window).map(str::to_owned);
            let look = self.tiles_look(board, scale);
            let camera = [self.camera.offset[0], self.camera.offset[1], zoom];
            self.kept.begin((self.link, board.epoch), look, camera, under, window);
        }
        let ahead = if keeps && !far && self.drag.is_none() && self.kept.looks_ahead() {
            let around = self.tiles_around(board, index, viewport);
            self.kept.ahead(around, &board.objects, window)
        } else {
            Vec::new()
        };
        candidates.extend(&ahead);
        candidates.sort_unstable();
        let mut overview = Overview::default();
        for item in paint_order(candidates, ink) {
            let (object, aside, is_ahead) = match item {
                Paint::Ink(tiles) => {
                    overview.flush(&mut children);
                    children.push(ink_layer(tiles).into_any_element());
                    continue;
                }
                Paint::Object(at) => (&board.objects[at], captions.get(at), ahead.contains(&at)),
            };
            if self.picture.as_ref().is_some_and(|picture| picture.hides(&object.id)) {
                continue;
            }
            let Some(frame) = object.drawable_frame() else { continue };
            let moved = following.as_ref().and_then(|following| following.frame(&object.id));
            let frame = moved.unwrap_or_else(|| {
                self.text_frame(&object.id, preview.map_or(frame, |gesture| gesture.shown(object, frame)))
            });
            let follows = following.as_ref().and_then(|following| following.path(&object.id));
            let live_path = follows.map(|path| Cow::Borrowed(&path.points[..]))
                .or_else(|| Some(Cow::Owned(self.code_path(object, |id| index.object(&board.objects, id))?)));
            // A caption keeps its place beside an arrow only while that moves as it is.
            let aside = aside.filter(|_| follows.is_none_or(|path| path.whole));
            if !is_ahead && !shows(object, frame, &paints) && !aside.is_some_and(|aside| paints(captions::bounds(aside.chip, frame)))
                && !live_path.as_ref().is_some_and(|path| {
                    view.is_some_and(|view| shows_live_route(object, frame, path, view))
                })
            {
                continue;
            }
            let world = frame;
            let frame = self.camera.screen_frame(frame);
            let is_selected = if let Some(area) = marquee {
                let hit = marquee_hits(area, object, frame, self.camera)
                    && in_group_scope(members, &object.id);
                if hit {
                    selected = Some(object);
                    selected_count += 1;
                }
                hit
            } else {
                self.selection.contains(&object.id)
            };
            let handles = is_selected && resize && resizable(object);
            in_view += usize::from(viewport.intersects(frame));
            if let Some(calls) = object.calls().filter(|_| self.picture.is_none() && viewport.intersects(frame)) {
                files_in_view |= bodied(frame, zoom);
                if self.graphs.calls.wants(object, calls, &board.board) {
                    graphs.push(object.id.clone());
                }
            }
            let is_tile = !drawing(&object.kind) && object.kind != Kind::Group;
            // What was painted before a page came is not what there is of it now.
            let page = matches!(object.kind, Kind::Browser | Kind::Html | Kind::Video);
            let terminal = (object.kind == Kind::Terminal)
                .then(|| self.terminals.card(&object.id))
                .flatten();
            let typing = is_selected && (browser_typing || terminal.as_ref().is_some_and(terminal_view::Card::typing)
                || self.types_in(&object.id) || self.answering.composing_at(&object.id, Place::Tile));
            let ring_color = if typing { FOCUS_RING } else { ACCENT };
            let notice = if is_tile { self.tile_notice(object, terminal.as_ref()) } else { None };
            if object.kind == Kind::Browser && notice.as_ref().is_some_and(|notice| !notice.over) {
                // Or a page that another machine draws would wait with the news that it is there again.
                self.browsers.draw_on(object);
            }
            // A question changes with what the user picks and types, and a board has few of them. Of what
            // a tile says in place of its contents there is no picture.
            if is_tile && self.picture.is_none() && object.kind != Kind::Question && notice.is_none() && viewport.intersects(frame) && (far || bodied(frame, zoom)) {
                // As it is where it can be read, there from the start when the board is zoomed out.
                let at = if far { zoom } else { BODY_ZOOM };
                let bar = Bar {
                    title: tile_frame::name(object, self.file_titles.title(&self.code, object).or_else(|| self.terminals.name(object))),
                    mark: tile_frame::mark(object, terminal.as_ref()),
                    says: (object.kind == Kind::Terminal).then(|| {
                        terminal_view::says(object, terminal.as_ref(), terminal.as_ref().and_then(terminal_view::Card::standing))
                    }),
                    author: object.author_name(board).filter(|_| !self.hide_board_chrome),
                    place: self.browsers.elsewhere(object).filter(|_| !self.hide_board_chrome),
                    percent: self.shown_zoom(object, object.frame.w),
                    cross: !self.hide_board_chrome && tile_frame::crossed(object.frame.w),
                };
                let mut contents = Contents {
                    notes: &mut self.notes, code: &mut self.code, changes: &mut self.changes, images: &mut self.images,
                    web: &mut self.web, browsers: &self.browsers, graphs: &self.graphs, terminals: &self.terminals, chrome,
                    zoom: at, density: scale, live: can_read_notes,
                };
                let version = contents.version(object);
                let key = bar.version();
                let spot = Spot::new(object, at, scale);
                let mut face = Face::Blank;
                let (itself, stale) = if far {
                    let shown = self.miniatures.show(object, spot, version, key);
                    let kept = if shown.picture.is_none() && !page { self.kept.stand_in(&object.id, window) } else { None };
                    let itself = shown.itself && kept.is_none();
                    face = shown.picture.map(Face::Small).or(kept.map(Face::Kept)).unwrap_or(Face::Blank);
                    (itself, shown.stale)
                } else {
                    (true, self.miniatures.shows_itself(object))
                };
                // A browser makes its first picture even if its tile can already draw its own chrome.
                if far && object.kind == Kind::Browser
                    && (stale || version.is_some() || self.browsers.last(object).is_none() || self.browsers.visiting(object))
                    && self.miniatures.visits(object, version.is_some() && !self.browsers.page(object).is_some_and(|page| page.loading))
                {
                    // Prepare a readable frame without restarting the capture on zoom. Spend at most
                    // one screen of extra pixels, only for pages this viewer draws.
                    let area = object.frame.w * object.frame.h;
                    let at = if area <= browser_pixels && self.browsers.draws(object) {
                        browser_pixels -= area;
                        1.
                    } else {
                        BODY_ZOOM
                    };
                    let whole = Frame { w: object.frame.w * at, h: object.frame.h * at, ..frame };
                    let body = browser_tiles::local_body(whole, at);
                    browsers.push((object, browser_tiles::Look::of(object, [whole, body], at, scale)));
                    self.browsers.draw_on(object);
                }
                // A page that is not open has nothing newer to show than the picture there is.
                let closed = object.kind == Kind::Browser && matches!(face, Face::Small(_)) && version.is_none();
                if stale && !closed && self.miniatures.turn(object) {
                    let start = Instant::now();
                    let sketch = contents.sketch(object, &bar, window);
                    self.miniatures.sketching += start.elapsed();
                    match sketch {
                        Ok(sketch) => self.miniatures.order(object, spot, version.unwrap_or(0), key, sketch),
                        Err(needs) => {
                            self.miniatures.wait(object);
                            // A tile that shows itself asks for what it needs.
                            match needs.filter(|_| !itself && board.opening.is_some()) {
                                Some(Needs::Code(request)) => sources.push((object, request)),
                                Some(Needs::Changes) => diffs.push(object),
                                Some(Needs::Note) => notes.push(object),
                                Some(Needs::Image(tier)) if can_fetch => previews.push((object, tier)),
                                _ => {}
                            }
                            if !itself && object.kind == Kind::Note && self.notes.wants_diagram(object, can_read_notes) {
                                diagrams.push(object);
                            }
                            if !itself && object.kind == Kind::Note && can_read_notes && self.notes.wants_pictures(object) {
                                pictures.push(object);
                            }
                            if !itself && object.kind == Kind::Note && can_read_notes && self.notes.wants_quotes(object) {
                                quotes.push(object);
                            }
                        }
                    }
                }
                if page {
                    self.web.passes(object, far.then_some(zoom * f64::from(scale)));
                    if far && object.kind == Kind::Html {
                        // A page's first frame may not have all of it.
                        self.browsers.draw_on(object);
                    }
                }
                if !itself {
                    let corner = radius(frame, false, zoom);
                    overview.push(overview::Tile { frame, face, corner, edge: edge(false, titled(frame, zoom)) });
                    if is_selected {
                        overview.flush(&mut children);
                        children.push(tile_frame::ring(frame, corner, ring_color).into_any_element());
                    }
                    if handles {
                        children.extend(tile_frame::handles(frame));
                    }
                    continue;
                }
            }
            let intersects = viewport.intersects(frame);
            if is_tile && !is_selected && !intersects && !is_ahead {
                continue;
            }
            let keeps = keeps && is_tile && (intersects || is_ahead);
            // What it lacks is asked for once it is in view.
            let can_read_notes = can_read_notes && !is_ahead;
            // What is kept of it is all of it, wherever the board goes.
            let viewport = if keeps { frame } else { viewport };
            let strip = notice.as_ref().map_or(0., |notice| notice.strip(zoom, chrome));
            let mut art = ImageArt::Static;
            let mut content = None;
            let rendered = image_tiles::rendered(&object.kind);
            if (object.kind == Kind::Image || rendered) && bodied(frame, zoom) {
                let mut body = image_body(frame, zoom);
                body.x += frame.x;
                body.y += frame.y;
                if viewport.intersects(body) {
                    let tier = image_tiles::tier(body, scale);
                    let (shown, wanted) = self.images.observe(object, tier);
                    art = shown;
                    files_in_view |= !rendered;
                    if can_fetch && wanted && !rendered && board.opening.is_some()
                        && matches!(self.availability, Availability::Live) && !board.closed
                    {
                        previews.push((object, tier));
                    }
                    if rendered {
                        let undrawn = self.web.draws() || self.images.undrawn(&object.id);
                        let display = if far { 0. } else { scale };
                        if let Some(local) = self.web.observe(object, zoom * f64::from(scale), display, undrawn) {
                            art = local;
                        } else if matches!(art, ImageArt::Static) && self.images.asking() {
                            art = ImageArt::Local(None, Some("Loading…".into()));
                        }
                        let body = image_body(frame, zoom);
                        content = self.browsers.paint(object, body, strip, body_corner(zoom)).zip(self.browsers.still(object)).map(|(painted, image)| {
                            div().absolute().top_0().left_0().size_full()
                                .child(web_tiles::backdrop(&object.kind, image, body, body_corner(zoom))).child(painted)
                        });
                        if content.is_none()
                            && let ImageArt::Local(Some(image), _) = &art
                            && let stretch = self.web.stretch(object)
                            && stretch != 1.
                        {
                            content = Some(div().absolute().top_0().left_0().size_full()
                                .child(web_tiles::backdrop(&object.kind, image, body, body_corner(zoom)))
                                .child(image_tiles::paint_stretched(image.clone(), body, strip, body_corner(zoom), stretch)));
                        }
                    }
                }
            }
            let mut kept = None;
            if keeps {
                let alone = is_selected && selected_count == 1;
                let closed = self.closed_question_key(board, object);
                let used = is_ahead || self.types_in(&object.id) || !self.kept.zooms() && (
                    alone || self.kept.pointed(&object.id) || object.kind == Kind::Question && closed.is_none()
                        || changes_keys.as_deref() == Some(object.id.as_str())
                );
                let key = self.tile_key(object, terminal.as_ref(), &art, is_selected, closed);
                let plan = self.kept.plan(&object.id, key, closed.is_some(), used, !page, window);
                let instead = (plan.draws != Draws::Now).then(|| overview::Tile {
                    frame,
                    face: plan.kept.map(Face::Kept).or_else(|| self.miniatures.stand_in(object).map(Face::Small)).unwrap_or(Face::Blank),
                    corner: radius(frame, false, zoom),
                    edge: edge(false, titled(frame, zoom)),
                });
                if plan.draws != Draws::Not {
                    kept = self.kept.drawing(&object.id, instead);
                } else if let Some(instead) = instead {
                    files_in_view |= object.kind == Kind::Image || object.live_code_source || self.notes.files(&object.id).next().is_some();
                    match object.kind {
                        Kind::Browser if !far => if let Some(body) = browser_tiles::body(frame, zoom) {
                            browsers.push((object, browser_tiles::Look::of(object, [frame, body], zoom, scale)));
                        },
                        Kind::Changes => {
                            self.changes.keep(&object.id);
                            changes_in_view = true;
                        }
                        Kind::Code => self.code.keep(&object.id),
                        Kind::Note => self.notes.keep(&object.id),
                        _ => {}
                    }
                    let corner = instead.corner;
                    overview.push(instead);
                    if is_selected || self.previewed() == Some(object.id.as_str()) {
                        overview.flush(&mut children);
                        children.push(tile_frame::ring(frame, corner, ring_color).into_any_element());
                    }
                    if let Some(text) = self.text_overlay(&object.id, frame, cx) {
                        overview.flush(&mut children);
                        children.push(text.into_any_element());
                    }
                    if handles {
                        children.extend(tile_frame::handles(frame));
                    }
                    continue;
                }
            }
            let mut line = None;
            if object.kind == Kind::Browser
                && let Some(body) = browser_tiles::body(frame, zoom)
                && viewport.intersects(body)
            {
                if !far {
                    browsers.push((object, browser_tiles::Look::of(object, [frame, body], zoom, scale)));
                }
                let body = browser_tiles::local_body(frame, zoom);
                if (!self.browsers.comes(object) || self.browsers.last(object).is_some())
                    && let Some(painted) = self.browsers.paint(object, body, strip, body_corner(zoom))
                {
                    content = Some(div().absolute().top_0().left_0().size_full().cursor(self.browsers.cursor(object)).child(painted));
                }
                line = self.browser_prompt(object, zoom, cx).or_else(|| self.browser_notice(object, zoom, cx));
            }
            if object.kind == Kind::Code
                && let Some(layout) = CodeLayout::new(object, frame, zoom)
                && viewport.intersects(layout.rows)
            {
                files_in_view |= object.live_code_source;
                let (body, wanted) = self.code.observe_code(object, layout, &self.code_input, Some(cx));
                content = body;
                if can_read_notes && let Some(wanted) = wanted {
                    sources.push((object, wanted));
                }
            }
            if object.kind == Kind::Changes
                && let Some(layout) = ChangesLayout::new(object, frame, zoom)
                && viewport.intersects(layout.body)
            {
                let look = changes_tiles::Look {
                    review: &self.review,
                    keys: changes_keys.as_deref() == Some(object.id.as_str()),
                    edits: &self.edits,
                    viewed: self.edits.viewed(&object.id),
                };
                content = self.changes.paint(object, layout, look, window, cx);
                changes_in_view = true;
                if can_read_notes && self.changes.wants(object) {
                    diffs.push(object);
                }
            }
            if object.kind == Kind::Note
                && object.problem().is_none()
                && let Some(layout) = NoteLayout::new(frame, zoom, object.content_zoom)
                && viewport.intersects(layout.rows)
            {
                let (body, wanted) = self.notes.observe(object, self.edits.texts.draft(&object.id), layout, scale, self.selection.single() == Some(&object.id), cx);
                // The text shows as it is typed, over the tile.
                content = if self.types_in(&object.id) {
                    Some(div())
                } else {
                    body.map(|body| body.mt(pixels(self.text_bar(&object.id)))
                        .when(handles, |body| body.cursor(gpui::CursorStyle::IBeam)))
                };
                if wanted && can_read_notes {
                    notes.push(object);
                }
                if self.notes.wants_diagram(object, can_read_notes) {
                    diagrams.push(object);
                }
                if can_read_notes && self.notes.wants_pictures(object) {
                    pictures.push(object);
                }
                if can_read_notes && self.notes.wants_quotes(object) {
                    quotes.push(object);
                }
                files_in_view |= self.notes.files(&object.id).next().is_some();
            }
            let mut asked = None;
            if object.kind == Kind::Question {
                (content, asked) = self.question_tile(board, object, frame, zoom, cx).unzip();
            }
            if object.kind == Kind::Diagram && bodied(frame, zoom) {
                let body = graph_body(frame, zoom);
                if viewport.intersects(body) {
                    content = self.graphs.paint(object, body, zoom * object.content_zoom, is_selected, cx);
                }
            }
            if let Some((id, message)) = &self.link_notice && id == &object.id {
                let px = |length: f32| px(length * zoom as f32);
                line = Some(div().absolute().left(px(4.)).right(px(4.)).bottom(px(3.))
                    .px(px(4.)).rounded(px(3.)).bg(rgb(PANEL)).text_size(px(11.))
                    .truncate().child(ZoomText::new(*message, zoom as f32)));
            }
            let mut ring = None;
            let labeled = self.edits.texts.labeled(object);
            let object = labeled.as_ref().unwrap_or(object);
            let tile = if drawing(&object.kind) {
                let moving = object.is_ink() && preview.is_some_and(|moves| moves.moves(&object.id));
                Some(match object.arrow() {
                    Some(arrow) => {
                        let path = live_path.as_deref().unwrap_or(arrow.path());
                        if is_selected && resize {
                            aims = self.aim_handles(path);
                        }
                        // The points are of the board, where its frame is unless it follows.
                        let world = if follows.is_some() { world } else { object.frame };
                        drawn_arrow(arrow, world, frame, path, zoom, is_selected, aside)
                    }
                    None => drawn_shape(object, frame, zoom, is_selected, moving),
                }.into_any_element())
            } else {
                // A question's own title bar says who asks.
                let question = object.kind == Kind::Question && content.is_some();
                let author = (!self.hide_board_chrome && !question).then(|| {
                    object.author_name(board).filter(|_| {
                        let (header, sides) =
                            if object.kind == Kind::Group { (GROUP_HEADER, 28.) } else { (TILE_HEADER, 16.) };
                        holds(frame, zoom, 160. + sides + 2., header + 2.)
                    })
                }).flatten();
                let controls = if titled(frame, zoom) && object.kind != Kind::Group {
                    self.tile_controls(object, terminal.as_ref(), frame, zoom, cx)
                } else {
                    Default::default()
                };
                ring = (is_selected || self.previewed() == Some(object.id.as_str())).then(|| {
                    let radius = radius(frame, object.kind == Kind::Group, zoom);
                    tile_frame::ring(frame, radius, ring_color).into_any_element()
                });
                let (asker, words) = asked.unzip();
                let shows_body = is_tile && bodied(frame, zoom);
                let waits = (shows_body && notice.is_none() && content.is_none() && can_read_notes)
                    .then(|| self.tile_progress(object, &art, frame, zoom)).flatten()
                    .map(|says| match self.miniatures.stand_in(object).filter(|_| !self.browsers.comes(object)) {
                        Some(picture) => overview::stand_in(picture, frame, zoom).into_any_element(),
                        None => tile_notice::progress(object, says, image_body(frame, zoom), zoom, chrome),
                    });
                Some(card(object, frame, zoom, &card_text, CardContent {
                    terminal, image: art, preview: content, author,
                    place: self.browsers.elsewhere(object).filter(|_| !self.hide_board_chrome),
                    title: asker.as_deref().or_else(|| self.file_titles.title(&self.code, object)).or_else(|| self.terminals.name(object)),
                    words: words.flatten(), controls, waits,
                    notice: notice.filter(|_| shows_body).map(|notice| notice.draw(object, frame, zoom, chrome, cx)),
                }, window)
                    .children(self.browser_chrome_tile(object, frame, zoom, cx))
                    .children(self.browser_find_bar(object, frame, zoom, cx))
                    .children(line)
                    .into_any_element())
            };
            if let Some(tile) = tile {
                overview.flush(&mut children);
                children.push(match kept {
                    Some(kept) => kept.record(tile),
                    None => tile,
                });
                children.extend(ring);
                // Two versions of a text are to be chosen from, so no tile covers that.
                let over = if self.edits.texts.split(&object.id) { &mut choices } else { &mut children };
                over.extend(self.text_overlay(&object.id, frame, cx).map(IntoElement::into_any_element));
                if handles {
                    children.extend(tile_frame::handles(frame));
                }
            }
        }
        overview.flush(&mut children);
        children.append(&mut choices);
        children.extend(self.loose_texts(cx).into_iter().map(IntoElement::into_any_element));
        if let Some(work) = self.miniatures.work() {
            let drawn = cx.background_executor().spawn(async move { work() });
            cx.spawn_in(window, async move |viewer, cx| {
                let done = drawn.await;
                let _ = viewer.update_in(cx, |viewer, window, cx| {
                    viewer.miniatures.finish(done, |image| drop(window.drop_image(image)));
                    viewer.redraw(cx);
                });
            }).detach();
        }
        if self.miniatures.unloaded {
            cx.on_next_frame(window, |viewer, _, cx| viewer.redraw(cx));
        }
        self.miniatures.sleep(cx);
        self.kept.catch_up(window, cx);
        files_in_view |= browsers.iter().any(|(object, _)| object.page.as_deref().is_some_and(|page| page.reloads));
        let watch_files = files_in_view && matches!(self.availability, Availability::Live) && self.picture.is_none();
        let browser_dialog = self.picture.is_none()
            && self.browsers.visible(&board.board, &browsers, self.selection.single(), window, cx);
        if matches!(self.availability, Availability::Live) && !board.closed {
            self.web.draw(board, window, cx);
        }
        for (object, tier) in previews.into_iter().rev() {
            if !self.images.start(board, object, tier, window, cx) {
                break;
            }
        }
        self.code.cancel_hidden();
        for (object, request) in sources.into_iter().rev() {
            if !self.code.start(board, object, request, window, cx) {
                break;
            }
        }
        for object in diffs.into_iter().rev() {
            if !self.changes.start(board, object, window, cx) {
                break;
            }
        }
        if changes_in_view {
            self.changes.watch(window, cx);
        }
        self.notes.cancel_hidden();
        self.notes.release_pictures(window);
        let draw_attachments = self.picture.is_some() || window.is_visible();
        if !draw_attachments {
            self.notes.pause_pictures();
        }
        for object in notes.into_iter().rev() {
            if !self.notes.start(board, object, window, cx) {
                break;
            }
        }
        for object in diagrams.into_iter().rev() {
            if !self.notes.start_diagram(object, window, cx) {
                break;
            }
        }
        for object in pictures.into_iter().rev() {
            if !draw_attachments || !self.notes.start_pictures(board, object, window, cx) {
                break;
            }
        }
        quotes.sort_by_key(|object| self.notes.quotes_asked(&object.id));
        for object in quotes {
            if !self.notes.start_quotes(board, object, window, cx) {
                break;
            }
        }
        let mut scene = scene.children(children);
        if let Some(group) = group
            && let Some(frame) = group.drawable_frame()
        {
            let frame = preview.map_or(frame, |gesture| gesture.shown(group, frame));
            scene = scene.child(scene_chrome::dim(self.camera.screen_frame(frame), zoom));
        }
        let flash = self.reveal.as_ref().filter(|_| self.availability.records_navigation()).and_then(|reveal| {
            let strength = reveal.strength(self.link, board, self.selection.single(), Instant::now());
            if strength <= 0. { return None; }
            let object = index.object(&board.objects, &reveal.id)?;
            let frame = object.drawable_frame()?;
            let frame = preview.map_or(frame, |gesture| gesture.shown(object, frame));
            let frame = self.camera.screen_frame(frame);
            viewport.intersects(frame).then_some((frame, strength))
        });
        if let Some((frame, strength)) = flash {
            scene = scene.child(scene_chrome::flash(frame, zoom, strength));
            self.reveal.as_mut().unwrap().schedule(cx);
        } else {
            self.reveal = None;
        }
        scene = scene.children(self.callouts(board, index, preview, viewport, window, cx));
        scene = scene.children(self.far_name(board, viewport).filter(|_| self.picture.is_none()));
        let bind = match &self.drag {
            Some(Drag::Aim(aim)) => self.aimed(board, aim, viewport).and_then(|(_, object)| object),
            Some(Drag::Draw(gesture)) => gesture.binds().and_then(|at| self.bind_at(board, at)),
            _ => None,
        };
        // What the arrow's end is bound to if it is released here.
        if let Some(object) = bind {
            let frame = self.camera.screen_frame(object.frame);
            let frame = Frame { x: frame.x - 3., y: frame.y - 3., w: frame.w + 6., h: frame.h + 6. };
            scene = scene.child(tile_frame::ring(frame, radius(frame, false, zoom) + 3., ACCENT));
        }
        for [x, y] in aims.into_iter().flatten() {
            scene = scene.child(div().absolute().left(pixels(x.round() - 5.)).top(pixels(y.round() - 5.)).size(px(10.))
                .rounded_full().bg(gpui::white()).border(px(1.5)).border_color(rgb(ACCENT)));
        }
        if let Some(area) = marquee {
            scene = scene.child(
                div()
                    .absolute()
                    .left(pixels(area.x))
                    .top(pixels(area.y))
                    .w(pixels(area.w.max(1.)))
                    .h(pixels(area.h.max(1.)))
                    .border_1()
                    .border_color(rgb(MUTED))
                    .bg(tint(MUTED, 0x20)),
            );
        }
        if let Some(Drag::Draw(gesture)) = &self.drag
            && let Some(draft) = self.drawing_draft(gesture, board, viewport)
        {
            scene = scene.child(drawing_preview(draft, self.camera, self.drawing_style));
        }
        for stroke in self.edits.ink_previews() {
            scene = scene.child(freehand_preview(stroke.screen_points(self.camera), drawing_color(stroke.style.color), ink::pen_width(zoom), false));
        }
        match &self.drag {
            Some(Drag::Ink(path)) => scene = scene.child(freehand_preview(path.points(), drawing_color(self.drawing_style.color), ink::pen_width(zoom), false)),
            Some(Drag::Lasso(lasso)) => scene = scene.child(freehand_preview(lasso.path.points(), ACCENT, 1., true)),
            _ => {}
        }
        scene = scene.children(self.draw_pointed());
        let mut status = format!(
            "Rev {}   ·   {}   ·   {} of {} in view",
            board.revision, zoom_text(zoom), in_view, board.objects.len(),
        );
        if let Some(group) = group {
            status.push_str("   ·   ");
            status.push_str(group.title());
        }
        use std::fmt::Write;
        if selected_count > 1 {
            let _ = write!(status, "   ·   {selected_count} selected");
        } else if let Some(object) = selected {
            let _ = write!(status, "   ·   Selected: {}", short_line(object.title()));
        }
        if browser_dialog {
            self.sync_browser_dialog(window, cx);
        }
        if watch_files {
            self.watch_files(window, cx);
        }
        if !graphs.is_empty() {
            self.refresh_graphs(graphs, cx);
        }
        (scene, status)
    }
}

/// A notice where a board would be: neutral, or red for one that could not be read.
fn message(title: &'static str, detail: &str, failed: bool, width: Pixels, chrome: ChromeTextSize) -> Div {
    let (surface, edge, heading) = if failed {
        (ERROR_SURFACE, ERROR, ERROR)
    } else {
        (TILE, HAIRLINE, INK)
    };
    div()
        .max_w(width)
        .bg(rgb(surface))
        .border_1()
        .border_color(rgb(edge))
        .rounded(px(10.))
        .p_4()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(chrome.px(15.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(heading))
                .child(title),
        )
        .children((!detail.is_empty()).then(|| div().text_size(chrome.px(13.)).text_color(rgb(MUTED)).child(detail.to_owned())))
}

fn zoom_text(zoom: f64) -> String {
    let percent = zoom * 100.;
    if percent < 0.1 {
        "<0.1%".into()
    } else if zoom < Camera::ZOOM_PRESETS[0] {
        format!("{percent:.2}%")
    } else {
        format!("{percent:.0}%")
    }
}

fn footer_text(label: &'static str, details: String, compact_tabs: bool) -> (Option<&'static str>, SharedString) {
    if compact_tabs && label == "Live" {
        (Some(label), details.into())
    } else if details.is_empty() {
        (None, label.into())
    } else {
        (None, format!("{label}   ·   {details}").into())
    }
}

impl Viewer {
    fn scroll_board(&mut self, event: &gpui::ScrollEvent, over_work: bool, window: &mut Window, cx: &mut Context<Self>) {
        use terminal_view::{ChromeScroll, ScrollChrome::WorkPanel};

        if event.touch_phase != gpui::TouchPhase::Cancelled
            && (self.dialogs().into_iter().any(|open| open) || self.drag.as_ref().is_some_and(Drag::canvas))
        {
            return;
        }
        match self.scroll_chrome(event, over_work.then_some(WorkPanel), window, cx) {
            ChromeScroll::Owned(WorkPanel) if over_work => return, // Keep GPUI's native list scrolling.
            ChromeScroll::Owned(_) | ChromeScroll::Swallow => return cx.stop_propagation(),
            ChromeScroll::Pass => {}
        }
        if over_work {
            cx.stop_propagation();
        }
        self.attention.focus_tile = None;
        if self.wheel_zooms_tile(event, cx) {
            cx.stop_propagation();
            return;
        }
        let viewport = self.viewport(window);
        let zooming = event.modifiers.secondary(cx);
        if !zooming {
            self.web_wheel(event, window, cx);
        }
        if self.content_scroll(event, zooming, viewport, cx) {
            cx.stop_propagation();
            return;
        }
        if event.touch_phase == gpui::TouchPhase::Cancelled {
            return;
        }
        let [dx, dy] = xy(event.delta.pixel_delta(px(16. * terminal_view::NOTCH_LINES)));
        // A turn that is mostly sideways pans with the zoom key held too.
        if zooming && dy.abs() >= dx.abs() {
            self.zoom_by(f64::exp2(dy / ZOOM_DOUBLED), xy(event.position), window, cx);
        } else {
            self.pan_board_scroll([dx, dy], cx);
        }
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.picture.is_some() {
            return self.draw_picture(window, cx);
        }
        self.kept.listen(cx);
        if std::mem::take(&mut self.board_tabs.connect_switch) {
            self.connect(window, cx);
        }
        self.end_notice(cx);
        note_style::measure(cx.text_system());
        if let Some(scene) = &self.scene {
            self.composer.follow_selection(self.selection.single(), scene);
        }
        // Whatever ended a stretch of typing, whose pastes went at once, asked for this frame: a
        // read of the clipboard for those pastes, which can never land now, stops.
        for session in self.answering.abandoned() {
            clipboard::abandon(session);
        }
        self.settle_text();
        // What was typed and left goes to the host once nothing is dragged.
        self.drain_edits();
        if !self.edits.busy() && !self.edits.texts.saving() && let Some(next) = self.edits.texts.closing.take() {
            self.close_tiles(next, window, cx);
        }
        self.read_texts(window, cx);
        self.feed_go_to(window, cx);
        let (label, status_color) = if self.board_tabs.reconnecting() {
            ("Reconnecting… · R: Retry now", STALE)
        } else if self.late && matches!(self.availability, Availability::Live) {
            ("Waiting for the host…", STALE)
        } else {
            self.availability.badge(self.scene.as_ref())
        };
        self.answering.follow_selection(self.selection.single());
        self.follow_work_settings();
        let mods = self.prepare_mod_chrome(self.canvas_base(window, self.work.open), cx);
        let viewport = mods.board;
        let mod_docks = self.mod_fit_docks();
        self.keep_board_fitted(viewport, board_tabs::FitRoom { window: window.viewport_size(), mod_docks });
        if let Some((started, from)) = self.zoom_clamp {
            let remaining = 1. - started.elapsed().as_secs_f64() / 0.14;
            if remaining <= 0. || self.camera.zoom() <= 1. {
                self.zoom_clamp = None;
                self.set_expanded_zoom(false, center(viewport), cx);
            } else {
                self.camera.zoom_to(1. + (from - 1.) * remaining.powi(3), center(viewport));
                window.request_animation_frame();
            }
        }
        if let Some(glide) = &mut self.glide {
            if glide.advance(&mut self.camera) {
                cx.on_next_frame(window, |viewer, _, cx| viewer.redraw(cx));
            } else {
                self.glide = None;
            }
        }
        self.save_board_viewport();
        self.settle_wheel_zoom();
        self.sync_terminals(viewport, window, cx);
        self.type_early(cx);
        self.reveal_browser(window, cx);
        self.finish_attention_focus(window);
        self.refresh_attention_dwell(viewport, window, cx);
        #[cfg(target_os = "macos")]
        {
            let checked = self.follow_terminal().is_some_and(|tile| tile.terminal_follows);
            if self.menu_follow != checked {
                self.menu_follow = checked;
                self.refresh_shortcut_menu(cx);
            }
        }
        self.sync_previews(window);
        self.sync_browser_streams(window, cx);
        let shown = self.show_ink(viewport, window);
        // The ink a frame leaves undrawn, the next draws.
        if shown.pending {
            window.request_animation_frame();
        }
        self.run_review(cx);
        self.follow_pages(viewport, window, cx);
        self.hovered_title = self.title_under_pointer(window).map(str::to_owned);
        self.lay_out_texts(window);
        let (mut board, details) = self.draw_board(viewport, shown.layers, window, cx);
        self.refresh_snapshots(window, cx);
        let window_width = window.viewport_size().width;
        let footer_height = self.footer_height(window_width);
        self.sync_work(cx);
        self.refresh_work();
        let panel_width = self.work.width(window_width.into());
        let beside = [viewport.x as f32, (f64::from(window_width) - viewport.x - viewport.w) as f32];
        let below = f64::from(window.viewport_size().height) - viewport.y - viewport.h;
        let top_prompt = self.composer_visible() && self.top_prompt(None, viewport).is_some();
        if self.work.open {
            board = board.child(self.work_panel(panel_width, window, cx));
        }
        self.follow_question_times(cx);
        self.renew_menu(window);
        let chrome = self.chrome_text();
        let slim = (!self.hide_board_chrome && self.slim_footer()).then(|| {
            let zoom = self.scene.as_ref().map(|_| zoom_text(self.camera.zoom())).unwrap_or_default();
            self.footer_row((label, status_color), window_width, zoom, cx)
        });
        let status = (!self.hide_board_chrome && slim.is_none()).then(|| {
            let compact = self.compact_footer(window_width);
            let (badge, status) = footer_text(label, details, compact && self.live.is_some());
            let status = if self.live.is_none() {
                format!("{}   ·   {status}", short_line(self.board_title())).into()
            } else {
                status
            };
            let status = div()
                .truncate()
                .text_size(chrome.px(13.))
                .text_color(rgb(status_color))
                .child(status);
            let tabs = self.live.is_some().then(|| {
                div().flex().items_center().gap_2().child(self.tab_strip(compact, window_width, cx))
            });
            let host = (tabs.is_some() && self.connection.enabled).then(|| {
                self.host_pill(cx).when(compact, |pill| pill.max_w(chrome.px(96.)))
            });
            let asks = self.open_asks().len();
            let waiting = self.work.needs;
            let needs = (waiting > 0 || self.work.open || !compact).then(|| {
                div()
                    .flex_none()
                    .text_size(chrome.px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(if waiting > 0 { ACCENT } else { MUTED }))
                    .cursor_pointer()
                    .child(if compact { format!("Needs you ({waiting})") } else { format!("Needs you ({waiting})   ·   H") })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|viewer, event: &MouseDownEvent, _, cx| {
                            if event.click_count == 1 {
                                viewer.toggle_work(cx);
                            }
                        }),
                    )
            });
            match tabs {
                Some(tabs) if compact => {
                    let top = tabs.children(host);
                    let row = div().flex().gap_2().items_center()
                        .children(badge.map(|badge| div().flex_none().text_size(chrome.px(13.)).text_color(rgb(status_color)).child(badge)))
                        .child(status.flex_1().min_w_0()).children(needs);
                    (Some(top), row, asks)
                }
                tabs => {
                    let status = match tabs {
                        Some(tabs) => tabs.child(status.flex_1().min_w_0()).children(host),
                        None => status,
                    };
                    let status = match needs {
                        Some(needs) => div().flex().gap_3().child(status.flex_1().min_w_0()).child(needs),
                        None => status,
                    };
                    (None, status, asks)
                }
            }
        });
        let native_arrange = if cfg!(target_os = "macos") { self.arrange_count() } else { 0 };
        let root = div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .font_family(settings::ui_font())
            .text_color(rgb(INK))
            .track_focus(&self.keyboard)
            .on_action(cx.listener(Self::menu_invoke))
            .on_drag_move::<gpui::ExternalPaths>(cx.listener(Self::browser_file_motion))
            .on_file_drop_exit(cx.listener(|viewer, _, _, _| viewer.end_browser_file_drag()))
            .on_drop(cx.listener(Self::drop_files))
            .when(native_arrange >= 2, |root| root.on_action(cx.listener(
                |viewer, command: &app_menu::InvokeAlign, window, cx| {
                    viewer.menu_invoke(&app_menu::Invoke(command.0), window, cx);
                },
            )))
            .when(native_arrange >= 3, |root| root.on_action(cx.listener(
                |viewer, command: &app_menu::InvokeDistribute, window, cx| {
                    viewer.menu_invoke(&app_menu::Invoke(command.0), window, cx);
                },
            )))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(|viewer, event: &gpui::ModifiersChangedEvent, _, cx| {
                viewer.settle_keys(cx);
                viewer.point_keys(event.modifiers, cx);
                if !event.modifiers.secondary(cx) || !event.modifiers.alt {
                    viewer.end_wheel_zoom();
                }
            }))
            .capture_any_mouse_down(cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                viewer.exit_mod_keys(cx);
                viewer.agent_calls.acted();
                if viewer.point_press(event, window, cx) || viewer.press_again(event, window, cx) {
                    return cx.stop_propagation();
                }
                viewer.glide = None;
                viewer.turn_to_panel(event, window);
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &gpui::MouseDownEvent, window, cx| {
                let overlay_click = std::mem::take(&mut viewer.overlay_click);
                viewer.dismiss_browser_address(window, cx);
                if viewer.dialogs().into_iter().any(|open| open)
                    || (overlay_click && event.click_count > 1)
                {
                    return;
                }
                viewer.keyboard.focus(window, cx);
                let released = viewer.release_composer();
                let position = xy(event.position);
                if !viewer.viewport(window).contains(position) {
                    if released | viewer.terminals.blur() | viewer.browsers.blur() {
                        cx.notify();
                    }
                    return;
                }
                viewer.press_board(event, position, window, cx);
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release_drag))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release_drag))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::press_terminal_button))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::press_terminal_button))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::release_terminal_button))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::release_terminal_button))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::release_terminal_button))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::release_terminal_button))
            .on_mouse_move(cx.listener(Self::move_drag))
            .on_pinch(cx.listener(|viewer, event: &gpui::PinchEvent, window, cx| {
                let anchor = xy(event.position);
                if event.delta != 0. && event.phase != gpui::TouchPhase::Cancelled
                    && viewer.viewport(window).contains(anchor)
                    && !viewer.dialogs().into_iter().any(|open| open)
                    && !viewer.drag.as_ref().is_some_and(Drag::canvas)
                {
                    viewer.attention.focus_tile = None;
                    viewer.zoom_by(1. + f64::from(event.delta), anchor, window, cx);
                }
            }))
            .on_scroll(cx.listener(|viewer, event: &gpui::ScrollEvent, window, cx| {
                if !viewer.over_panel(xy(event.position), window) {
                    viewer.scroll_board(event, false, window, cx);
                }
            }))
            .children(self.begin_mod_buttons(window, cx))
            .child(board)
            .children(slim)
            .children(status.map(|(tabs, status, asks)| {
                div()
                    .flex_none()
                    .h(pixels(footer_height))
                    .bg(rgb(PANEL))
                    .border_t_1()
                    .border_color(rgb(HAIRLINE))
                    .px_3()
                    .pt_1()
                    .children(tabs)
                    .child(
                        div().flex().items_center().gap_3()
                            .child(status.flex_1().min_w_0())
                            .children(self.update_item(cx))
                            .children((!self.compact_footer(window_width) && self.edit_scene().is_some()).then(|| {
                                div().flex_none().px_1().rounded(px(4.)).text_size(chrome.px(11.))
                                    .text_color(rgb(if self.tool == Tool::Move { ACCENT } else { MUTED }))
                                    .hover(|label| label.bg(rgb(HIGHLIGHT))).cursor_pointer().child("Move")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        if event.click_count == 1 {
                                            let action = if viewer.tool == Tool::Move { Action::Select } else { Action::Move };
                                            viewer.menu_invoke(&app_menu::Invoke(action), window, cx);
                                        }
                                    }))
                            }))
                            .child(
                                div().flex_none().px_1().rounded(px(4.)).text_size(chrome.px(11.))
                                    .text_color(rgb(if self.expanded_zoom() { ACCENT } else { MUTED }))
                                    .hover(|label| label.bg(rgb(HIGHLIGHT)))
                                    .cursor_pointer().child("Zoom >100%")
                                    .on_mouse_down(MouseButton::Left, cx.listener(|viewer, event: &MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        if event.click_count == 1 {
                                            viewer.menu_invoke(&app_menu::Invoke(Action::AllowExpandedZoom), window, cx);
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div().flex().items_center().gap_2().text_size(chrome.px(11.))
                            .children(self.menu_strip(window_width, cx))
                            .child(div().min_w_0().truncate().text_color(rgb(MUTED))
                                .children(self.footer_notice()
                                    .or_else(|| drawer_hint(self.drawer, asks > 0, self.answer_mode()).map(SharedString::from))
                                    .or_else(|| edit_hint(None, self.tool)))),
                    )
            }))
            .children((self.hide_board_chrome && status_color == STALE).then(|| {
                div().absolute().left(px(12.)).top(px(12.)).px_2().py_1().rounded(px(4.))
                    .bg(rgb(PANEL)).text_size(chrome.px(12.)).text_color(rgb(STALE)).child(label)
            }))
            // In place before the text that the next key may begin.
            .children((self.edits.texts.open.is_some() || self.edits.texts.fresh.is_some() || self.tool == Tool::Shape(ShapeTool::Text))
                .then(|| input_handler(cx)))
            .children(self.terminal_input(cx))
            .children(self.browser_input(window, cx))
            .children((!top_prompt).then(|| self.prompt_and_tile_bars(below, beside, viewport, cx)).flatten())
            .children(self.lit_bar(cx))
            .children(self.drawing_overlay(viewport, cx))
            .children(self.mod_overlays(mods, cx))
            .children(top_prompt.then(|| self.prompt_and_tile_bars(below, beside, viewport, cx)).flatten())
            .children(self.way_back(viewport, below, cx).map(|pill| pill.child(self.cover_mod_buttons())))
            .children(self.tile_preview(window).map(|tip| tip.child(self.cover_mod_buttons())))
            .children(self.mod_key_ring())
            .children(self.inspector.as_ref().map(|inspector| inspector.render(self.selection.len(), self.can_answer(), f32::from(window.viewport_size().width), chrome, cx)))
            .children(self.find.as_ref().zip(self.scene.as_ref()).map(|(find, scene)| find.render(scene, chrome, cx)))
            .children(self.switcher.as_ref().map(|switcher| switcher.render(self, cx)))
            .children(self.lifecycle.render(self.connection.local(), chrome, cx))
            .children(self.connection.sheet.as_ref().map(|sheet| sheet.render(chrome, cx)))
            .children(self.browser_chrome_overlay(cx))
            .children(self.shortcuts.is_open().then(|| self.shortcuts.render(chrome, cx)))
            .children(self.settings_window.as_ref().map(|settings| settings.render(self, cx)))
            .children(self.browsers.dialog().filter(|dialog| !dialog.in_tile()).map(|dialog| dialog.render(chrome, cx)))
            .children(self.browser_select(window, cx))
            .children(self.confirmation.as_ref().map(|asked| asked.sheet(chrome, cx)))
            .children(self.menu_layer(window, cx));
        #[cfg(target_os = "linux")]
        let root = root.child(Self::follow_clicks(cx));
        root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use easl_desktop::BoardSnapshot;
    use serde_json::json;

    /// The board with the work panel closed, or open at 300 px.
    fn canvas(width: f64, height: f64, panel: bool, footer: f64) -> Frame {
        super::canvas(width, height, if panel { width.min(300.) } else { 0. }, Side::Right, footer)
    }

    #[test]
    fn author_width_uses_room_left_by_short_titles_and_reserves_a_share_for_long_titles() {
        let space = px(300.);
        assert_eq!(author_width(px(400.), px(10.), space), px(282.));
        assert_eq!(author_width(px(400.), px(350.), space), px(105.));
        assert_eq!(author_width(px(70.), px(350.), space), px(70.));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clear_attention_shows_the_upgrade_notice_and_keeps_the_refused_marker() {
        use std::time::Duration;

        let (finished, result) = smol::channel::bounded(1);
        gpui_platform::headless().run(move |cx| {
            let board = "brd_seen";
            let snapshot = json!({"id": "easl-viewer-board", "ok": true, "result": {
                "board": board, "root": "/fixture", "revision": 1, "opening": "open_seen",
                "objects": [{"id": "obj_marked", "type": "note", "rev": 1, "z": 0,
                    "frame": {"x": 0, "y": 0, "w": 300, "h": 200}, "props": {}}],
                "attention": [{"id": "obj_marked", "raisedAt": "first"}]
            }}).to_string();
            let script = r#"for reply do IFS= read -r request || exit; printf "%s\n" "$reply"; done
                IFS= read -r request"#;
            let command = easl_desktop::Relay::remote_command(script, &[
                r#"{"id":"easl-viewer-events","ok":true,"result":{}}"#,
                &snapshot,
                r#"{"id":"easl-viewer-seen","ok":false,"error":{"code":"invalid_params","message":"unknown params board, opening; view.seen takes id (required), rev, marker"}}"#,
            ]);
            let relay = easl_desktop::Relay::command(&command).unwrap();
            let mut live = Follower::new(Link::Relay(relay));
            let (updates, host, _, worker) = live.connect(BoardTarget::Explicit(board.into()));
            let worker = smol::spawn(worker);
            let handle = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(Launch { source: Source::Reply(Default::default()), board: Some(board.into()), no_recent: true }, window, cx)
            }).unwrap();
            cx.spawn(async move |cx| {
                let observed = smol::future::or(async {
                    let Ok(BoardUpdate::Sample(scene)) = updates.recv().await else { return None };
                    handle.update(cx, |viewer, window, cx| {
                        viewer.updates = None;
                        viewer.install(scene, viewer.viewport(window));
                        viewer.availability = Availability::Live;
                        viewer.host = Some(host);
                        viewer.menu_invoke(&app_menu::Invoke(Action::ClearAttention), window, cx);
                    }).unwrap();

                    loop {
                        let shown = handle.update(cx, |viewer, _, _| {
                            let notice = viewer.edits.notice.as_ref()?;
                            let hint = edit_hint(Some(notice), viewer.tool)?;
                            let retained = viewer.scene.as_ref().and_then(|scene| scene.marker("obj_marked"))
                                .is_some_and(|marker| marker.raised_at == "first");
                            Some((hint, retained))
                        }).unwrap();
                        if shown.is_some() {
                            return shown;
                        }
                        smol::Timer::after(Duration::from_millis(5)).await;
                    }
                }, async {
                    smol::Timer::after(Duration::from_secs(3)).await;
                    None
                }).await;
                drop(updates);
                worker.await;
                finished.try_send(observed).unwrap();
                cx.update(|cx| cx.quit());
            }).detach();
        });
        let (hint, retained) = result.try_recv().unwrap().expect("no Clear Attention Markers notice");
        assert!(hint.contains("Update easld"), "{hint}");
        assert!(retained, "a refused marker disappeared");
    }

    #[cfg(target_os = "linux")]
    fn with_composer_keyboard(
        test: impl FnOnce(&mut Viewer, &mut Window, &mut Context<Viewer>) + 'static,
    ) {
        gpui_platform::headless().run(move |cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_ask".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            window.update(cx, move |viewer, window, cx| {
                let snapshot = json!({
                    "board":"brd_ask", "root":"/fixture", "revision":1,
                    "objects":[
                        {"id":"obj_ask", "type":"question", "rev":1, "z":0,
                            "frame":{"x":0,"y":0,"w":320,"h":180},
                            "props":{"status":"open","question":"What now?",
                                "options":[{"id":"now","label":"Now"},{"id":"later","label":"Later"}]}},
                        {"id":"obj_terminal", "type":"terminal", "rev":1, "z":1,
                            "frame":{"x":360,"y":0,"w":320,"h":180}, "props":{}}
                    ]
                });
                let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
                viewer.install(scene, viewer.viewport(window));
                let (answers, _requests) = easl_desktop::answer_channel();
                viewer.answers = Some(answers);
                viewer.availability = Availability::Live;
                viewer.set_drawer(true);
                test(viewer, window, cx);
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[cfg(target_os = "linux")]
    pub(super) fn press_viewer_key(
        viewer: &mut Viewer,
        window: &mut Window,
        cx: &mut Context<Viewer>,
        key: &'static str,
    ) {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        viewer.key_down(
            &gpui::KeyDownEvent {
                native_key_code: None,
                keystroke: keystroke.clone(),
                is_held: false,
                prefer_character_input: false,
            },
            window,
            cx,
        );
        viewer.key_up(&gpui::KeyUpEvent { keystroke, native_key_code: None }, window, cx);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn confirmation_keys_cancel_safely_or_send_one_yes() {
        with_composer_keyboard(|viewer, window, cx| {
            for (keys, confirmed) in [
                (&["escape"][..], false),
                (&["enter"][..], false),
                (&["tab", "enter"][..], true),
                (&["shift-tab", "space"][..], true),
                (&["left", "right", "enter"][..], false),
                (&["right", "escape"][..], false),
                (&["backspace", "enter"][..], false),
                (&["ctrl-backspace"][..], true),
            ] {
                let answer = viewer.ask_first("Close?", "It ends.", "Close", window, cx);
                let before = viewer.camera.offset;
                press_viewer_key(viewer, window, cx, "home");
                press_viewer_key(viewer, window, cx, "ctrl-alt-=");
                assert_eq!(viewer.camera.offset, before);
                assert_eq!(viewer.chrome_text(), ChromeTextSize::default());
                assert!(!answer.is_closed());
                for key in keys {
                    press_viewer_key(viewer, window, cx, key);
                }
                assert_eq!(answer.try_recv().is_ok(), confirmed, "{keys:?}");
                assert!(answer.is_closed());
                assert!(viewer.confirmation.is_none());
            }
        });
    }

    #[cfg(target_os = "linux")]
    fn visit_ask(viewer: &mut Viewer, id: &str, window: &mut Window, cx: &mut Context<Viewer>) {
        let scene = viewer.scene.as_ref().unwrap();
        let (item, camera) = viewer.attention_destination(scene, id, viewer.camera, window).unwrap();
        viewer.visit_needs_you(item, camera, viewer.attention_origin(), None, window, cx);
    }

    #[cfg(target_os = "linux")]
    fn tour_asks() -> serde_json::Value {
        let ask = |id, x| json!({
            "id": id, "type": "question", "rev": 1, "z": 0,
            "frame": {"x": x, "y": 80, "w": 180, "h": 100},
            "props": {"question": "What next?", "options": [
                {"id": "first", "label": "First"}, {"id": "second", "label": "Second"}
            ]}
        });
        json!([ask("obj_first", 100), ask("obj_second", 300)])
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn touring_an_already_visible_ask_records_the_drawer_cursor_change() {
        with_keyboard_board(tour_asks(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_first");
                viewer.set_drawer(true);
                viewer.focus_drawer(ask_index(viewer.open_asks(), Some("obj_second")));
                let scene = viewer.scene.as_ref().unwrap();
                viewer.camera = viewer.attention_destination(scene, "obj_first", viewer.camera, window).unwrap().1;
                let before = viewer.camera;
                visit_ask(viewer, "obj_first", window, cx);
                assert_eq!(viewer.camera.offset, before.offset);
                assert_eq!(viewer.camera.zoom(), before.zoom());
                assert_eq!(viewer.drawer_cursor.as_deref(), Some("obj_first"));
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert_eq!(viewer.selection.single(), Some("obj_first"));
                assert_eq!(viewer.drawer_cursor.as_deref(), Some("obj_second"));
                assert!(viewer.attention.focus_ask.is_none(), "a manual highlight does not own number keys");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_question_lands_beside_the_panel_that_opens_for_it() {
        with_keyboard_board(tour_asks(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let whole = viewer.viewport(window);
                // In full view until the panel covers it.
                viewer.camera.pan([whole.w - 330. - 100., 60.]);
                visit_ask(viewer, "obj_first", window, cx);
                let beside = viewer.viewport(window);
                assert!(beside.w < whole.w, "the panel opened");
                let shown = viewer.camera.screen_frame(Frame { x: 100., y: 80., w: 180., h: 100. });
                assert!(shown.x >= beside.x && shown.x + shown.w <= beside.x + beside.w, "{shown:?} in {beside:?}");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn back_to_a_toured_ask_picks_its_second_option_instead_of_zooming() {
        with_keyboard_board(tour_asks(), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let (answers, _requests) = easl_desktop::answer_channel();
                viewer.answers = Some(answers);
                visit_ask(viewer, "obj_first", window, cx);
                visit_ask(viewer, "obj_second", window, cx);
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert_eq!(viewer.selection.single(), Some("obj_first"));
                assert_eq!(viewer.drawer_cursor.as_deref(), Some("obj_first"));
                let zoom = viewer.camera.zoom();
                press_viewer_key(viewer, window, cx, "2");
                let ask = Viewer::open_ask(&viewer.scene, "obj_first").unwrap();
                assert_eq!(viewer.answering.draft(&ask.id).and_then(|draft| draft.picked(ask)), Some(1));
                assert_eq!(viewer.camera.zoom(), zoom);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn back_restores_the_highlighted_ask_without_selecting_it_on_the_canvas() {
        let object = |id, kind, x, props| json!({
            "id": id, "type": kind, "rev": 1, "z": 0,
            "frame": {"x": x, "y": 0, "w": 240, "h": 160}, "props": props
        });
        with_keyboard_board(json!([
            object("obj_first", "question", 0, json!({"question":"First?"})),
            object("obj_second", "question", 260, json!({"question":"Second?"})),
            object("obj_blocked", "terminal", 520, json!({"lifecycle":{"state":"blocked"}})),
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.set_drawer(true);
                let second = ask_index(viewer.open_asks(), Some("obj_second")).unwrap();
                assert_ne!(viewer.drawer_cursor.as_deref(), Some("obj_second"));
                viewer.focus_drawer(Some(second));
                assert_eq!(viewer.selection.len(), 0);
                let origin = viewer.attention_origin();
                let scene = viewer.scene.as_ref().unwrap();
                let (item, camera) = viewer.attention_destination(scene, "obj_blocked", viewer.camera, window).unwrap();
                viewer.visit_needs_you(item, camera, origin, None, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_blocked"));
                assert!(!viewer.drawer);
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert_eq!(viewer.selection.len(), 0);
                assert!(viewer.drawer);
                assert_eq!(viewer.drawer_cursor.as_deref(), Some("obj_second"));
                press_viewer_key(viewer, window, cx, "ctrl-]");
                assert_eq!(viewer.selection.single(), Some("obj_blocked"));
                assert!(!viewer.drawer);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn active_tab_revalidation_restores_its_needs_you_without_a_new_sample() {
        with_keyboard_board(json!([
            {"id":"obj_blocked","type":"terminal","rev":1,"z":0,
             "frame":{"x":0,"y":0,"w":100,"h":100},"props":{"lifecycle":{"state":"blocked"}}}
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let scene = viewer.scene.take().unwrap();
                viewer.live = Some(Follower::new(Link::Socket("/fixture/attention.sock".into())));
                viewer.availability = viewer.install_board_sample(scene, window, cx);
                assert_eq!(viewer.board_tabs.active_attention()[0].id(), "obj_blocked");
                viewer.availability = Availability::Unavailable("conflict".into());
                viewer.sync_attention_tabs(window, cx);
                assert!(viewer.board_tabs.active_attention().is_empty());
                viewer.availability = viewer.revalidate_board();
                viewer.sync_attention_tabs(window, cx);
                assert_eq!(viewer.board_tabs.active_attention()[0].id(), "obj_blocked");
                press_viewer_key(viewer, window, cx, "ctrl-j");
                assert_eq!(viewer.selection.single(), Some("obj_blocked"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn walkthrough_keeps_a_pan_and_then_steps_out_of_a_typing_terminal() {
        with_keyboard_board(json!([
            {"id": "obj_term", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 300, "y": 100, "w": 320, "h": 180}, "props": {}},
            {"id": "obj_note", "type": "note", "rev": 1, "z": 1,
             "frame": {"x": -900, "y": 100, "w": 320, "h": 180}, "props": {}},
            {"id": "obj_step", "type": "arrow", "rev": 1, "z": 2,
             "frame": {"x": -600, "y": 100, "w": 900, "h": 100},
             "props": {"from": {"object": "obj_term"}, "to": {"object": "obj_note"},
                       "relation": "next_step"}}
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_term");
                viewer.terminals.focus("obj_term".into());
                viewer.drag = Some(Drag::Pan([16., 16.]));
                press_viewer_key(viewer, window, cx, "ctrl-alt-right");
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(viewer.terminals.typing(), Some("obj_term"));
                assert!(matches!(viewer.drag, Some(Drag::Pan([16., 16.]))));

                viewer.drag = None;
                press_viewer_key(viewer, window, cx, "ctrl-alt-right");
                assert_eq!(viewer.selection.single(), Some("obj_note"));
                assert_eq!(viewer.terminals.typing(), None);
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert_eq!(viewer.selection.single(), Some("obj_term"));
                assert_eq!(viewer.terminals.typing(), None);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unavailable_step_geometry_preserves_the_geometric_return() {
        let tile = |id, x, y| json!({
            "id": id, "type": "note", "rev": 1, "z": 0,
            "frame": {"x": x, "y": y, "w": 100, "h": 100}, "props": {}
        });
        with_keyboard_board(json!([
            tile("obj_a", 0, 0), tile("obj_b", 100, 110), tile("obj_c", 50, 200)
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let invoke = |viewer: &mut Viewer, window: &mut Window, cx: &mut Context<Viewer>, action| {
                    viewer.menu_invoke(&app_menu::Invoke(action), window, cx);
                };
                viewer.selection.select("obj_a");
                invoke(viewer, window, cx, Action::StepDown);
                assert_eq!(viewer.selection.single(), Some("obj_c"));

                viewer.composer.commit_text(None, "Draft");
                viewer.composer.dock_height = Some(viewer.viewport(window).h);
                invoke(viewer, window, cx, Action::StepUp);
                assert_eq!(viewer.selection.single(), Some("obj_c"));
                viewer.composer.dock_height = Some(0.);
                invoke(viewer, window, cx, Action::StepUp);
                assert_eq!(viewer.selection.single(), Some("obj_a"));

                let scene = viewer.scene.as_ref().unwrap();
                let mut gesture = Gesture::new(scene, scene.object("obj_c").unwrap(), [50., 200.], 1., None);
                gesture.motion([500., 200.]);
                viewer.edits.frame(1, gesture).unwrap();
                let before = viewer.camera.offset;
                invoke(viewer, window, cx, Action::StepDown);
                assert_eq!(viewer.selection.single(), Some("obj_a"));
                assert_eq!(viewer.camera.offset, before);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn switcher_shortcuts_open_while_browsing_but_keep_answer_drafts() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            let mut live = Follower::new(Link::Socket("/fixture/host.sock".into()));
            let (_updates, host, _answers, _worker) = live.connect(viewer.target.clone());
            viewer.live = Some(live);
            viewer.host = Some(host);
            let keys = ["b", "ctrl-shift-o"];

            for key in keys {
                assert!(matches!(viewer.answering.keys(), Keys::Browse));
                press_viewer_key(viewer, window, cx, key);
                assert!(viewer.switcher.is_some(), "{key} did not open while browsing");
                press_viewer_key(viewer, window, cx, "escape");
            }
            viewer.set_drawer(true);
            viewer.click_option("obj_ask", "now");
            for (typing, text) in [(false, ""), (true, "keep my draft")] {
                if typing {
                    viewer.click_note("obj_ask");
                    viewer.replace_text_in_range(None, text, window, cx);
                }
                for key in keys {
                    press_viewer_key(viewer, window, cx, key);
                    assert!(viewer.switcher.is_none(), "{key} opened while typing={typing}");
                    assert!(viewer.drawer, "{key} closed the drawer");
                    assert!(viewer.answering.composing("obj_ask"));
                    assert_eq!(viewer.answering.typing("obj_ask"), typing);
                    let draft = viewer.answering.draft("obj_ask").unwrap();
                    assert_eq!(draft.picked(&viewer.open_asks()[0]), Some(0));
                    assert_eq!(draft.note.input().text(), text);
                }
            }
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn navigate_back_waits_until_an_answer_releases_the_keys() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            viewer.selection.select("obj_terminal");
            viewer.camera.pan([4000., 0.]);
            let original = viewer.camera;
            let target = viewer.scene.as_ref().unwrap().object("obj_ask").unwrap().frame;
            viewer.show_link_target("obj_ask", target, window);
            let linked = viewer.camera;
            assert!(viewer.navigation.can_step(nav_history::Step::Back));

            viewer.click_option("obj_ask", "later");
            viewer.click_note("obj_ask");
            viewer.replace_text_in_range(None, "keep my draft", window, cx);
            for typing in [true, false] {
                if !typing {
                    press_viewer_key(viewer, window, cx, "escape");
                }
                assert_eq!(viewer.answering.typing("obj_ask"), typing);
                press_viewer_key(viewer, window, cx, "ctrl-[");
                assert!(viewer.answering.composing("obj_ask"));
                assert_eq!(viewer.answering.typing("obj_ask"), typing);
                let draft = viewer.answering.draft("obj_ask").unwrap();
                assert_eq!(draft.picked(&viewer.open_asks()[0]), Some(1));
                assert_eq!(draft.note.input().text(), "keep my draft");
                assert_eq!(viewer.selection.single(), Some("obj_ask"));
                assert_eq!(viewer.camera.offset, linked.offset);
                assert_eq!(viewer.camera.zoom(), linked.zoom());
            }

            viewer.set_drawer(false);
            assert!(matches!(viewer.answering.keys(), Keys::Browse));
            viewer.key_down(&gpui::KeyDownEvent {
                native_key_code: None,
                keystroke: gpui::Keystroke::parse("ctrl-[").unwrap(),
                is_held: true,
                prefer_character_input: false,
            }, window, cx);
            assert_eq!(viewer.selection.single(), Some("obj_ask"));
            assert_eq!(viewer.camera.offset, linked.offset);

            press_viewer_key(viewer, window, cx, "ctrl-[");
            assert_eq!(viewer.selection.single(), Some("obj_terminal"));
            assert_eq!(viewer.camera.offset, original.offset);
            assert_eq!(viewer.camera.zoom(), original.zoom());
            assert!(!viewer.navigation.can_step(nav_history::Step::Back));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_ask_reclaims_text_from_the_composer_on_click_or_escape() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            viewer.click_note("obj_ask");
            viewer.replace_text_in_range(None, "ask", window, cx);

            press_viewer_key(viewer, window, cx, "ctrl-i");
            viewer.replace_text_in_range(None, "prompt", window, cx);
            press_viewer_key(viewer, window, cx, "escape");
            viewer.replace_text_in_range(None, " again", window, cx);
            assert_eq!(viewer.answering.typing_note().unwrap().text(), "ask again");

            press_viewer_key(viewer, window, cx, "ctrl-i");
            viewer.click_note("obj_ask");
            viewer.replace_text_in_range(None, " now", window, cx);
            assert_eq!(viewer.answering.typing_note().unwrap().text(), "ask again now");
            assert_eq!(viewer.composer.text(), "prompt");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_an_ask_option_takes_digits_and_enter_from_the_composer() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            press_viewer_key(viewer, window, cx, "ctrl-i");
            viewer.replace_text_in_range(None, "prompt", window, cx);

            viewer.click_option("obj_ask", "now");
            assert!(!viewer.composer.focused());
            press_viewer_key(viewer, window, cx, "2");
            let ask = &viewer.open_asks()[0];
            assert_eq!(viewer.answering.answer(ask).unwrap().option.as_deref(), Some("later"));
            press_viewer_key(viewer, window, cx, "enter");
            assert!(matches!(
                &viewer.answering.draft("obj_ask").unwrap().phase,
                crate::answering::Phase::Sending
            ));
            assert_eq!(viewer.composer.text(), "prompt");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn escaping_the_composer_returns_digits_to_the_ask_chooser() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            viewer.click_option("obj_ask", "later");
            press_viewer_key(viewer, window, cx, "ctrl-i");
            viewer.replace_text_in_range(None, "prompt", window, cx);
            assert!(viewer.composer.focused());
            press_viewer_key(viewer, window, cx, "escape");

            let ask = &viewer.open_asks()[0];
            assert_eq!(viewer.answering.answer(ask).unwrap().option.as_deref(), Some("later"));
            press_viewer_key(viewer, window, cx, "1");
            let ask = &viewer.open_asks()[0];
            assert_eq!(viewer.answering.answer(ask).unwrap().option.as_deref(), Some("now"));
            assert_eq!(viewer.composer.text(), "prompt");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_inspector_blocks_opening_and_sending_with_the_composer() {
        use gpui::EntityInputHandler as _;

        with_composer_keyboard(|viewer, window, cx| {
            viewer.inspect("obj_ask");
            press_viewer_key(viewer, window, cx, "ctrl-i");
            assert!(viewer.inspector.is_some());
            assert!(!viewer.composer.focused());
            press_viewer_key(viewer, window, cx, "escape");

            press_viewer_key(viewer, window, cx, "ctrl-i");
            viewer.replace_text_in_range(None, "prompt", window, cx);
            assert_eq!(viewer.composer.targets(), ["obj_terminal"]);
            viewer.inspect("obj_ask");
            press_viewer_key(viewer, window, cx, "ctrl-enter");
            viewer.replace_text_in_range(None, "hidden text", window, cx);
            assert!(viewer.composer.notice().is_none());
            assert_eq!(viewer.composer.text(), "prompt");

            press_viewer_key(viewer, window, cx, "escape");
            assert!(viewer.inspector.is_none());
            assert!(viewer.composer.focused());
        });
    }

    #[cfg(target_os = "linux")]
    pub(super) fn keyboard_scene(board: &str, opening: Option<&str>, objects: serde_json::Value) -> Scene {
        Scene::from_snapshot(serde_json::from_str(&json!({
            "board": board, "root": "/fixture", "revision": 1,
            "opening": opening, "objects": objects,
        }).to_string()).unwrap())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn with_keyboard_board(
        objects: serde_json::Value,
        test: impl FnOnce(&mut App, gpui::WindowHandle<Viewer>) + 'static,
    ) {
        let app = if std::env::var_os("EASL_TEST_SCROLL_X11").is_some() {
            gpui_platform::application()
        } else {
            gpui_platform::headless()
        };
        app.run(move |cx| {
            let handle = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(Launch {
                    source: Source::Reply(Default::default()),
                    board: Some("brd_keyboard".into()),
                    no_recent: true,
                }, window, cx)
            }).unwrap();
            handle.update(cx, |viewer, window, _| {
                viewer.updates = None;
                let scene = keyboard_scene("brd_keyboard", Some("open_keyboard"), objects);
                viewer.install(scene, viewer.viewport(window));
                viewer.availability = Availability::Live;
                viewer.camera = Camera::default();
            }).unwrap();
            test(cx, handle);
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    /// Runs the test `name` with the tile bar on, in a process of its own: a whole process shares
    /// its settings. Returns whether this is that process.
    #[cfg(target_os = "linux")]
    pub(super) fn with_tile_bar(name: &str) -> bool {
        const CHILD: &str = "EASL_TEST_TILE_BAR";
        if std::env::var_os(CHILD).is_some() {
            settings::install(settings::with(vec![(&["tileBar"], Some(json!(true)))]).unwrap(), true);
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"]).env(CHILD, "1").output().unwrap();
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&output.stderr));
        false
    }

    /// The middle of the tile bar in the window.
    #[cfg(target_os = "linux")]
    pub(super) fn tile_bar_middle(viewer: &Viewer, window: &Window) -> gpui::Point<Pixels> {
        let view = viewer.viewport(window);
        gpui::point(pixels(view.x + view.w / 2.), pixels(view.y + view.h - viewer.composer_insets(None, view)[1] + 17.))
    }

    #[cfg(target_os = "linux")]
    pub(super) fn draw(cx: &mut App, handle: gpui::WindowHandle<Viewer>) {
        gpui::AnyWindowHandle::from(handle).update(cx, |_, window, cx| window.draw(cx).clear(cx)).unwrap();
    }

    #[cfg(target_os = "linux")]
    pub(super) fn dispatch(cx: &mut App, handle: gpui::WindowHandle<Viewer>, event: gpui::PlatformInput) {
        gpui::AnyWindowHandle::from(handle).update(cx, |_, window, cx| window.dispatch_event(event, cx)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lasso_empty_clicks_clear_selection_but_empty_slender_sweeps_do_not() {
        use gpui::{Modifiers, MouseMoveEvent, point};

        with_keyboard_board(json!([
            {"id":"obj_kept", "type":"note", "rev":1, "z":0,
             "frame":{"x":220, "y":100, "w":80, "h":80}, "props":{}},
            {"id":"obj_crossed", "type":"note", "rev":1, "z":1,
             "frame":{"x":120, "y":40, "w":80, "h":50}, "props":{}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.lasso_selection = Some(true);
                let position = |[x, y]: [f64; 2]| point(pixels(x), pixels(y));
                for (motions, end, shift, expected) in [
                    (&[][..], [24., 64.], false, None),
                    (&[[25., 64.], [25., 66.]][..], [24., 65.], false, None),
                    (&[][..], [30., 64.], false, None),
                    (&[][..], [30.0001, 64.], false, None),
                    (&[][..], [30.02, 64.], false, Some("obj_kept")),
                    (&[[25., 64.]][..], [25., 66.], true, Some("obj_kept")),
                    (&[[28., 64.]][..], [24., 64.], false, None),
                    (&[[25., 65.], [23., 65.], [23., 63.], [26., 63.]][..], [24., 64.], false, None),
                    (&[[31., 64.]][..], [24., 64.], false, Some("obj_kept")),
                    (&[[24., 63.], [110., 63.]][..], [240., 63.], false, Some("obj_crossed")),
                    (&[[24., 20.], [110., 20.]][..], [240., 20.], false, Some("obj_kept")),
                ] {
                    let start = if end[1] == 20. { [24., 20.] } else { [24., 64.] };
                    viewer.selection.select("obj_kept");
                    viewer.edits.stroke_notice = Some("Stroke not saved.".into());
                    let modifiers = Modifiers { shift, ..Modifiers::default() };
                    viewer.press_board(&MouseDownEvent {
                        button: MouseButton::Left, position: position(start),
                        modifiers, click_count: 1, first_mouse: false,
                    }, start, window, cx);
                    assert_eq!(viewer.edits.stroke_notice.as_deref(), Some("Stroke not saved."));
                    for &at in motions {
                        viewer.move_drag(&MouseMoveEvent {
                            position: position(at), modifiers, pressed_button: Some(MouseButton::Left),
                        }, window, cx);
                    }
                    viewer.release_drag(&MouseUpEvent {
                        button: MouseButton::Left, position: position(end), modifiers, click_count: 1,
                    }, window, cx);
                    assert_eq!(viewer.selection.single(), expected, "{motions:?} -> {end:?}, shift={shift}");
                    assert_eq!(viewer.edits.stroke_notice, None);
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_press_on_a_tile_takes_the_tile_whatever_the_host_does_and_a_title_control_acts_on_release() {
        use canvas_edit::{ContentZoom, TitleControl};
        use gpui::{Modifiers, MouseMoveEvent, point};

        with_keyboard_board(json!([
            {"id":"obj_tile", "type":"note", "rev":1, "z":0, "frame":{"x":100, "y":100, "w":200, "h":160}, "props":{"markdown":"a"}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let position = |[x, y]: [f64; 2]| point(pixels(x), pixels(y));
                let modifiers = Modifiers::default();
                let press = |viewer: &mut Viewer, at, window: &mut Window, cx: &mut Context<Viewer>| viewer.press_board(&MouseDownEvent {
                    button: MouseButton::Left, position: position(at), modifiers, click_count: 1, first_mouse: false,
                }, at, window, cx);
                let go = |viewer: &mut Viewer, at, window: &mut Window, cx: &mut Context<Viewer>| viewer.move_drag(&MouseMoveEvent {
                    position: position(at), modifiers, pressed_button: Some(MouseButton::Left),
                }, window, cx);
                let release = |viewer: &mut Viewer, at, window: &mut Window, cx: &mut Context<Viewer>| viewer.release_drag(&MouseUpEvent {
                    button: MouseButton::Left, position: position(at), modifiers, click_count: 1,
                }, window, cx);
                let shows = |viewer: &Viewer| {
                    let tile = viewer.scene.as_ref().unwrap().object("obj_tile").unwrap();
                    viewer.edits.preview_with(viewer.drag.as_ref()).map_or(tile.frame, |moves| moves.shown(tile, tile.frame)).x
                };
                let camera = viewer.camera.offset;
                for (tool, x) in [(Tool::Select, 100.), (Tool::Move, 150.)] {
                    // The host still does something else.
                    let _ = viewer.edits.author(1, easl_desktop::EditAction::Delete { id: "obj_gone".into() });
                    viewer.tool = tool;
                    press(viewer, [x + 20., 110.], window, cx);
                    go(viewer, [x + 60., 110.], window, cx);
                    go(viewer, [x + 70., 110.], window, cx);
                    assert_eq!(shows(viewer), x + 50., "{tool:?}");
                    release(viewer, [x + 70., 110.], window, cx);
                    assert_eq!((shows(viewer), viewer.camera.offset), (x + 50., camera), "{tool:?}");
                    viewer.edits.finish(Ok(easl_desktop::EditOutcome::Deleted));
                }

                viewer.tool = Tool::Select;
                let _ = viewer.edits.author(1, easl_desktop::EditAction::Delete { id: "obj_gone".into() });
                let control = |at: [f64; 2]| Some(Drag::Control(Pointer::new(at), "obj_tile".into(), TitleControl::Zoom(ContentZoom::In)));
                viewer.drag = control([240., 110.]);
                go(viewer, [242., 110.], window, cx);
                release(viewer, [242., 110.], window, cx);
                assert!(viewer.edits.zooming() && viewer.drag.is_none());
                viewer.edits.reset("Board closed");
                viewer.drag = control([240., 110.]);
                go(viewer, [270., 110.], window, cx);
                assert_eq!(shows(viewer), 130., "it takes the tile along");
                release(viewer, [270., 110.], window, cx);
                assert!(!viewer.edits.zooming());
                assert_eq!(shows(viewer), 130.);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn home_brings_all_of_the_board_back_into_view() {
        with_keyboard_board(json!([
            {"id":"obj_one", "type":"note", "rev":1, "z":0, "frame":{"x":0, "y":0, "w":300, "h":200}, "props":{}},
            {"id":"obj_two", "type":"note", "rev":1, "z":1, "frame":{"x":2400, "y":900, "w":300, "h":200}, "props":{}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.camera.pan([9000., 0.]);
                press_viewer_key(viewer, window, cx, "home");
                let viewport = viewer.viewport(window);
                for object in &viewer.scene.as_ref().unwrap().objects {
                    let Frame { x, y, w, h } = viewer.camera.screen_frame(object.frame);
                    assert!(viewport.contains([x, y]) && viewport.contains([x + w, y + h]), "{} is at {x}, {y}", object.id);
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_fitted_board_fits_changed_chrome_and_windows_until_the_user_moves_the_view() {
        with_keyboard_board(json!([
            {"id":"obj_note", "type":"note", "rev":1, "z":0, "frame":{"x":0, "y":0, "w":3000, "h":2000}, "props":{}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, _, _| {
                let resize = |viewer: &mut Viewer, w: f64| {
                    viewer.keep_board_fitted(Frame { x: 0., y: 0., w, h: 900. },
                        board_tabs::FitRoom { window: gpui::size(pixels(w), px(900.)), mod_docks: [false; 5] });
                    viewer.camera.zoom()
                };
                viewer.fit_board(Frame { x: 0., y: 0., w: 700., h: 900. });
                let narrow = resize(viewer, 700.);
                let wide = resize(viewer, 1400.);
                assert!(wide > 1.5 * narrow, "{narrow} -> {wide}");
                let frame = Frame { x: 0., y: 0., w: 1400., h: 600. };
                let window = gpui::size(px(1400.), px(900.));
                let wide_at = viewer.camera.offset;
                viewer.hide_board_chrome = true;
                viewer.keep_board_fitted(frame, board_tabs::FitRoom { window, mod_docks: [false; 5] });
                assert_eq!((viewer.camera.zoom(), viewer.camera.offset), (wide, wide_at), "ordinary chrome moved the board");
                viewer.hide_board_chrome = false;
                // A mod dock takes space without resizing the window.
                viewer.keep_board_fitted(frame, board_tabs::FitRoom { window, mod_docks: [false, true, false, false, false] });
                let above_dock = viewer.camera.zoom();
                assert!(above_dock < wide);
                viewer.camera.pan([8., 0.]);
                let panned = viewer.camera.offset;
                assert_eq!(resize(viewer, 700.), above_dock, "the user's own view changed");
                assert_eq!(viewer.camera.offset, panned);
                // The window gets its size after the board came and before it is drawn.
                viewer.fit_board(Frame { x: 0., y: 0., w: 700., h: 900. });
                assert_eq!(resize(viewer, 1400.), wide);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn selecting_a_note_or_shape_clears_only_the_stroke_failure_present_at_press() {
        with_keyboard_board(json!([
            {"id":"obj_note", "type":"note", "rev":1, "z":0,
             "frame":{"x":40, "y":45, "w":100, "h":80}, "props":{}},
            {"id":"obj_rect", "type":"shape", "rev":1, "z":1,
             "frame":{"x":180, "y":45, "w":100, "h":80}, "props":{"kind":"rect"}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                for (id, at) in [("obj_note", [90., 55.]), ("obj_rect", [181., 85.])] {
                    viewer.edits.warn_stroke("Stroke not saved.");
                    let position = gpui::point(pixels(at[0]), pixels(at[1]));
                    let button = MouseButton::Left;
                    let modifiers = gpui::Modifiers::default();
                    viewer.press_board(&MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false },
                                       at, window, cx);
                    assert_eq!(viewer.selection.single(), Some(id));
                    assert_eq!(viewer.edits.stroke_notice, None);
                    viewer.edits.warn_stroke("Stroke not saved.");
                    viewer.release_drag(&MouseUpEvent { button, position, modifiers, click_count: 1 }, window, cx);
                    assert_eq!(viewer.edits.stroke_notice.as_deref(), Some("Stroke not saved."));
                }

                viewer.selection.replace(["obj_note", "obj_rect"].into_iter());
                let at = [90., 55.];
                let position = gpui::point(pixels(at[0]), pixels(at[1]));
                let button = MouseButton::Left;
                let modifiers = gpui::Modifiers::default();
                viewer.edits.queue_ink(Freehand::new(at).stroke(viewer.camera, DrawingStyle::default()));
                viewer.edits.next_queued_edit(viewer.scene.as_ref().unwrap()).unwrap();
                viewer.press_board(&MouseDownEvent { button, position, modifiers, click_count: 1, first_mouse: false },
                                   at, window, cx);
                assert!(matches!(viewer.drag, Some(Drag::Object(_))), "a drag does not wait for the stroke");
                viewer.edits.finish(Err(TransportError::Unsent));
                viewer.release_drag(&MouseUpEvent { button, position, modifiers, click_count: 1 }, window, cx);
                assert_eq!(viewer.selection.single(), Some("obj_note"));
                assert_eq!(viewer.edits.stroke_notice.as_deref(), Some("Stroke not saved."));
            }).unwrap();
        });
    }

    #[test]
    fn compact_footer_keeps_live_whole_but_uses_one_truncating_status_for_retry_labels() {
        for (availability, label) in [
            (Availability::Unavailable("refused".into()), "Board unavailable · R: Retry"),
            (Availability::Disconnected("offline".into()), "Disconnected · R: Retry"),
        ] {
            let (badge, text) = footer_text(availability.badge(None).0, String::new(), true);
            assert_eq!(badge, None);
            assert_eq!(text.as_ref(), label);
        }
        for label in ["Stale: board unavailable · R: Retry", "Reconnecting… · R: Retry now"] {
            let (badge, text) = footer_text(label, "Rev 2".into(), true);
            assert_eq!(badge, None);
            assert_eq!(text.as_ref(), format!("{label}   ·   Rev 2"));
        }
        let board = |opening| Scene::from_snapshot(serde_json::from_value(json!({
            "board": "brd_1", "root": "/", "revision": 2, "opening": opening, "objects": [],
        })).unwrap());
        assert_eq!(Availability::Live.badge(Some(&board(Some("o1")))).0, "Live");
        assert_eq!(Availability::Live.badge(Some(&board(None))).0, READ_ONLY, "an easld from before edits names no opening");
        let (badge, text) = footer_text(Availability::Live.badge(None).0, "Rev 2".into(), true);
        assert_eq!(badge, Some("Live"));
        assert_eq!(text.as_ref(), "Rev 2");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parking_a_closed_tab_expires_an_old_stroke_error_without_hiding_a_new_drop() {
        with_keyboard_board(json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, _| {
                viewer.edits.stroke_notice = Some("Stroke not saved.".into());
                viewer.park_board();
                assert_eq!(viewer.edits.stroke_notice, None);

                viewer.install(keyboard_scene("brd_second", Some("open_second"), json!([])), viewer.viewport(window));
                for x in [10., 40.] {
                    viewer.edits.queue_ink(Freehand::new([x, 25.]).stroke(viewer.camera, DrawingStyle::default()));
                }
                viewer.edits.next_queued_edit(viewer.scene.as_ref().unwrap()).unwrap();
                viewer.park_board();
                assert_eq!(viewer.edits.stroke_notice.as_deref(), Some("Queued strokes not saved."));
                viewer.park_board();
                assert_eq!(viewer.edits.stroke_notice.as_deref(), Some("Queued strokes not saved."));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn select_all_respects_direct_members_and_escape_priority() {
        let object = |id, kind, x, props| json!({
            "id": id, "type": kind, "rev": 1, "z": 0,
            "frame": {"x": x, "y": 40, "w": 200, "h": 160}, "props": props,
        });
        let objects = json!([
            object("obj_outer", "group", 0, json!({"members": ["obj_inner", "obj_note"]})),
            object("obj_inner", "group", 240, json!({"members": ["obj_terminal"]})),
            object("obj_note", "note", 40, json!({})),
            object("obj_terminal", "terminal", 300, json!({})),
            object("obj_outside", "note", 700, json!({})),
        ]);
        with_keyboard_board(objects, |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_terminal");
                viewer.terminals.focus("obj_terminal".into());
                press_viewer_key(viewer, window, cx, "ctrl-a");
                assert_eq!(viewer.selection.single(), Some("obj_terminal"));
                assert_eq!(viewer.terminals.typing(), Some("obj_terminal"));
                viewer.leave_tile(window, cx);
                press_viewer_key(viewer, window, cx, "ctrl-a");
                assert_eq!(viewer.selection.len(), 3);
                assert!(viewer.selection.contains("obj_outside"));

                viewer.selection.select("obj_outer");
                viewer.menu_invoke(&app_menu::Invoke(Action::EnterGroup), window, cx);
                press_viewer_key(viewer, window, cx, "ctrl-a");
                assert_eq!(viewer.selection.single(), Some("obj_note"));
                press_viewer_key(viewer, window, cx, "ctrl-alt-y");
                press_viewer_key(viewer, window, cx, "ctrl-p");
                assert!(viewer.find.is_some());
                press_viewer_key(viewer, window, cx, "escape");
                assert!(viewer.hide_board_chrome);
                press_viewer_key(viewer, window, cx, "escape");
                assert!(!viewer.hide_board_chrome);
                assert_eq!(viewer.entered_group.as_deref(), Some("obj_outer"));
                press_viewer_key(viewer, window, cx, "escape");
                assert!(viewer.entered_group.is_none());
                assert_eq!(viewer.selection.single(), Some("obj_note"));
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.selection.len(), 0);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn hiding_chrome_extends_geometry_without_changing_the_camera_or_selection() {
        with_keyboard_board(json!([]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let visible = viewer.viewport(window);
                let y = visible.h + 8.;
                let point = [90., y];
                viewer.install(keyboard_scene("brd_keyboard", Some("open_keyboard"), json!([{
                    "id": "obj_edge", "type": "note", "rev": 1, "z": 0,
                    "frame": {"x": 70, "y": y - 80., "w": 100, "h": 100}, "props": {},
                }])), visible);
                viewer.camera = Camera::default();
                viewer.selection.select("obj_edge");
                viewer.composer.commit_text(None, "Draft");
                assert!(viewer.composer_visible());
                assert!(!visible.contains(point));

                press_viewer_key(viewer, window, cx, "ctrl-alt-y");
                let full = viewer.viewport(window);
                assert_eq!(full.h - visible.h, footer::SLIM);
                assert!(full.contains(point));
                assert!(!viewer.composer_visible());
                assert_eq!(viewer.selection.single(), Some("obj_edge"));
                assert_eq!(viewer.camera.world(point), point);
                let Drag::Marquee(mut pointer) = viewer.pick_drag([30., y - 30.], 1, false).unwrap() else {
                    panic!("blank canvas must start a marquee")
                };
                assert!(pointer.motion([150., y + 10.]));
                assert_eq!(pointer.bounds(full).unwrap().h, 40.);
                assert_eq!(pointer.bounds(visible).unwrap().h, 22.);
                assert!(matches!(viewer.pick_drag(point, 1, false), Some(Drag::Object(_))));
                let grip = [170., y + 20.];
                assert!(full.contains(grip));
                assert!(Handle::at(viewer.scene.as_ref().unwrap().object("obj_edge").unwrap().frame, grip).is_some());

                press_viewer_key(viewer, window, cx, "ctrl-p");
                assert!(viewer.find.as_ref().is_some_and(Find::is_go_to));
                press_viewer_key(viewer, window, cx, "escape");
                viewer.camera.zoom_to(0.5, point);
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.viewport(window), visible);
                assert!(viewer.composer_visible());
                assert_eq!(viewer.selection.single(), Some("obj_edge"));
                assert_eq!(viewer.camera.world(point), point);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn review_actions_reuse_the_working_tree_and_refuse_read_only_boards() {
        with_keyboard_board(json!([
            {"id": "obj_partial", "type": "changes", "rev": 1, "z": 1,
             "frame": {"x": 40, "y": 40, "w": 200, "h": 190}, "props": {"paths": ["src"]}},
            {"id": "obj_review", "type": "changes", "rev": 1, "z": 2,
             "frame": {"x": 400, "y": 40, "w": 300, "h": 190}, "props": {}},
            {"id": "obj_branch", "type": "changes", "rev": 1, "z": 3,
             "frame": {"x": 400, "y": 280, "w": 300, "h": 190}, "props": {"base": "merge-base"}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                press_viewer_key(viewer, window, cx, "ctrl-shift-r");
                assert_eq!(viewer.selection.single(), Some("obj_review"));
                press_viewer_key(viewer, window, cx, "ctrl-alt-cmd-r");
                assert!(viewer.browser_chrome.active());
                press_viewer_key(viewer, window, cx, "enter");
                assert_eq!(viewer.selection.single(), Some("obj_branch"));
                for unavailable in [Availability::Captured, Availability::Closed] {
                    viewer.availability = unavailable;
                    viewer.selection.clear();
                    press_viewer_key(viewer, window, cx, "ctrl-alt-cmd-r");
                    assert!(!viewer.browser_chrome.active());
                    press_viewer_key(viewer, window, cx, "ctrl-shift-r");
                    assert_eq!(viewer.selection.single(), None);
                    assert!(!viewer.edits.busy());
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn find_on_stale_scenes_does_not_record_history() {
        let objects = json!([{
            "id": "obj_note", "type": "note", "rev": 1, "z": 0,
            "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {}
        }]);
        with_keyboard_board(objects.clone(), move |cx, handle| {
            handle
                .update(cx, |viewer, window, cx| {
                    for availability in [Availability::Connecting, Availability::Closed] {
                        viewer.availability = availability;
                        viewer.camera.pan([4000., 0.]);
                        let before = viewer.camera.offset;
                        press_viewer_key(viewer, window, cx, "/");
                        press_viewer_key(viewer, window, cx, "enter");
                        assert_eq!(viewer.selection.single(), Some("obj_note"));
                        let landing = viewer.camera.offset;
                        assert_ne!(before, landing);
                        assert!(!viewer.navigation.can_step(nav_history::Step::Back));

                        let reopened = keyboard_scene("brd_keyboard", Some("open_new"), objects.clone());
                        viewer.install(reopened, viewer.viewport(window));
                        viewer.availability = Availability::Live;
                        press_viewer_key(viewer, window, cx, "ctrl-[");
                        assert_eq!(viewer.camera.offset, landing);
                        assert_eq!(viewer.selection.single(), Some("obj_note"));
                    }
                })
                .unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    pub(super) fn viewer_pointer(handle: gpui::WindowHandle<Viewer>, cx: &mut App, at: [f64; 2], click: bool) {
        use gpui::{Modifiers, PlatformInput, point};

        let window: gpui::AnyWindowHandle = handle.into();
        window.update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            let position = point(pixels(at[0]), pixels(at[1]));
            window.dispatch_event(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left, position, click_count: 1,
                modifiers: Modifiers::default(), first_mouse: false,
            }), cx);
            if click {
                window.dispatch_event(PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left, position, click_count: 1, modifiers: Modifiers::default(),
                }), cx);
            }
        }).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn unavailable_forward_menu_action_keeps_terminal_typing() {
        with_keyboard_board(
            json!([{
                "id": "obj_terminal", "type": "terminal", "rev": 1, "z": 0,
                "frame": {"x": 4000, "y": 0, "w": 350, "h": 250}, "props": {}
            }]),
            |cx, handle| {
                handle
                    .update(cx, |viewer, window, cx| {
                        let frame = viewer
                            .scene
                            .as_ref()
                            .unwrap()
                            .object("obj_terminal")
                            .unwrap()
                            .frame;
                        viewer.show_link_target("obj_terminal", frame, window);
                        viewer.terminals.focus("obj_terminal".into());

                        viewer.menu_invoke(&app_menu::Invoke(Action::NavigateForward), window, cx);
                        assert_eq!(viewer.terminals.typing(), Some("obj_terminal"));
                        viewer.menu_invoke(&app_menu::Invoke(Action::NavigateBack), window, cx);
                        assert_eq!(viewer.selection.single(), None);
                        viewer.menu_invoke(&app_menu::Invoke(Action::NavigateForward), window, cx);
                        assert_eq!(viewer.selection.single(), Some("obj_terminal"));
                        assert_eq!(viewer.terminals.typing(), None);
                    })
                    .unwrap();
            },
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn switching_hosts_and_escaping_do_not_give_a_reused_terminal_the_keys() {
        let objects = json!([{
            "id": "obj_same", "type": "terminal", "rev": 1, "z": 0,
            "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {},
        }]);
        with_keyboard_board(objects.clone(), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.live = Some(Follower::new(Link::Socket("/fixture/host-a.sock".into())));
                viewer.connection.enabled = true;
                viewer.scene.as_mut().unwrap().opening = None;
                viewer.selection.select("obj_same");
                viewer.terminals.focus("obj_same".into());
                press_viewer_key(viewer, window, cx, "ctrl-shift-i");
                assert!(viewer.composer_owns_input());
                viewer.open_connect(window, cx);
                let generation = viewer.link;
                viewer.connection.sheet.as_mut().expect("Host switcher did not open")
                    .fixture_recent_socket("/fixture/host-b.sock");
                press_viewer_key(viewer, window, cx, "down");
                press_viewer_key(viewer, window, cx, "enter");
                assert!(viewer.scene.is_none());
                assert!(viewer.link > generation);

                let switched = keyboard_scene("brd_keyboard", None, objects);
                viewer.install(switched, viewer.viewport(window));
                viewer.availability = Availability::Live;
                viewer.connection.ready(Some("brd_keyboard"), None);
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.selection.single(), None);
                assert_eq!(viewer.terminals.typing(), None);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn composer_escape_restores_only_a_single_selected_terminal_in_its_original_view() {
        let objects = json!([
            {"id": "obj_same", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {}},
            {"id": "obj_note", "type": "note", "rev": 1, "z": 1,
             "frame": {"x": 400, "y": 40, "w": 300, "h": 190}, "props": {}},
        ]);
        with_keyboard_board(objects.clone(), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                for (multi_select, change_host, change_board) in [
                    (false, false, false), (true, false, false),
                    (false, true, false), (false, false, true),
                ] {
                    viewer.selection.select("obj_same");
                    viewer.terminals.focus("obj_same".into());
                    press_viewer_key(viewer, window, cx, "ctrl-shift-i");
                    assert_eq!(viewer.terminals.typing(), None);
                    if multi_select {
                        viewer.selection.toggle("obj_note");
                    }
                    if change_host {
                        viewer.link += 1;
                    }
                    if change_board {
                        let scene = keyboard_scene("brd_other", Some("open_keyboard"), objects.clone());
                        viewer.install(scene, viewer.viewport(window));
                    }
                    press_viewer_key(viewer, window, cx, "escape");
                    assert_eq!(viewer.terminals.typing(),
                        (!(multi_select || change_host || change_board)).then_some("obj_same"));
                }
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_a_markdown_link_from_the_composer_returns_ctrl_bracket_to_navigate_back() {
        with_keyboard_board(json!([
            {"id": "obj_source", "type": "note", "rev": 1, "z": 0,
             "frame": {"x": 32, "y": 36, "w": 300, "h": 170},
             "props": {"markdown": "[Show linked note](easl:object/obj_far)"}},
            {"id": "obj_far", "type": "note", "rev": 1, "z": 1,
             "frame": {"x": 4000, "y": 36, "w": 300, "h": 170}, "props": {}},
        ]), |cx, handle| {
            let (position, original) = handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_source");
                press_viewer_key(viewer, window, cx, "ctrl-i");
                assert!(viewer.composer_owns_input());
                let source = viewer.scene.as_ref().unwrap().object("obj_source").unwrap();
                let rows = NoteLayout::new(viewer.camera.screen_frame(source.frame), 1., 1.).unwrap().rows;
                ([rows.x + 12., rows.y + PREVIEW_LINE / 2.], viewer.camera.offset)
            }).unwrap();
            viewer_pointer(handle, cx, position, true);
            handle.update(cx, |viewer, _, _| {
                assert_eq!(viewer.selection.single(), Some("obj_far"));
                assert_ne!(viewer.camera.offset, original);
            }).unwrap();
            let window: gpui::AnyWindowHandle = handle.into();
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                assert!(window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-[").unwrap(), cx));
            }).unwrap();
            handle.update(cx, |viewer, _, _| {
                assert_eq!(viewer.selection.single(), Some("obj_source"));
                assert_eq!(viewer.camera.offset, original);
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn clicking_a_graph_source_from_the_composer_gives_its_terminal_the_keys() {
        with_keyboard_board(json!([
            {"id": "obj_previous", "type": "terminal", "rev": 1, "z": 0,
             "frame": {"x": 1400, "y": 40, "w": 300, "h": 190}, "props": {}},
            {"id": "obj_target", "type": "terminal", "rev": 1, "z": 1,
             "frame": {"x": 2400, "y": 40, "w": 300, "h": 190}, "props": {}},
            {"id": "obj_graph", "type": "diagram", "rev": 1, "z": 2,
             "frame": {"x": 40, "y": 40, "w": 500, "h": 240},
             "props": {"kind": "graph", "knowledge": {"nodes": [
                 {"id": "node", "name": "Premise", "sources": [{"tile": "obj_target"}]},
             ]}}},
        ]), |cx, handle| {
            let position = handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_previous");
                viewer.terminals.focus("obj_previous".into());
                press_viewer_key(viewer, window, cx, "ctrl-shift-i");
                assert!(viewer.composer_owns_input());
                let graph = viewer.scene.as_ref().unwrap().object("obj_graph").unwrap();
                let [x, y] = center(graph_body(viewer.camera.screen_frame(graph.frame), viewer.camera.zoom()));
                [x + 100., y]
            }).unwrap();
            viewer_pointer(handle, cx, position, true);
            handle.update(cx, |viewer, window, cx| {
                assert_eq!(viewer.selection.single(), Some("obj_target"));
                assert!(!viewer.composer_owns_input());
                press_viewer_key(viewer, window, cx, "escape");
                assert_eq!(viewer.terminals.typing(), Some("obj_target"));
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn new_note_and_move_take_the_keys_without_sending_the_composer_draft() {
        use gpui::EntityInputHandler as _;

        with_keyboard_board(json!([{
            "id": "obj_note", "type": "note", "rev": 1, "z": 0,
            "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {},
        }]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                press_viewer_key(viewer, window, cx, "ctrl-i");
                viewer.replace_text_in_range(None, "keep this draft", window, cx);
                viewer.menu_invoke(&app_menu::Invoke(Action::NewNote), window, cx);
                assert!(!viewer.composer.focused());
                viewer.replace_text_in_range(None, "typed", window, cx);
                assert_eq!(viewer.edits.texts.open.as_ref().unwrap().draft().0, "typed");
                press_viewer_key(viewer, window, cx, "escape");
                assert!(viewer.edits.texts.open.is_none());

                press_viewer_key(viewer, window, cx, "ctrl-i");
                viewer.menu_invoke(&app_menu::Invoke(Action::Move), window, cx);
                assert_eq!(viewer.tool, Tool::Move);
                assert!(!viewer.composer.focused());
            }).unwrap();
            viewer_pointer(handle, cx, [100., 80.], false);
            handle.update(cx, |viewer, window, cx| {
                assert!(matches!(viewer.drag, Some(Drag::Object(_))));
                press_viewer_key(viewer, window, cx, "ctrl-i");
                assert!(!viewer.composer.focused());
                press_viewer_key(viewer, window, cx, "escape");
                assert!(viewer.drag.is_none());
                assert_eq!(viewer.tool, Tool::Select);
                press_viewer_key(viewer, window, cx, "ctrl-i");
                assert_eq!(viewer.composer.text(), "keep this draft");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn browser_address_focus_gets_escape_and_blocks_composer_send_and_open() {
        use gpui::EntityInputHandler as _;

        with_keyboard_board(json!([
            {"id": "obj_page", "type": "browser", "rev": 1, "z": 0,
             "frame": {"x": 40, "y": 40, "w": 300, "h": 190}, "props": {"url": "https://example.com"}},
            {"id": "obj_terminal", "type": "terminal", "rev": 1, "z": 1,
             "frame": {"x": 400, "y": 40, "w": 300, "h": 190}, "props": {}},
        ]), |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                viewer.selection.select("obj_page");
                press_viewer_key(viewer, window, cx, "ctrl-i");
                viewer.replace_text_in_range(None, "keep this draft", window, cx);
                press_viewer_key(viewer, window, cx, "ctrl-l");
                assert!(viewer.browser_chrome.active());
                press_viewer_key(viewer, window, cx, "ctrl-i");
                press_viewer_key(viewer, window, cx, "ctrl-enter");
                assert!(viewer.browser_chrome.active());
                assert_eq!(viewer.composer.prompt_calls(), 0);
                press_viewer_key(viewer, window, cx, "escape");
                assert!(!viewer.browser_chrome.active());
                assert!(!viewer.composer.focused());
                press_viewer_key(viewer, window, cx, "ctrl-i");
                assert_eq!(viewer.composer.text(), "keep this draft");
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn chrome_and_diagonal_settings_change_the_view_and_persist_independently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_owned();
        gpui_platform::headless().run(move |cx| {
            let handle = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open_with_config(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_view".into()), no_recent: true },
                    Some(path.clone()), window, cx,
                )
            }).unwrap();
            let write = handle.update(cx, |viewer, window, cx| {
                let before = viewer.viewport(window);
                assert_eq!(viewer.footer_height(window.viewport_size().width), footer::SLIM);
                assert!(!viewer.diagonal_scrolling());
                let offset = viewer.camera.offset;
                viewer.pan_board_scroll([5., 12.], cx);
                assert_eq!(viewer.camera.offset, [offset[0], offset[1] + 12.]);
                viewer.app_action(Action::AllowDiagonalBoardScrolling, window, cx);
                viewer.pan_board_scroll([5., 12.], cx);
                assert_eq!(viewer.camera.offset, [offset[0] + 5., offset[1] + 24.]);
                for expected in [115, 130, 150, 150] {
                    viewer.app_action(Action::IncreaseChromeTextSize, window, cx);
                    assert_eq!(viewer.chrome_text().percent(), expected);
                }
                assert_eq!(before.h - viewer.viewport(window).h, footer::SLIM / 2.);
                viewer.app_action(Action::DecreaseChromeTextSize, window, cx);
                assert_eq!(viewer.chrome_text().percent(), 130);
                viewer.app_action(Action::ResetChromeTextSize, window, cx);
                viewer.app_action(Action::DecreaseChromeTextSize, window, cx);
                assert_eq!(viewer.viewport(window), before);
                viewer.app_action(Action::IncreaseChromeTextSize, window, cx);
                viewer.preference_write.take().unwrap()
            }).unwrap();
            cx.spawn(async move |cx| {
                write.await;
                assert_eq!(connect::read_preference(&path, CHROME_TEXT_PREFERENCE), Some(115));
                assert_eq!(connect::read_preference(&path, DIAGONAL_PREFERENCE), Some(1));
                cx.update(|cx| cx.quit());
            }).detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zoom_limit_defaults_off_and_clamps_the_current_camera() {
        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open_with_config(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_zoom".into()), no_recent: true },
                    None, window, cx,
                )
            }).unwrap();
            window.update(cx, |viewer, window, cx| {
                let anchor = center(viewer.viewport(window));
                assert!(!viewer.expanded_zoom());
                viewer.camera.zoom_to(4., anchor);
                assert_eq!(viewer.camera.zoom(), 1.);
                viewer.toggle_zoom_limit(window, cx);
                viewer.camera.zoom_to(2., anchor);
                let anchored = viewer.camera.world(anchor);
                viewer.toggle_zoom_limit(window, cx);
                assert_eq!(viewer.camera.zoom(), 2.);
                assert!(!viewer.expanded_zoom());

                viewer.toggle_zoom_limit(window, cx);
                assert!(viewer.expanded_zoom());
                assert_eq!(viewer.camera.zoom(), 2.);

                viewer.toggle_zoom_limit(window, cx);
                viewer.zoom_clamp.as_mut().unwrap().0 -= std::time::Duration::from_secs(1);
                let _ = viewer.render(window, cx);
                assert_eq!(viewer.camera.zoom(), 1.);
                assert!(!viewer.expanded_zoom());
                assert_eq!(viewer.camera.world(anchor), anchored);
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn host_membership_edits_prune_selection_and_jumps_keep_or_exit_the_group() {
        let object = |id, kind, x, props| json!({
            "id": id, "type": kind, "rev": 1, "z": 0,
            "frame": {"x": x, "y": 40, "w": 200, "h": 160}, "props": props,
        });
        let mut objects = json!([
            object("obj_group", "group", 0, json!({"members": ["obj_a", "obj_b"]})),
            object("obj_a", "note", 20, json!({})),
            object("obj_b", "note", 240, json!({})),
        ]);
        with_keyboard_board(objects.clone(), move |cx, handle| {
            handle.update(cx, |viewer, window, _| {
                viewer.selection.select("obj_group");
                viewer.enter_selected_group(window);
                viewer.select_all();
                assert_eq!(viewer.selection.len(), 2);

                objects[0]["props"]["members"] = json!(["obj_b"]);
                viewer.install(keyboard_scene("brd_keyboard", Some("open_keyboard"), objects), viewer.viewport(window));
                assert_eq!(viewer.selection.single(), Some("obj_b"));
                assert_eq!(viewer.entered_group.as_deref(), Some("obj_group"));
                let frame = |viewer: &Viewer, id| viewer.scene.as_ref().unwrap().object(id).unwrap().frame;
                viewer.show_link_target("obj_b", frame(viewer, "obj_b"), window);
                assert_eq!(viewer.entered_group.as_deref(), Some("obj_group"));
                viewer.show_link_target("obj_a", frame(viewer, "obj_a"), window);
                assert_eq!(viewer.selection.single(), Some("obj_a"));
                assert!(viewer.entered_group.is_none());
            }).unwrap();
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keyboard_zoom_does_not_change_the_camera_during_an_object_drag() {
        gpui_platform::headless().run(|cx| {
            let window = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                open(
                    Launch { source: Source::Reply(Default::default()), board: Some("brd_zoom".into()), no_recent: true },
                    window, cx,
                )
            }).unwrap();
            window.update(cx, |viewer, window, cx| {
                let snapshot = json!({
                    "board": "brd_zoom", "root": "/zoom", "revision": 1,
                    "objects": [{"id":"obj_note", "type":"note", "rev":1, "z":0,
                        "frame":{"x":0, "y":0, "w":200, "h":120}, "props":{}}]
                });
                let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
                let at = [60., 40.];
                for (key, key_char, expected) in [("=", None, 0.67), ("+", None, 0.67),
                    ("plus", Some("+"), 0.67), ("-", None, 0.33)]
                {
                    viewer.camera = Camera::default();
                    viewer.camera.zoom_to(0.5, at);
                    let offset = viewer.camera.offset;
                    viewer.drag = Some(Drag::Object(Gesture::new(&scene, &scene.objects[0], at, 0.5, None)));
                    let event = gpui::KeyDownEvent {
                        native_key_code: None,
                        keystroke: gpui::Keystroke { key: key.into(), key_char: key_char.map(String::from),
                            modifiers: gpui::Modifiers { shift: key_char.is_some(), ..Default::default() } },
                        is_held: false, prefer_character_input: false,
                    };
                    viewer.take_key(&event, false, window, cx);
                    assert_eq!(viewer.camera.zoom(), 0.5, "{key} zoomed during the drag");
                    assert_eq!(viewer.camera.offset, offset);

                    viewer.drag = None;
                    viewer.take_key(&event, false, window, cx);
                    assert_eq!(viewer.camera.zoom(), expected, "{key} did not zoom after the drag");
                }
            }).unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn a_pending_move_commit_hit_tests_tiles_where_they_are_drawn() {
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": 1,
            "objects": [{
                "id": "obj_note", "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 0, "y": 0, "w": 200, "h": 120}, "props": {"markdown": "Moved"},
            }],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let camera = Camera::default();
        let hit = CanvasHit::Select { shapes: false };
        let mut gesture = Gesture::new(&scene, &scene.objects[0], [100., 60.], 1., None);
        gesture.motion([500., 60.]);
        let mut edits = Edits::default();
        edits.frame(1, gesture).unwrap();
        let moved = edits.preview();
        assert!(moved.is_some(), "the commit keeps its preview until the host's snapshot");
        let at = |preview, point| Viewer::object_at(&scene, camera, hit, preview, point, None).map(|o| o.id.as_str());
        // Drawn at x 400..600 while the move commits: hit there, not at the old place.
        assert_eq!(at(moved, [500., 60.]), Some("obj_note"));
        assert_eq!(at(moved, [100., 60.]), None);
        // Without a pending commit, the snapshot frame.
        assert_eq!(at(None, [100., 60.]), Some("obj_note"));
        assert_eq!(at(None, [500., 60.]), None);
    }

    #[test]
    fn marquee_starts_at_four_pixels_and_selects_intersections_only_inside_the_canvas() {
        let viewport = canvas(180., 144., false, FOOTER);
        let camera = Camera::default();
        let mut marquee = Pointer::new([80., 10.]);
        assert!(!marquee.motion([83., 12.]));
        assert!(marquee.bounds(viewport).is_none());
        assert!(marquee.motion([84., 10.]));
        assert!(marquee.bounds(viewport).is_some());
        marquee.motion([-30., 150.]);
        let area = marquee.bounds(viewport).unwrap();
        let note = |id, x, y, w| {
            json!({
                "id": id, "type": "note", "rev": 1, "z": 0,
                "frame": {"x": x, "y": y, "w": w, "h": 20}, "props": {},
            })
        };
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": 1,
            "objects": [note("obj_edge", 70, 90, 30), note("obj_footer", 10, 120, 30),
                        note("obj_off_canvas", 10, 60, 0), note("obj_outside", 90, 60, 30)],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let hits: Vec<_> = scene
            .objects
            .iter()
            .filter_map(|object| {
                let frame = camera.screen_frame(object.drawable_frame()?);
                marquee_hits(area, object, frame, camera).then_some(object.id.as_str())
            })
            .collect();
        assert_eq!(hits, ["obj_edge"]);
        let mut drag = Some(Drag::Marquee(marquee));
        assert_eq!(Drag::cancel_canvas(&mut drag), Some([-30., 150.]));
        assert!(
            drag.is_none(),
            "releasing after cancellation cannot change the selection"
        );
    }

    #[test]
    fn a_marquee_inside_a_group_selects_its_members_and_only_its_header_or_all_of_it_the_group() {
        let object = |id, kind, [x, y, w, h]: [i32; 4]| {
            let props = if kind == "group" {
                json!({"members": ["obj_a", "obj_b"]})
            } else {
                json!({})
            };
            json!({
                "id": id, "type": kind, "rev": 1, "z": 0,
                "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props,
            })
        };
        let snapshot = json!({
            "board": "brd_edit", "root": "/edit", "revision": 1,
            "objects": [object("grp", "group", [100, 100, 300, 200]),
                        object("obj_a", "note", [130, 160, 80, 60]),
                        object("obj_b", "note", [250, 180, 80, 60])],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let hits = |camera: Camera, [x, y, w, h]: [f64; 4]| -> Vec<&str> {
            let area = Frame { x, y, w, h };
            scene
                .objects
                .iter()
                .filter(|object| {
                    let frame = camera.screen_frame(object.drawable_frame().unwrap());
                    marquee_hits(area, object, frame, camera)
                })
                .map(|object| object.id.as_str())
                .collect()
        };
        let at_100 = Camera::default();
        // Over the members, below the 32-unit header: the members alone.
        assert_eq!(hits(at_100, [120., 133., 230., 110.]), ["obj_a", "obj_b"]);
        // Over the group's lower edge, but not all of it: still not the group.
        assert_eq!(hits(at_100, [90., 200., 400., 150.]), ["obj_a", "obj_b"]);
        // Across the header: the group, with what else it touches.
        assert_eq!(hits(at_100, [120., 120., 50., 60.]), ["grp", "obj_a"]);
        assert_eq!(hits(at_100, [380., 90., 40., 12.]), ["grp"]);
        // Around all of it.
        assert_eq!(
            hits(at_100, [100., 100., 300., 200.]),
            ["grp", "obj_a", "obj_b"]
        );
        // At 50% the header is 16 screen pixels.
        let mut at_50 = Camera::default();
        at_50.zoom_to(0.5, [0., 0.]);
        assert_eq!(hits(at_50, [60., 67., 120., 60.]), ["obj_a", "obj_b"]);
        assert_eq!(hits(at_50, [60., 60., 10., 10.]), ["grp"]);
    }

    #[test]
    fn a_tile_without_its_title_shows_an_edge_at_3_to_1_on_any_ground() {
        use crate::palette::contrast;
        let tile = |w, h| Frame { x: 0., y: 0., w, h };
        for (zoom, frame) in [(0.25, tile(15., 30.)), (1., tile(60., 120.)), (1., tile(200., 18.))] {
            assert!(!titled(frame, zoom), "{zoom} {frame:?}");
            let line = edge(false, titled(frame, zoom));
            // What a tile can sit on: the board, a group, or a tile it overlaps.
            for ground in [BOARD, PANEL, TILE] {
                let ratio = contrast(line, ground);
                assert!(
                    ratio >= 3.,
                    "#{line:06x} edge at {zoom} on #{ground:06x} is {ratio:.2}:1, under 3:1"
                );
            }
        }
        // A titled tile keeps the quiet separator: its title already marks it.
        let titled_tile = tile(200., 120.);
        for zoom in [BODY_ZOOM, 1.] {
            assert!(titled(titled_tile, zoom));
            assert_eq!(edge(false, titled(titled_tile, zoom)), HAIRLINE);
        }
    }

    #[test]
    fn a_click_hits_the_corners_a_card_draws() {
        let frame = Frame {
            x: 0.,
            y: 0.,
            w: 90.,
            h: 60.,
        };
        let corner = [0.5, 0.5];
        // A tile without room for its title is square; the corner of one with it is rounded off at any zoom.
        assert!(in_card(Frame { w: 15., ..frame }, false, 0.25, corner));
        assert!(!in_card(frame, false, 0.25, corner));
        assert!(!in_card(frame, false, 1., corner));
        // A group keeps its rounded corners.
        assert!(!in_card(frame, true, 0.25, corner));
    }

    #[test]
    fn a_painted_tile_has_an_edge_as_wide_as_gpuis_border_on_every_side() {
        use Surface::*;
        // At whole and fractional display scales, for tiles whose sides fall on each phase of the
        // device pixel grid that GPUI lays them out on.
        for scale in [1_f32, 1.25, 1.5, 2.] {
            // How many device pixels wide GPUI draws a 1 px border.
            let line = device_pixel(1., scale).max(1.) as i32;
            for n in 0..4 {
                let (l, t) = (40 + n, 30 + n);
                let (r, b) = (l + 300 + n, t + 150 + n);
                let bounds = [l, t, r, b].map(|device| device as f32 / scale);
                let (corners, rects) = surface(bounds, [8., TILE_HEADER as f32], scale);
                let snap = |logical| device_pixel(logical, scale) as i32;
                let (arc_l, arc_t) = (snap(bounds[0] + 8.), snap(bounds[1] + 8.));
                let (arc_r, arc_b) = (snap(bounds[2] - 8.), snap(bounds[3] - 8.));
                let band = snap(bounds[1] + 27.);
                let mut painted = vec![vec![None; (r - l) as usize]; (b - t) as usize];
                for (rect, part) in rects {
                    let [x0, y0, x1, y1] = rect.map(|device| device as i32);
                    for row in &mut painted[(y0 - t) as usize..(y1 - t) as usize] {
                        row[(x0 - l) as usize..(x1 - l) as usize].fill(Some(part));
                    }
                }
                for y in t..b {
                    for x in l..r {
                        let pixel = painted[(y - t) as usize][(x - l) as usize];
                        // Only a corner's quad paints its arc.
                        if (x < arc_l || x >= arc_r) && (y < arc_t || y >= arc_b) {
                            assert_eq!(pixel, None, "{scale}x: ({x}, {y}) over an arc");
                            continue;
                        }
                        let edge = x < l + line || x >= r - line || y < t + line || y >= b - line
                            || (band - line..band).contains(&y);
                        let expected = if edge {
                            Edge
                        } else if y < band {
                            Header
                        } else {
                            Body
                        };
                        assert_eq!(
                            pixel,
                            Some(expected),
                            "{scale}x: ({x}, {y}) in {bounds:?}"
                        );
                    }
                }
                let arcs = [
                    [l, t, arc_l, arc_t],
                    [arc_r, t, r, arc_t],
                    [l, arc_b, arc_l, b],
                    [arc_r, arc_b, r, b],
                ];
                for (quad, [x0, y0, x1, y1]) in corners.into_iter().zip(arcs) {
                    let [left, top, right, bottom] = quad.map(|device| device as i32);
                    assert!(
                        left <= x0 && top <= y0 && right >= x1 && bottom >= y1,
                        "{scale}x: corner {quad:?} misses its arc"
                    );
                }
            }
        }
    }

    #[test]
    fn paint_viewport_keeps_edge_paint_when_zoomed_and_panned() {
        let mut camera = Camera::default();
        camera.zoom_to(0.25, [0., 0.]);
        camera.pan([-40., 30.]);
        let view = PaintBounds::viewport(camera, canvas(960., 660., true, FOOTER));
        let paints = paints_in(view);
        for (x, y, paints_tile) in [
            (160., -120., true),
            (144., 0., true),
            (110., 0., false),
            (2816., 0., true),
            (2864., 0., false),
            (200., -136., true),
            (200., -170., false),
            (200., 2360., true),
            (200., 2400., false),
        ] {
            let frame = Frame { x, y, w: 8., h: 8. };
            assert_eq!(paints(frame), paints_tile, "{frame:?}");
        }
        let no_canvas = paints_in(PaintBounds::viewport(camera, canvas(220., 660., true, FOOTER)));
        let frame = Frame {
            x: 160.,
            y: 0.,
            w: 8.,
            h: 8.,
        };
        assert!(!no_canvas(frame));
    }

    fn viewport_scene(objects: Vec<serde_json::Value>) -> Scene {
        Scene::from_snapshot(serde_json::from_str(&json!({
            "board": "brd_viewport", "root": "/fixture", "revision": 1, "objects": objects,
        }).to_string()).unwrap())
    }

    fn viewport_tile(id: &str, kind: &str, z: i32, [x, y, w, h]: [f64; 4], props: serde_json::Value) -> serde_json::Value {
        json!({"id": id, "type": kind, "rev": 1, "z": z, "frame": {"x": x, "y": y, "w": w, "h": h}, "props": props})
    }

    #[test]
    fn large_board_viewport_query_scales_with_visible_tiles() {
        let mut camera = Camera::default();
        camera.zoom_to(0.5, [0., 0.]);
        camera.pan([-40., 30.]);
        let view = PaintBounds::viewport(camera, at([0., 0., 400., 300.])).unwrap();
        for offscreen in [512, 8192] {
            let mut objects = vec![
                viewport_tile("obj_front", "note", 5, [90., 40., 40., 40.], json!({})),
                viewport_tile("obj_back", "note", 1, [820., 40., 40., 40.], json!({})),
                viewport_tile("obj_edge", "note", 3, [892., 40., 40., 40.], json!({})),
            ];
            objects.extend((0..offscreen).map(|i| {
                let x = 2500. + f64::from(i % 128) * 80.;
                let y = -1000. + f64::from(i / 128) * 100.;
                viewport_tile(&format!("obj_far_{i}"), "note", 2, [x, y, 40., 40.], json!({}))
            }));
            let scene = viewport_scene(objects);
            let index = BoardView::new(&scene.objects);
            let mut checks = 0;
            let candidates = index.query(|bounds| {
                checks += 1;
                view.overlaps(bounds)
            });
            let actual = index.candidates(&scene.objects, view, None, None);
            let full_scan: Vec<_> = scene.objects.iter().enumerate()
                .filter(|(_, object)| shows(object, object.frame, paints_in(Some(view))))
                .map(|(i, _)| i).collect();
            assert_eq!(actual, full_scan);
            assert_eq!(actual.iter().map(|&i| scene.objects[i].id.as_str()).collect::<Vec<_>>(),
                ["obj_back", "obj_edge", "obj_front"]);
            assert_eq!(candidates.len(), 3);
            assert!(candidates.capacity() <= 8 && checks <= 64, "{checks} bounds checks");
            eprintln!("{} board objects: {checks} bounds checks, {} candidates (capacity {})",
                scene.objects.len(), candidates.len(), candidates.capacity());
        }
    }

    #[test]
    fn viewport_keeps_crossing_arrows_and_live_code_routes() {
        let mut objects = vec![
            viewport_tile("obj_left", "code", 1, [-400., -600., 200., 1000.], json!({"path": "left.rs"})),
            viewport_tile("obj_right", "code", 2, [400., -600., 200., 1000.], json!({"path": "right.rs"})),
        ];
        for (id, y) in [("obj_crossing", 40.), ("obj_live", -500.)] {
            objects.push(viewport_tile(id, "arrow", 3, [-200., y, 600., 0.], json!({
                "from": {"object": "obj_left", "lines": {"start": 1, "end": 1}},
                "to": {"object": "obj_right", "lines": {"start": 1, "end": 1}},
            })));
        }
        let scene = viewport_scene(objects);
        let view = PaintBounds::viewport(Camera::default(), at([0., 0., 200., 150.])).unwrap();
        let candidates = BoardView::new(&scene.objects).candidates(&scene.objects, view, None, None);
        let [crossing, live] = candidates.as_slice() else { panic!("expected just two arrows") };
        let (crossing, live) = (&scene.objects[*crossing], &scene.objects[*live]);
        assert_eq!(crossing.id, "obj_crossing");
        assert_eq!(live.id, "obj_live");
        assert!(view.overlaps(crossing.drawable_frame().unwrap().into()));
        let frame = live.drawable_frame().unwrap();
        assert!(!view.overlaps(frame.into()));
        let route = live.arrow().unwrap().with_code_anchors(|_, _| Some(60.)).unwrap();
        assert!(shows_live_route(live, frame, &route, view));
    }

    #[test]
    fn viewport_includes_dragged_group_members_in_board_order() {
        let scene = viewport_scene(vec![
            viewport_tile("obj_foreground", "note", 3, [40., 0., 40., 40.], json!({})),
            viewport_tile("obj_group", "group", 2, [1000., 0., 100., 100.], json!({"members": ["obj_member"]})),
            viewport_tile("obj_member", "note", 1, [1050., 40., 40., 40.], json!({})),
        ]);
        let index = BoardView::new(&scene.objects);
        let view = PaintBounds::viewport(Camera::default(), at([0., 0., 200., 150.])).unwrap();
        assert_eq!(index.candidates(&scene.objects, view, None, None), [2]);
        let mut gesture = Gesture::new(&scene, &scene.objects[0], [0., 0.], 1., None);
        gesture.motion([-1000., 0.]);
        assert_eq!(index.candidates(&scene.objects, view, gesture.preview(), None), [0, 1, 2]);
    }

    #[test]
    fn viewport_keeps_ink_between_visible_tiles_when_layer_starts_are_culled() {
        let order: Vec<_> = paint_order(vec![2, 5, 9], vec![(0, "first"), (5, "same"), (6, "between"), (10, "last")])
            .map(|item| match item {
                Paint::Ink(layer) => layer,
                Paint::Object(2) => "back",
                Paint::Object(5) => "middle",
                Paint::Object(9) => "front",
                Paint::Object(_) => unreachable!(),
            }).collect();
        assert_eq!(order, ["first", "back", "same", "middle", "between", "front", "last"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn viewport_refreshes_after_scene_replacement_at_same_revision() {
        let tiles = |x| vec![viewport_tile("obj_note", "note", 1, [x, 30., 100., 100.], json!({}))];
        with_keyboard_board(json!(tiles(400.)), move |cx, handle| {
            handle.update(cx, |viewer, window, cx| {
                let viewport = at([0., 0., 200., 150.]);
                viewer.selection.select("obj_note");
                let (_, status) = viewer.draw_board(viewport, vec![], window, cx);
                assert!(status.contains("0 of 1 in view") && status.contains("Selected:"));
                viewer.install(keyboard_scene("brd_keyboard", Some("open_keyboard"), json!(tiles(30.))), viewport);
                let (_, status) = viewer.draw_board(viewport, vec![], window, cx);
                assert!(status.contains("1 of 1 in view") && status.contains("Selected:"));
            }).unwrap();
        });
    }

    fn ask(id: &str, frame: Option<Frame>) -> Ask {
        Ask {
            board: "brd_fixture".into(),
            id: id.into(),
            rev: 1,
            question: "Ready?".into(),
            asker: None,
            model: None,
            frame,
            options: vec![],
            context: vec![],
            ask_confidence: false,
            expires_at: None,
        }
    }

    #[test]
    fn footer_shows_move_and_its_outcome_until_disarmed() {
        let snapshot = json!({
            "board": "brd_move", "root": "/move", "revision": 1, "opening": "o1",
            "objects": [{
                "id": "obj_note", "type": "note", "rev": 1, "z": 0,
                "frame": {"x": 10, "y": 20, "w": 120, "h": 80}, "props": {},
            }],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let refusal = TransportError::Server {
            code: "refused".into(),
            message: "the board is read only".into(),
        };
        for (result, notice, combined) in [
            (
                Ok(easl_desktop::EditOutcome::Updated),
                "Moved.",
                "Move · Esc · Moved.",
            ),
            (
                Err(refusal),
                "Host refused edit: host rejected request (refused): the board is read only",
                "Move · Esc · Host refused edit: host rejected request (refused): the board is read only",
            ),
        ] {
            let mut drag = Gesture::new(
                &scene,
                scene.object("obj_note").unwrap(),
                [40., 60.],
                1.,
                None,
            );
            drag.motion([60., 80.]);
            let mut edits = Edits::default();
            let _sent = edits.frame(scene.epoch, drag).unwrap();
            assert_eq!(
                edit_hint(edits.notice.as_ref(), Tool::Move).as_deref(),
                Some("Move · Esc")
            );
            edits.finish(result);
            assert_eq!(
                edit_hint(edits.notice.as_ref(), Tool::Move).as_deref(),
                Some(combined)
            );
            assert_eq!(
                edit_hint(edits.notice.as_ref(), Tool::Select).as_deref(),
                Some(notice)
            );
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn arming_a_tool_replaces_a_stale_edit_notice_with_its_hint() {
        gpui_platform::headless().run(|cx| {
            let launch = Launch {
                source: Source::Reply(Default::default()),
                board: Some("brd_tools".into()),
                no_recent: true,
            };
            let window = cx
                .open_window(gpui::WindowOptions::default(), |window, cx| {
                    open(launch, window, cx)
                })
                .unwrap();
            window
                .update(cx, |viewer, _, _| {
                    for (tool, hint) in [
                        (Tool::Shape(ShapeTool::Rect), "Rectangle · Esc"),
                        (Tool::Shape(ShapeTool::Ellipse), "Ellipse · Esc"),
                        (Tool::Shape(ShapeTool::Text), "Text · Esc"),
                        (Tool::Arrow, "Arrow · Esc"),
                        (Tool::Move, "Move · Esc"),
                    ] {
                        viewer.edits.notice = Some("Drawing created.".into());
                        viewer.set_tool(tool);
                        assert_eq!(
                            edit_hint(viewer.edits.notice.as_ref(), viewer.tool).as_deref(),
                            Some(hint)
                        );
                    }
                    viewer.edits.notice = Some("Moved.".into());
                    viewer.set_tool(Tool::Select);
                    assert_eq!(
                        edit_hint(viewer.edits.notice.as_ref(), viewer.tool).as_deref(),
                        Some("Moved.")
                    );
                })
                .unwrap();
            cx.spawn(async |cx| cx.update(|cx| cx.quit())).detach();
        });
    }

    #[test]
    fn footer_describes_escape_and_only_offers_drawer_navigation_with_rows() {
        let choosing = |options, review| AnswerMode::Choosing { options, review };
        for mode in [
            AnswerMode::Idle,
            AnswerMode::Offered,
            choosing(true, false),
            AnswerMode::Typing { review: false },
        ] {
            assert_eq!(drawer_hint(false, false, mode), None);
            assert_eq!(drawer_hint(false, true, mode), None);
            assert_eq!(drawer_hint(true, false, mode), Some("Esc: Close drawer"));
        }
        let open = drawer_hint(true, true, AnswerMode::Idle).unwrap();
        assert!(open.starts_with("Esc: Close drawer"));
        assert!(open.contains("↑/↓") && open.contains("Enter"));
        assert!(!open.contains("Clear selection") && !open.contains("Answer"));
        let offered = drawer_hint(true, true, AnswerMode::Offered).unwrap();
        assert!(offered.starts_with(open) && offered.ends_with("A: Answer"));
        // Composing, Esc drops the answer, then goes back. Enter sends, or for a question that
        // changed, keeps the answer for it.
        for (mode, esc, enter) in [
            (choosing(true, false), "Esc: Cancel answer", "Enter: Send"),
            (choosing(false, false), "Esc: Cancel answer", "Enter: Send"),
            (
                choosing(true, true),
                "Esc: Cancel answer",
                "Enter: Keep answer",
            ),
            (
                choosing(false, true),
                "Esc: Cancel answer",
                "Enter: Keep answer",
            ),
            (
                AnswerMode::Typing { review: false },
                "Esc: Back",
                "Enter: Send",
            ),
            (
                AnswerMode::Typing { review: true },
                "Esc: Back",
                "Enter: Keep answer",
            ),
        ] {
            let hint = drawer_hint(true, true, mode).unwrap();
            assert!(hint.starts_with(esc) && hint.contains(enter), "{hint}");
        }
        // Keys left with an ask that closed only go back to the drawer, with asks left or none.
        for has_asks in [true, false] {
            let hint = drawer_hint(true, has_asks, AnswerMode::Orphaned).unwrap();
            assert!(
                hint.starts_with("Esc: Back") && !hint.contains("Enter"),
                "{hint}"
            );
        }
    }

    #[test]
    fn drawer_focus_wraps_and_follows_ids_as_open_asks_change() {
        let mut asks = vec![ask("a", None), ask("b", None), ask("c", None)];
        assert_eq!(drawer_index(&asks, None, 0), Some(0));
        let next = step_ask(&asks, Some("a"), false).unwrap();
        let cursor = asks[next].id.clone();
        assert_eq!(cursor, "b");
        assert_eq!(step_ask(&asks, Some("a"), true), Some(2));
        assert_eq!(step_ask(&asks, Some("c"), false), Some(0));

        asks.remove(0);
        asks.insert(1, ask("d", None));
        assert_eq!(drawer_index(&asks, Some(&cursor), 1), Some(0));
        assert_eq!(step_ask(&asks, Some(&cursor), false), Some(1));

        asks.remove(0);
        let fallback = drawer_index(&asks, Some(&cursor), 0).unwrap();
        assert_eq!(asks[fallback].id, "d");
        assert_eq!(drawer_index(&[], Some(&cursor), 0), None);
    }

    #[test]
    fn a_resolved_highlight_leaves_its_row_highlighted_clamped_to_the_list() {
        let mut asks = vec![
            ask("a", None),
            ask("b", None),
            ask("c", None),
            ask("d", None),
        ];
        // As in `install`: the row the cursor held in the list being replaced.
        let mut cursor = asks[2].id.clone();
        let mut row = ask_index(&asks, Some(&cursor)).unwrap();
        for (resolved, expected) in [("a", "c"), ("c", "d"), ("d", "b"), ("b", "")] {
            asks.retain(|ask| ask.id != resolved);
            let focus = drawer_index(&asks, Some(&cursor), row);
            assert_eq!(focus.map_or("", |index| asks[index].id.as_str()), expected);
            if let Some(index) = focus {
                (cursor, row) = (asks[index].id.clone(), index);
            }
        }
        // Rows that arrive after the list emptied start at the top.
        assert_eq!(drawer_index(&[ask("e", None)], Some(&cursor), 0), Some(0));
    }

    #[test]
    fn shortcuts_ignore_modifier_chords_but_keep_shift_n() {
        use gpui::Keystroke;
        for chord in [
            "ctrl-n",
            "ctrl-shift-n",
            "alt-shift-n",
            "cmd-shift-n",
            "alt-h",
            "cmd-q",
            "super-r",
            "ctrl-j",
            "alt-k",
            "cmd-1",
            "ctrl-home",
            "alt-enter",
            "cmd-up",
            "ctrl-down",
            "alt-escape",
            "shift-q",
            "shift-h",
            "shift-r",
            "shift-j",
            "shift-k",
            "shift-1",
            "shift-home",
            "shift-enter",
            "shift-up",
            "shift-down",
            "shift-left",
            "shift-escape",
            "shift-space",
            "Q",
        ] {
            assert_eq!(shortcut(&Keystroke::parse(chord).unwrap()), None, "{chord}");
        }
        for key in [
            "h", "n", "r", "j", "k", "1", "4", "q", "home", "enter", "up", "down", "escape",
        ] {
            assert_eq!(shortcut(&Keystroke::parse(key).unwrap()), Some(key));
        }
        for previous in ["shift-n", "N"] {
            let previous = Keystroke::parse(previous).unwrap();
            assert_eq!(shortcut(&previous), Some("n"));
            assert!(previous.modifiers.shift);
        }
        // macOS reports arrow keys with Fn held.
        assert_eq!(
            shortcut(&Keystroke::parse("fn-down").unwrap()),
            Some("down")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn move_cancels_a_held_body_drag_without_sending_browser_input() {
        use gpui::{KeyDownEvent, Keystroke, Modifiers, point};

        browser_tiles::tests::with_page(|cx, handle, events| {
            handle.update(cx, |viewer, window, cx| {
                viewer.scene.as_mut().unwrap().opening = Some("opening".into());
                viewer.set_tool(Tool::Move);
                let object = &viewer.scene.as_ref().unwrap().objects[0];
                let original = object.frame;
                let press = MouseDownEvent {
                    button: MouseButton::Left, position: point(px(140.), px(100.)),
                    modifiers: Modifiers::default(), click_count: 1, first_mouse: false,
                };
                viewer.press_board(&press, xy(press.position), window, cx);
                let Some(Drag::Object(gesture)) = &mut viewer.drag else { panic!("body drag did not start") };
                gesture.motion([160., 115.]);
                let object = &viewer.scene.as_ref().unwrap().objects[0];
                assert_eq!(gesture.shown(object, original).x, original.x + 20.);
                assert_eq!(gesture.shown(object, original).y, original.y + 15.);

                viewer.key_down(&KeyDownEvent {
                    native_key_code: None,
                    keystroke: Keystroke::parse("escape").unwrap(),
                    is_held: false, prefer_character_input: false,
                }, window, cx);
                viewer.release_drag(&MouseUpEvent {
                    button: MouseButton::Left, position: point(px(160.), px(115.)),
                    modifiers: Modifiers::default(), click_count: 1,
                }, window, cx);

                assert_eq!(viewer.tool, Tool::Select);
                assert!(viewer.drag.is_none() && viewer.edits.preview().is_none() && !viewer.edits.busy());
                assert_eq!(viewer.scene.as_ref().unwrap().objects[0].frame, original);
                assert_eq!(viewer.selection.single(), Some("obj_page"));
                assert!(viewer.browsers.typing(viewer.selection.single()));
                assert!(events.try_recv().is_err());
            }).unwrap();
        });
    }

    #[test]
    fn rectangle_does_not_claim_retry_or_a_read_only_board() {
        let board = Some(Scene::from_snapshot(BoardSnapshot {
            board: "brd_fixture".into(),
            root: "/fixture".into(),
            revision: 1,
            closed: false,
            opening: Some("opening".into()),
            merged: vec![],
            terminal_home: None,
            composer_receipts: Vec::new(),
            attention: Vec::new(),
            objects: vec![],
        }));
        let key = gpui::Keystroke::parse("r").unwrap();
        for (state, retry) in [
            (Availability::Live, false),
            (Availability::Captured, false),
            (Availability::Closed, false),
            (Availability::Switching, false),
            (Availability::Disconnected("lost link".into()), true),
            (Availability::Unavailable("missing board".into()), true),
            (Availability::EmptyHost, true),
        ] {
            let writable = editable(&state, &board).is_some();
            assert_eq!(
                app_menu::tool(Action::Rectangle, writable),
                matches!(state, Availability::Live).then_some(Tool::Shape(ShapeTool::Rect))
            );
            assert_eq!(state.retries() && shortcut(&key) == Some("r"), retry);
        }
    }

    #[test]
    fn cycling_asks_wraps_and_only_moves_the_camera_for_drawable_asks() {
        let frame = Frame {
            x: 800.,
            y: -500.,
            w: 460.,
            h: 300.,
        };
        let asks = [ask("drawable", Some(frame)), ask("off-canvas", None)];
        let mut selection = Selection::default();
        selection.select("not-an-ask");
        let mut camera = Camera::default();
        assert_eq!(step_ask(&[], selection.single(), false), None);
        assert_eq!(step_ask(&[], selection.single(), true), None);
        assert_eq!(step_ask(&asks, selection.single(), true), Some(1));

        // Next selects the first ask, then the off-canvas one; previous jumps back.
        for drawer in [false, true] {
            selection.clear();
            let viewport = canvas(960., 660., drawer, FOOTER);
            for (previous, expected) in [
                (false, "drawable"),
                (false, "off-canvas"),
                (true, "drawable"),
            ] {
                let index = step_ask(&asks, selection.single(), previous).unwrap();
                let offset = camera.offset;
                select_ask(&asks[index], &mut selection, &mut camera, viewport);
                assert_eq!(selection.single(), Some(expected));
                if expected == "drawable" {
                    assert_eq!(center(camera.screen_frame(frame)), center(viewport));
                } else {
                    assert_eq!(camera.offset, offset);
                }
            }
        }
    }

    #[test]
    fn stale_scene_badges_distinguish_close_conflict_and_disconnect() {
        let scene = Scene::from_snapshot(BoardSnapshot {
            board: "brd_fixture".into(),
            root: "/fixture".into(),
            revision: 12,
            closed: false,
            opening: None,
            merged: vec![],
            terminal_home: None,
            composer_receipts: Vec::new(),
            attention: Vec::new(),
            objects: vec![],
        });
        for (state, text) in [
            (Availability::Closed, "Stale: board closed"),
            (
                Availability::Unavailable("board is closing".into()),
                "Stale: board unavailable · R: Retry",
            ),
            (
                Availability::Disconnected("socket closed".into()),
                "Stale: disconnected · R: Retry",
            ),
        ] {
            assert_eq!(state.badge(Some(&scene)), (text, STALE));
        }
    }

    #[test]
    fn jumping_to_an_ask_centers_it_left_of_the_open_drawer() {
        let ask = Frame {
            x: 2000.,
            y: -500.,
            w: 460.,
            h: 300.,
        };
        assert_eq!(canvas(960., 660., false, FOOTER).w, 960.);
        let visible = canvas(960., 660., true, FOOTER);
        assert_eq!(
            visible,
            Frame {
                x: 0.,
                y: 0.,
                w: 660.,
                h: 616.
            }
        );
        let mut camera = Camera::default();
        camera.zoom_to(0.25, [100., 100.]);
        camera.center_on(ask, visible);
        assert_eq!(camera.zoom(), 0.25);
        assert_eq!(center(camera.screen_frame(ask)), [330., 308.]);
    }

    #[test]
    fn narrow_drawer_uses_only_the_window_width_and_keeps_camera_finite() {
        let width = 240.;
        let mut work = work_panel::Work::default();
        assert_eq!(work.width(width), 0.);
        work.open = true;
        assert_eq!(work.width(width), width);
        let visible = canvas(width, 660., true, FOOTER);
        assert_eq!(visible.w, 0.);
        assert_eq!(canvas(width, 660., false, FOOTER).w, width);
        let frame = Frame {
            x: -800.,
            y: 500.,
            w: 120.,
            h: 90.,
        };
        let mut camera = Camera::default();
        camera.fit(frame, visible);
        select_ask(
            &ask("narrow", Some(frame)),
            &mut Selection::default(),
            &mut camera,
            visible,
        );
        assert_eq!(camera.zoom(), 1.);
        assert_eq!(center(camera.screen_frame(frame)), [0., 308.]);
    }

    fn near(a: [f32; 2], b: [f32; 2]) -> bool {
        (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01
    }

    fn at(frame: [f64; 4]) -> Frame {
        let [x, y, w, h] = frame;
        Frame { x, y, w, h }
    }

    #[test]
    fn an_arrows_head_points_along_its_last_segment() {
        // Down and to the right, at 100%: from (100, 50) to (300, 150) on the board.
        let frame = at([100., 50., 200., 100.]);
        let path = [[100., 50.], [300., 150.]];
        let art = arrow_art(frame, &path, 1.).unwrap();
        let [a, tip, b] = art.head.unwrap();
        assert!(near(tip, [200., 100.]));
        // Both strokes are as long, and lie evenly on the two sides of the line, behind the tip.
        let along = [2. / 5_f32.sqrt(), 1. / 5_f32.sqrt()];
        for (end, side) in [(a, 1.), (b, -1.)] {
            let stroke = [tip[0] - end[0], tip[1] - end[1]];
            assert!((stroke[0].hypot(stroke[1]) - ARROW_HEAD).abs() < 0.01);
            assert!((stroke[0] * along[0] + stroke[1] * along[1] - ARROW_HEAD * HEAD_SPREAD.cos()).abs() < 0.01);
            assert!((side * (stroke[0] * along[1] - stroke[1] * along[0]) - ARROW_HEAD * HEAD_SPREAD.sin()).abs() < 0.01);
        }
        assert!(near(art.line[0], [0., 0.]) && near(art.line[1], tip));
        // Pointing the other way mirrors it.
        let back = arrow_art(frame, &[[300., 150.], [100., 50.]], 1.).unwrap();
        assert!(near(back.head.unwrap()[1], [0., 0.]));
    }

    #[test]
    fn a_head_is_as_large_as_the_board_shows_it() {
        let frame = at([0., 0., 400., 150.]);
        for zoom in [0.25, 1., 2.] {
            let [end, tip, _] = arrow_art(frame, &[[0., 0.], [400., 150.]], zoom).unwrap().head.unwrap();
            assert!(((tip[0] - end[0]).hypot(tip[1] - end[1]) - ARROW_HEAD * zoom as f32).abs() < 0.01);
        }
    }

    #[test]
    fn a_caption_sits_on_its_arrows_longest_segment() {
        // Segments of 100, 150, and 300 px.
        let jog = [[0., 0.], [100., 0.], [100., 150.], [400., 150.]];
        let [left, top, w, h] = chip_spot(at([0., 0., 400., 150.]), &jog, [60., 20.]).unwrap();
        assert!(near([left + w / 2., top + h / 2.], [250., 150.]));
        // A route whose segments are all short has no room for one.
        assert_eq!(chip_spot(at([0., 0., 40., 20.]), &[[0., 0.], [40., 20.]], [60., 20.]), None);
    }

    /// Whether `point` lies inside `[left, top, width, height]`, or within `margin` of it.
    fn covers([left, top, w, h]: [f32; 4], [x, y]: [f32; 2], margin: f32) -> bool {
        x > left - margin && x < left + w + margin && y > top - margin && y < top + h + margin
    }

    #[test]
    fn a_long_caption_has_room_for_all_of_its_text() {
        assert_eq!(chip_size("charge"), [63., 20.]);
        assert_eq!(chip_size("sends the order to the bank once the buyer has paid"), [220.5, 38.]);
        assert_eq!(chip_size(&"a".repeat(60)), [235.5, 56.]);
        assert_eq!(chip_size("one\ntwo"), [40.5, 38.]);
    }

    #[test]
    fn a_caption_never_covers_its_arrows_head_or_tail() {
        let size = chip_size("describes dependency");
        // Two 64 px arrows, one each way, too short for the chip on their line: it sits above
        // them, 6 px off, so that each shows its head and the two differ.
        let level = at([0., 100., 64., 0.]);
        let mut tips = vec![];
        for path in [[[0., 100.], [64., 100.]], [[64., 100.], [0., 100.]]] {
            let art = arrow_art(level, &path, 1.).unwrap();
            let chip = chip_spot(level, &path, size).unwrap();
            assert!(near(
                [chip[1] + chip[3], chip[0] + chip[2] / 2.],
                [-6., 32.]
            ));
            for point in art.head.unwrap().into_iter().chain([art.line[0]]) {
                assert!(
                    !covers(chip, point, 0.5),
                    "{path:?}: {point:?} under {chip:?}"
                );
            }
            tips.push(art.head.unwrap()[0]);
        }
        assert_ne!(tips[0], tips[1]);
        // A long arrow keeps its chip on its line, clear of its tip and its tail.
        let long = chip_spot(at([0., 0., 400., 0.]), &[[0., 0.], [400., 0.]], size).unwrap();
        assert!(near(
            [long[0] + long[2] / 2., long[1] + long[3] / 2.],
            [200., 0.]
        ));
        assert!(!covers(long, [400., 0.], 12.) && !covers(long, [0., 0.], 6.));
        // Slanted and short, the chip's nearest corner is 6 px off the line, above it.
        let slant = chip_spot(at([0., 0., 40., 40.]), &[[0., 0.], [40., 40.]], size).unwrap();
        let corner = [slant[0], slant[1] + slant[3]];
        assert!(((corner[0] - corner[1]) / 2_f32.sqrt() - CAPTION_CLEARANCE).abs() < 0.01);
        // Where the route crowds the chip on both sides, there is none.
        let crowded = [[0., 20.], [0., 10.], [64., 10.], [64., 0.]];
        assert_eq!(chip_spot(at([0., 0., 64., 20.]), &crowded, size), None);
    }

    #[test]
    fn a_chip_past_its_arrows_frame_keeps_the_arrow_painted() {
        let snapshot = json!({
            "board": "brd_fixture", "root": "/fixture", "revision": 1,
            "objects": [{
                "id": "obj_down", "type": "arrow", "z": 1, "rev": 1,
                "frame": {"x": 972, "y": 100, "w": 0, "h": 200},
                "props": {"from": {"point": [972, 100]}, "to": {"point": [972, 300]},
                    "label": "describes dependency"},
            }],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let arrow = &scene.objects[0];
        let frame = arrow.drawable_frame().unwrap();
        let view = PaintBounds::viewport(Camera::default(), canvas(960., 704., false, FOOTER)).unwrap();
        let paints = paints_in(Some(view));
        assert_eq!(BoardView::new(&scene.objects).candidates(&scene.objects, view, None, None), [0]);
        // Just past the right edge of a 960 px view, with room for a head, the line is out of
        // view but its chip, centered on it, is not.
        assert!(!paints(frame));
        assert!(shows(arrow, frame, &paints));
    }

    #[test]
    fn a_text_shape_shows_only_the_whole_lines_its_frame_holds() {
        let text: Vec<Box<str>> = ["HIDDEN"].map(Box::from).into();
        // At 100%, a line of the 20 px font is 24 px tall, so a 5 px frame shows no text.
        assert!(text_block(&text, 1., at([0., 0., 120., 5.]), 1., INK).is_none());
        assert!(text_block(&text, 1., at([0., 0., 120., 23.9]), 1., INK).is_none());
        assert!(text_block(&text, 1., at([0., 0., 120., 24.]), 1., INK).is_some());
        assert!(text_block(&text, 0.5, at([0., 0., 120., 11.9]), 1., INK).is_none());
        assert!(text_block(&text, 0.5, at([0., 0., 120., 12.]), 1., INK).is_some());
    }

    #[test]
    fn a_head_never_outgrows_a_short_last_segment_or_points_nowhere() {
        let frame = at([0., 0., 100., 100.]);
        let short = [[0., 0.], [0., 100.], [5., 100.]];
        let [end, tip, _] = arrow_art(frame, &short, 1.).unwrap().head.unwrap();
        assert!(near(tip, [5., 100.]));
        // Half of the 5 px segment long, not 12.
        assert!(((tip[0] - end[0]).hypot(tip[1] - end[1]) - 2.5).abs() < 0.01, "{end:?}");
        // No direction, no head: a route of one point, or a segment of no length.
        assert_eq!(arrow_art(frame, &[[3., 3.]], 1.), None);
        assert_eq!(arrow_art(frame, &[[3., 3.], [3., 3.]], 1.).unwrap().head, None);
        assert_eq!(arrowhead([0., 0.], [0., 0.], 12.), None);
        assert_eq!(arrowhead([0., 0.], [5., 0.], 0.), None);
    }

    #[test]
    fn body_rows_are_the_whole_rows_under_the_header_and_inside_the_edge() {
        for zoom in [BODY_ZOOM, 0.5, 0.75, 1., 2.] {
            for rows in 1..=BODY_ROWS {
                // The header, the gap, the rows, and both edges, which are 1 px at every zoom.
                let height = 1. + (TILE_HEADER + PREVIEW_GAP + PREVIEW_LINE * rows as f64) * zoom + 1.;
                assert_eq!(body_rows(height, zoom), rows, "{zoom}");
                assert_eq!(body_rows(height - 0.5, zoom), (rows - 1).max(1), "{zoom}");
                // The least tile that shows a preview holds exactly one row.
                let shows = |h| bodied(Frame { x: 0., y: 0., w: 200., h }, zoom);
                assert!(shows(height) && shows(height - 0.5) == (rows > 1), "{zoom}");
            }
            assert_eq!(body_rows(1e9, zoom), BODY_ROWS);
        }
    }

    #[test]
    fn a_tile_without_its_content_names_it_but_a_users_blank_note_draws_nothing() {
        let tile = |id, kind, props: serde_json::Value, by: &str| {
            json!({
                "id": id, "type": kind, "z": 1, "rev": 1,
                "frame": {"x": 0, "y": 0, "w": 200, "h": 120}, "props": props,
                "createdBy": if by == "agent" { json!({"kind": "agent", "tile": "obj_term"}) } else { json!({"kind": by}) },
            })
        };
        let snapshot = json!({
            "board": "brd_fixture", "root": "/fixture", "revision": 1,
            "objects": [
                tile("obj_blank", "note", json!({"markdown": "```\n\n\n```"}), "user"),
                tile("obj_agent_fence", "note", json!({"markdown": "```\n\n\n```"}), "agent"),
                tile("obj_word", "note", json!({"markdown": "note"}), "agent"),
                tile("obj_empty", "note", json!({"markdown": ""}), "user"),
                tile("obj_spaces", "note", json!({"markdown": " \n\t"}), "user"),
                tile("obj_term", "terminal", json!({}), "user"),
                tile("obj_src", "image", json!({"src": "chart.png", "caption": "Chart"}), "agent"),
                tile("obj_blank_path", "image", json!({"path": " \t"}), "agent"),
                tile("obj_number_path", "image", json!({"title": "Numbered", "path": 7}), "agent"),
            ],
        });
        let scene = Scene::from_snapshot(serde_json::from_str(&snapshot.to_string()).unwrap());
        let find = |id: &str| scene.objects.iter().find(|object| object.id == id).unwrap();
        // A note shows its Markdown, and so nothing where that shows nothing: a fence left blank on
        // purpose, or a note the viewer saved with just a title.
        for id in ["obj_blank", "obj_agent_fence", "obj_empty", "obj_spaces"] {
            let object = find(id);
            assert_eq!((object.problem(), object.body(), placeholder(object)), (None, None, None), "{id}");
        }
        assert_eq!(find("obj_word").body().unwrap().lines[..], [Box::<str>::from("note")]);
        assert_eq!(placeholder(find("obj_term")), Some("terminal"));
        // An image without a path reads nothing.
        for id in ["obj_src", "obj_blank_path", "obj_number_path"] {
            assert_eq!((find(id).media_path.as_deref(), find(id).problem()), (None, Some(easl_desktop::Problem::NoImagePath)), "{id}");
        }
    }

    #[test]
    fn a_shape_label_takes_only_the_rows_and_width_inside_its_shape() {
        let text: Vec<Box<str>> = ["a", "b", "c", "d"].map(Box::from).into();
        let frame = at([0., 0., 200., 40.]);
        // 40 px less 8 px of padding is two rows; an ellipse takes 15% off each side besides.
        assert!(shape_label(&text, frame, 1., false, INK).is_some());
        assert!(shape_label(&text, at([0., 0., 200., 16.]), 1., false, INK).is_none());
        assert!(shape_label(&text, at([0., 0., 200., 24.]), 1., true, INK).is_none());
        assert!(shape_label(&text, at([0., 0., 40., 100.]), 1., false, INK).is_some());
        assert!(shape_label(&text, at([0., 0., 39., 100.]), 1., false, INK).is_none());
        assert!(shape_label(&text, at([0., 0., 22., 100.]), 1., true, INK).is_none());
        assert!(shape_label(&text, at([0., 0., 90., 100.]), 1., true, INK).is_some());
        assert!(shape_label(&text, at([0., 0., f64::MAX, f64::MAX]), 1., false, INK).is_some());
    }

    #[test]
    fn slash_opens_find_and_i_or_enter_inspect_unless_held() {
        let key = |text| gpui::Keystroke::parse(text).unwrap();
        for (text, drawer, opened) in [
            ("/", false, Some(Opens::Find)),
            ("/", true, Some(Opens::Find)),
            ("i", false, Some(Opens::Inspector)),
            ("i", true, Some(Opens::Inspector)),
            ("enter", false, Some(Opens::Inspector)),
            // With the drawer open, Enter selects its highlighted ask.
            ("enter", true, None),
            ("shift-i", false, None),
            ("ctrl-i", false, None),
            ("alt-enter", false, None),
            ("shift-enter", false, None),
            ("f", false, None),
            ("shift-/", false, None),
            ("b", false, None),
        ] {
            assert_eq!(opens(&key(text), false, drawer), opened, "{text}");
            // A key held down, or Enter that X11 repeats as a press, opens nothing.
            assert_eq!(opens(&key(text), true, drawer), None, "{text} held");
        }
    }

    #[test]
    fn a_jump_centers_what_shows_its_title_and_fits_what_does_not() {
        let viewport = canvas(960., 660., true, FOOTER);
        let centered = |camera: Camera, frame| {
            let [x, y] = center(camera.screen_frame(frame));
            let [cx, cy] = center(viewport);
            (x - cx).abs() < 1e-6 && (y - cy).abs() < 1e-6
        };
        let tile = Frame {
            x: 4000.,
            y: 3000.,
            w: 300.,
            h: 200.,
        };
        // Too small for its title at 10%, the tile is fitted, at 100% at most.
        let mut camera = Camera::default();
        camera.zoom_to(0.1, [0., 0.]);
        focus(&mut camera, tile, viewport);
        assert_eq!(camera.zoom(), 1.);
        assert!(centered(camera, tile));
        // At 50% it shows its title and fits: the jump keeps the zoom.
        camera.zoom_to(0.5, [0., 0.]);
        camera.pan([-900., 700.]);
        focus(&mut camera, tile, viewport);
        assert_eq!(camera.zoom(), 0.5);
        assert!(centered(camera, tile));
        // A group too wide for the canvas left of the drawer at 100% is fitted to it.
        let group = Frame {
            x: 0.,
            y: 0.,
            w: 3000.,
            h: 1200.,
        };
        camera.zoom_to(1., [0., 0.]);
        focus(&mut camera, group, viewport);
        assert_eq!(camera.zoom(), (viewport.w - 48.) / group.w);
        assert!(centered(camera, group));
    }

    #[test]
    fn a_jump_to_a_tall_tile_in_a_short_clear_viewport_frames_its_top_at_body_zoom() {
        let clear = Frame { x: 0., y: 162., w: 960., h: 294. };
        let home = Frame { x: 11880., y: 3930., w: 620., h: 1110. };
        for start in [0.12, 0.4, 0.75, 1.0] {
            let mut camera = Camera::default();
            camera.zoom_to(start, [0., 0.]);
            focus(&mut camera, home, clear);
            assert!(camera.zoom() >= BODY_ZOOM, "start={start} zoom={}", camera.zoom());
            let shown = camera.screen_frame(home);
            assert!(shown.y >= clear.y + 19.9, "start={start} shown={shown:?} clear={clear:?}");
            assert!(shown.y + 180. * camera.zoom() <= clear.y + clear.h, "top links clipped: start={start} shown={shown:?}");
        }
    }
}
