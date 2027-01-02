use super::app_menu::{commands, scroll_cue};
use super::settings_window::{Tab, dialog};
use super::{RETRY_KEY, Viewer, chrome_heading, connect::button, list_row, modal};
use crate::{palette::{ERROR, HAIRLINE, HIGHLIGHT, MUTED, rgb}, settings};
use gpui::{
    Context, Div, Keystroke, Modifiers, MouseButton, MouseDownEvent, ScrollHandle, div, prelude::*,
    px, };
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(test)]
use std::fs;

const MAC: bool = cfg!(target_os = "macos");
const PLAIN: Modifiers = Modifiers {
    control: false,
    alt: false,
    shift: false,
    platform: false,
    function: false,
};
const PRIMARY: Modifiers = Modifiers {
    control: !MAC,
    platform: MAC,
    ..PLAIN
};
const PRIMARY_ALT: Modifiers = Modifiers { alt: true, ..PRIMARY };
const PRIMARY_SHIFT: Modifiers = Modifiers {
    shift: true,
    ..PRIMARY
};
const CONTROL_COMMAND: Modifiers = Modifiers { control: true, platform: true, ..PLAIN };
// A tiling desktop takes Super for itself, so a tile's zoom is the board's with Alt there, as it is
// with the wheel.
const TILE_ZOOM: Modifiers = if MAC { CONTROL_COMMAND } else { PRIMARY_ALT };
// Keep Command and Control distinct when mapping ⌃⌥⌘ to non-Mac keyboards.
const THREE: Modifiers = Modifiers {
    control: true,
    alt: true,
    platform: true,
    ..PLAIN
};
const HYPER: Modifiers = Modifiers { shift: true, ..THREE };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Binding<K> {
    key: K,
    modifiers: Modifiers,
}

fn event_modifiers(key: &str, mut modifiers: Modifiers, macos: bool) -> Modifiers {
    if macos && matches!(key, "left" | "right" | "up" | "down") {
        modifiers.function = false;
    }
    modifiers
}

fn bracket_key<'a>(key: &'a str, modifiers: &mut Modifiers) -> &'a str {
    if !modifiers.shift {
        return key;
    }
    let symbol = match key {
        "[" | "{" => "{",
        "]" | "}" => "}",
        _ => return key,
    };
    // GPUI on X11 and macOS reports the shifted symbol without Shift.
    modifiers.shift = false;
    symbol
}

#[cfg(all(test, target_os = "linux"))]
impl Shortcuts {
    pub(super) fn rebind_for_test(&mut self, action: Action, stroke: &Keystroke) {
        let chord = binding(stroke.key.as_str(), stroke.modifiers);
        action.validate(Some(chord)).unwrap();
        let mut overrides = self.overrides().clone();
        set(&mut overrides, action, Some(chord.own()));
        self.baseline = Baseline::Present(Arc::new(overrides));
    }
}

fn binding<K>(key: K, modifiers: Modifiers) -> Binding<K> {
    Binding { key, modifiers }
}

impl Binding<String> {
    fn borrow(&self) -> Binding<&str> {
        binding(self.key.as_str(), self.modifiers)
    }
}

impl Binding<&str> {
    fn own(self) -> Binding<String> {
        binding(self.key.to_owned(), self.modifiers)
    }

    fn display(self) -> String {
        let m = self.modifiers;
        let mut text = String::new();
        for (down, mac, other) in [
            (m.control, "⌃", "Ctrl+"),
            (m.alt, "⌥", "Alt+"),
            (m.shift, "⇧", "Shift+"),
            (
                m.platform,
                "⌘",
                if cfg!(windows) { "Win+" } else { "Super+" },
            ),
        ] {
            if down {
                text.push_str(if MAC { mac } else { other });
            }
        }
        match self.key {
            "backspace" => text.push_str(if MAC { "⌫" } else { "Backspace" }),
            "escape" => text.push_str(if MAC { "⎋" } else { "Esc" }),
            "enter" => text.push_str(if MAC { "↩" } else { "Enter" }),
            "tab" => text.push_str(if MAC { "⇥" } else { "Tab" }),
            "delete" => text.push_str("Delete"),
            "space" => text.push_str("Space"),
            "home" => text.push_str("Home"),
            "end" => text.push_str("End"),
            "pageup" => text.push_str("Page Up"),
            "pagedown" => text.push_str("Page Down"),
            "insert" => text.push_str("Insert"),
            "up" => text.push('↑'),
            "down" => text.push('↓'),
            "left" => text.push('←'),
            "right" => text.push('→'),
            // What it takes to type them.
            "{" if !MAC => text.push_str("Shift+["),
            "}" if !MAC => text.push_str("Shift+]"),
            key => text.extend(key.chars().flat_map(char::to_uppercase)),
        }
        text
    }
}

// Keep the ID alongside the label and default; the IDs match the Swift client where applicable.
macro_rules! actions {
    ($($action:ident => ($id:literal, $label:literal, $default:expr);)+) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        pub(crate) enum Action { $($action),+ }

        impl Action {
            pub(super) const ALL: &[Self] = &[$(Self::$action),+];

            fn id(self) -> &'static str {
                match self { $(Self::$action => $id),+ }
            }

            pub(super) fn from_id(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$action),)+ _ => None }
            }

            pub(super) fn names() -> easl_desktop::mods::Commands {
                Self::ALL.iter().map(|action| (action.id(), action.label())).collect()
            }

            pub(crate) fn label(self) -> &'static str {
                match self { $(Self::$action => $label),+ }
            }

            fn default_binding(self) -> Option<Binding<&'static str>> {
                match self { $(Self::$action => $default),+ }
            }
        }
    };
}

actions! {
    Settings => ("showSettings", "Settings…", Some(binding(",", PRIMARY)));
    CheckForUpdates => ("checkForUpdates", "Check for Updates…", None);
    ClearBrowsingData => ("clearBrowsingData", "Clear Browsing Data…", None);
    Quit => ("terminate", "Quit easl", Some(binding("q", PRIMARY)));
    NewBoard => ("newBoard", "New Board…", Some(if MAC { binding("t", THREE) } else { binding("n", PRIMARY_ALT) }));
    OpenBoardFolder => ("openBoardFolder", "Open Board Folder…", Some(binding("o", PRIMARY_ALT)));
    NewTerminal => ("newTerminal", "New Terminal", Some(binding("t", PRIMARY)));
    NewNote => ("newNote", "New Note", Some(binding("n", PRIMARY)));
    NewBrowser => ("newBrowserTile", "New Browser Tile…", Some(binding("b", PRIMARY_SHIFT)));
    NewHtml => ("newHtmlTile", "New HTML Tile", Some(binding("h", PRIMARY_SHIFT)));
    OpenFileAsCode => ("openCodeTile", "Open File…", Some(binding("o", PRIMARY)));
    ReviewChanges => ("reviewChanges", "Review Changes", Some(binding("r", PRIMARY_SHIFT)));
    ReviewBranch => ("reviewBranch", "Review Branch", Some(binding("r", THREE)));
    SaveAsPng => ("saveAsPNG", "Save as PNG…", Some(binding("e", PRIMARY_SHIFT)));
    SaveNoteMarkdown => ("saveNoteAsMarkdown", "Save Note as Markdown…", None);
    OpenPageInBrowser => ("openPageInBrowser", "Open Page in Browser", None);
    SavePagePdf => ("savePageAsPDF", "Save Page as PDF…", None);
    CloseTile => ("closeSelection", "Close Tile", Some(binding("w", PRIMARY)));
    CloseBoard => ("closeBoard", "Close Board", None);
    // Elsewhere that chord closes a tile, as in a terminal, and Quit closes the window.
    Close => ("performClose", "Close Window", if MAC { Some(binding("w", PRIMARY_SHIFT)) } else { None });
    WritePrompt => ("focusComposer", "Write Prompt", Some(binding("i", PRIMARY)));
    Undo => ("undoCanvas", "Undo", Some(binding("z", PRIMARY)));
    Redo => ("redoCanvas", "Redo", Some(binding("z", PRIMARY_SHIFT)));
    Copy => ("copy", "Copy", Some(binding("c", PRIMARY)));
    CopyAsImage => ("copyAsImage", "Copy as Image", Some(binding("c", PRIMARY_SHIFT)));
    CopyNoteMarkdown => ("copyNoteAsMarkdown", "Copy Note as Markdown", None);
    Paste => ("paste", "Paste", Some(binding("v", PRIMARY)));
    SelectAll => ("selectAll", "Select All", Some(binding("a", PRIMARY)));
    Find => ("findInPage", "Find Tiles…", Some(binding("f", PRIMARY)));
    Delete => ("deleteSelection", "Delete Selection", Some(binding("backspace", PRIMARY)));
    PasteMentions => ("pasteMentions", "Paste Mentions into Terminal", Some(binding("v", HYPER)));
    MentionCurrent => ("mentionCurrent", "Mention", Some(binding("m", PRIMARY_SHIFT)));
    RemoveLastMention => ("removeLastMention", "Remove Last Mention", Some(binding("m", Modifiers { alt: true, ..PRIMARY_SHIFT })));
    ClearMentions => ("clearMentions", "Clear Mentions", None);
    Duplicate => ("duplicateSelection", "Duplicate Selection", Some(binding("d", PRIMARY)));
    AlignLeft => ("alignLeft", "Align Left", None);
    AlignCenter => ("alignCenter", "Align Center", None);
    AlignRight => ("alignRight", "Align Right", None);
    AlignTop => ("alignTop", "Align Top", None);
    AlignMiddle => ("alignMiddle", "Align Middle", None);
    AlignBottom => ("alignBottom", "Align Bottom", None);
    DistributeHorizontally => ("distributeHorizontally", "Distribute Horizontally", None);
    DistributeVertically => ("distributeVertically", "Distribute Vertically", None);
    GoTo => ("showNavigator", "Go to…", Some(binding("p", PRIMARY)));
    GoToNextNeedsYou => ("goToNextNeedsYou", "Go to Next Needs-You", Some(binding("j", PRIMARY)));
    LeaveTile => ("leaveTile", "Leave Tile", Some(binding("escape", PRIMARY)));
    ActualSize => ("zoomToActual", "Actual Size", Some(binding("0", PRIMARY)));
    ZoomIn => ("zoomIn", "Zoom In", Some(binding("=", PRIMARY)));
    ZoomOut => ("zoomOut", "Zoom Out", Some(binding("-", PRIMARY)));
    ZoomFit => ("zoomToFit", "Zoom to Fit", Some(binding("9", PRIMARY)));
    AllowExpandedZoom => ("toggleBoardZoomPast100", "Allow Board Zoom Past 100%", None);
    AllowDiagonalBoardScrolling => ("toggleDiagonalBoardScrolling", "Allow Diagonal Board Scrolling", None);
    LassoSelection => ("toggleLassoSelection", "Lasso Selection", None);
    IncreaseChromeTextSize => ("increaseChromeText", "Increase Chrome Text Size", if MAC { Some(binding("=", PRIMARY_ALT)) } else { None });
    DecreaseChromeTextSize => ("decreaseChromeText", "Decrease Chrome Text Size", if MAC { Some(binding("-", PRIMARY_ALT)) } else { None });
    ResetChromeTextSize => ("resetChromeText", "Reset Chrome Text Size", if MAC { Some(binding("0", PRIMARY_ALT)) } else { None });
    Address => ("focusBrowserAddress", "Focus Browser Address", Some(binding("l", PRIMARY)));
    ReloadPage => ("reloadPage", "Reload Page", Some(binding("r", PRIMARY)));
    NavigateBack => ("navigateBack", "Back", Some(binding("[", PRIMARY)));
    NavigateForward => ("navigateForward", "Forward", Some(binding("]", PRIMARY)));
    StepLeft => ("stepLeft", "Step Left", Some(binding("left", PRIMARY_ALT)));
    StepRight => ("stepRight", "Step Right", Some(binding("right", PRIMARY_ALT)));
    StepUp => ("stepUp", "Step Up", Some(binding("up", PRIMARY_ALT)));
    StepDown => ("stepDown", "Step Down", Some(binding("down", PRIMARY_ALT)));
    PreviousTile => ("previousTile", "Previous Tile", Some(binding("left", HYPER)));
    NextTile => ("nextTile", "Next Tile", Some(binding("right", HYPER)));
    ZoomInToPreset => ("zoomInToPreset", "Zoom In to Preset", Some(binding("up", HYPER)));
    ZoomOutToPreset => ("zoomOutToPreset", "Zoom Out to Preset", Some(binding("down", HYPER)));
    ClearAttention => ("clearAttentionMarkers", "Clear Attention Markers", None);
    HideBoardChrome => ("toggleCanvasChrome", "Hide Board Chrome", Some(binding(if cfg!(target_os = "linux") { "y" } else { "t" }, PRIMARY_ALT)));
    ExitGroup => ("exitGroup", "Exit Group", None);
    OpenBoard => ("openBoard", "Open Board…", Some(binding("o", PRIMARY_SHIFT)));
    OpenRemote => ("openRemote", "Open Remote…", Some(binding("o", THREE)));
    Group => ("groupSelection", "Group", Some(binding("g", PRIMARY)));
    Ungroup => ("ungroupSelection", "Ungroup", Some(binding("g", PRIMARY_SHIFT)));
    BringToFront => ("bringToFront", "Bring to Front", Some(binding("}", PRIMARY)));
    SendToBack => ("sendToBack", "Send to Back", Some(binding("{", PRIMARY)));
    EnterGroup => ("enterGroup", "Enter Group", None);
    CopyObjectIDs => ("copyObjectIDs", "Copy Object ID", None);
    Select => ("selectTool", "Select", Some(binding("v", PLAIN)));
    Move => ("moveTool", "Move", Some(binding("m", PLAIN)));
    Rectangle => ("rectangleTool", "Rectangle", Some(binding(RETRY_KEY, PLAIN)));
    Ellipse => ("ellipseTool", "Ellipse", Some(binding("o", PLAIN)));
    Arrow => ("arrowTool", "Arrow", Some(binding("a", PLAIN)));
    Text => ("textTool", "Text", Some(binding("t", PLAIN)));
    Draw => ("drawTool", "Draw", Some(binding("p", PLAIN)));
    Inspect => ("inspect", "Inspect", None);
    FollowFiles => ("toggleFollowFiles", "Follow Files", None);
    ZoomContentIn => ("zoomContentIn", "Zoom Content In", Some(binding("=", TILE_ZOOM)));
    ZoomContentOut => ("zoomContentOut", "Zoom Content Out", Some(binding("-", TILE_ZOOM)));
    ResetContentZoom => ("zoomContent", "Reset Content Zoom", Some(binding("0", TILE_ZOOM)));
    GoToDefinition => ("goToDefinition", "Go to Definition", Some(binding("j", CONTROL_COMMAND)));
    OpenDefinitionInNewTile => ("openDefinitionInNewTile", "Open Definition in New Tile", Some(binding("j", THREE)));
    FindReferences => ("findReferences", "Find References", Some(binding("r", CONTROL_COMMAND)));
    ShowOutline => ("showOutline", "Outline", Some(binding("o", CONTROL_COMMAND)));
    EditHere => ("editHere", "Edit Here", None);
    Minimize => ("performMiniaturize", "Minimize", Some(binding("m", PRIMARY)));
}

impl Action {
    pub(super) fn walk_heading(self) -> Option<super::walkthrough::Heading> {
        use super::walkthrough::Heading;
        match self {
            Self::StepLeft => Some(Heading::Left),
            Self::StepRight => Some(Heading::Right),
            Self::StepUp => Some(Heading::Up),
            Self::StepDown => Some(Heading::Down),
            _ => None,
        }
    }

    pub(crate) fn is_drawing(self) -> bool {
        matches!(
            self,
            Self::Select | Self::Move | Self::Rectangle | Self::Ellipse | Self::Arrow | Self::Text | Self::Draw
        )
    }

    /// Whether its keys act while a terminal has the keyboard. Those of every other action type there.
    pub(super) fn acts_from_terminal(self) -> bool {
        self.walk_heading().is_some() || matches!(
            self,
            Self::GoTo | Self::WritePrompt | Self::LeaveTile
                | Self::GoToNextNeedsYou | Self::ClearAttention | Self::NavigateBack | Self::NavigateForward
                | Self::ZoomContentIn | Self::ZoomContentOut | Self::ResetContentZoom
                | Self::HideBoardChrome | Self::AllowDiagonalBoardScrolling | Self::LassoSelection
                | Self::IncreaseChromeTextSize | Self::DecreaseChromeTextSize | Self::ResetChromeTextSize
        ) || self.acts_from_tile() || matches!(self, Self::OpenFileAsCode | Self::OpenBoard)
    }

    /// Whether its keys also act while a page has the keyboard, which no browser hands to a page.
    pub(super) fn acts_from_tile(self) -> bool {
        matches!(self, Self::NewTerminal | Self::NewNote | Self::CloseTile) || self.goes_through_tiles()
            || MAC && self == Self::Quit
    }

    /// Whether its keys go through the tiles or their zoom levels, also as they are held.
    pub(super) fn goes_through_tiles(self) -> bool {
        matches!(self, Self::PreviousTile | Self::NextTile | Self::ZoomInToPreset | Self::ZoomOutToPreset)
    }

    /// A chord that works beside the default one: vim's keys for a step to another tile, the keys of a
    /// tile's zoom on a Mac, and those that a terminal leaves to the app, so that they mean the same on
    /// the board.
    fn second_binding(self) -> Option<Binding<&'static str>> {
        let (key, modifiers) = match self {
            Self::StepLeft => ("h", PRIMARY_ALT),
            Self::StepDown => ("j", PRIMARY_ALT),
            Self::StepUp => ("k", PRIMARY_ALT),
            Self::StepRight => ("l", PRIMARY_ALT),
            Self::ZoomContentIn => ("=", CONTROL_COMMAND),
            Self::ZoomContentOut => ("-", CONTROL_COMMAND),
            Self::ResetContentZoom => ("0", CONTROL_COMMAND),
            Self::NewTerminal => ("t", PRIMARY_SHIFT),
            Self::NewNote => ("n", PRIMARY_SHIFT),
            Self::CloseTile => ("w", PRIMARY_SHIFT),
            _ => return None,
        };
        (!MAC || self.walk_heading().is_some()).then_some(binding(key, modifiers))
    }

    fn validate(self, chord: Option<Binding<&str>>) -> Result<(), &'static str> {
        if self == Self::Address {
            return Err("The browser address shortcut cannot be changed.");
        }
        let Some(Binding { key, modifiers: m }) = chord else {
            return Ok(());
        };
        if m.function {
            return Err("The Fn modifier is not supported.");
        }
        let printable = printable(key);
        if !printable
            && !matches!(
                key,
                "backspace"
                    | "delete"
                    | "escape"
                    | "enter"
                    | "tab"
                    | "space"
                    | "left"
                    | "right"
                    | "up"
                    | "down"
                    | "home"
                    | "end"
                    | "pageup"
                    | "pagedown"
                    | "insert"
            )
            && function_key(key).is_none()
        {
            return Err("Choose a single key with modifiers, not a modifier by itself.");
        }
        if key == "l" && !m.alt && !m.shift && m.control != m.platform {
            return Err("This shortcut is reserved for the browser address field.");
        }
        if key == "[" && m == PRIMARY && self != Self::NavigateBack {
            return Err("This shortcut is reserved for Navigate Back.");
        }
        if m == PLAIN {
            if super::palette_shortcut(key, false).is_some() {
                return Err("This shortcut is reserved for Find or Inspect on the canvas.");
            }
            // R retries unavailable tiles before falling back to the default Rectangle tool.
            if key == RETRY_KEY && self != Self::Rectangle {
                return Err("This shortcut is reserved for retrying tiles.");
            }
        }
        if key == "enter" && m == PRIMARY {
            return Err("This shortcut is reserved for submitting and committing edits.");
        }
        if key == "escape"
            && m.shift
            && !m.alt
            && (MAC && m == PRIMARY_SHIFT || m.control && !m.platform)
        {
            return Err("This shortcut is reserved for leaving a terminal.");
        }
        if system_reserved(key, m)
            && ![self.default_binding(), self.second_binding()].contains(&chord)
        {
            return Err("This keyboard shortcut is reserved by the system.");
        }
        if !m.control && !m.alt && !m.platform {
            if !self.is_drawing() {
                return Err("Only drawing tools can use a plain key or Shift alone.");
            }
            if !printable {
                return Err("Drawing tools need a printable key when no other modifier is held.");
            }
        }
        Ok(())
    }
}

fn printable(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|c| {
        !c.is_control() && !c.is_whitespace() && !('\u{f700}'..='\u{f8ff}').contains(&c)
    }) && chars.next().is_none()
}

fn function_key(key: &str) -> Option<u8> {
    let number = key.strip_prefix('f')?;
    if number.starts_with('0') || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number
        .parse()
        .ok()
        .filter(|number| (1..=35).contains(number))
}

fn system_reserved(key: &str, m: Modifiers) -> bool {
    let arrow = matches!(key, "left" | "right" | "up" | "down");
    if MAC {
        (m.control && arrow)
            || (m.platform && matches!(key, "tab" | "space" | "`" | "~" | "?"))
            || (m.platform && m.shift && matches!(key, "3" | "4" | "5" | "6" | "/"))
            // GPUI reports the layout's shifted symbol without Shift on macOS.
            || (m.platform && matches!(key, "#" | "$" | "%" | "^"))
            || (m.platform && m.alt && (key == "escape" || arrow))
            || (m.platform && key == "q" && (m.control || m.shift) && !m.alt)
            || (m.platform && key == "h" && !m.shift && !m.control)
    } else {
        (m.alt && !m.control && !m.platform && matches!(key, "tab" | "escape" | "space" | "f4"))
            || (m.control && m.alt && !m.platform && matches!(key, "delete" | "backspace"))
            || (m.platform
                && !m.control
                && (arrow || matches!(key, "tab" | "space" | "d" | "e" | "l" | "r")))
            || (cfg!(target_os = "linux")
                && m.control
                && m.alt
                && !m.platform
                && (key == "t" || function_key(key).is_some_and(|n| n <= 12)))
    }
}

fn key_name(key: &str) -> Cow<'_, str> {
    let key = if key.chars().any(char::is_uppercase) {
        Cow::Owned(key.to_lowercase())
    } else {
        Cow::Borrowed(key)
    };
    Cow::Borrowed(match key.as_ref() {
        "esc" | "\x1b" => "escape",
        "return" | "\r" | "\n" => "enter",
        "del" | "\u{f728}" => "delete",
        "\x08" | "\x7f" => "backspace",
        " " => "space",
        "\t" => "tab",
        "pgup" | "page_up" => "pageup",
        "pgdn" | "page_down" => "pagedown",
        _ => return key,
    })
}

pub(super) type Overrides = BTreeMap<Action, Option<Binding<String>>>;

#[derive(Clone, Default)]
enum Baseline {
    #[default]
    Absent,
    Present(Arc<Overrides>),
    Recovery(Option<Arc<Overrides>>),
}

const BYTES: u64 = 1 << 20;

#[derive(Serialize, Deserialize)]
struct File<T> {
    overrides: T,
}

fn assigned(overrides: &Overrides, action: Action) -> Option<Binding<&str>> {
    match overrides.get(&action) {
        Some(custom) => custom.as_ref().map(Binding::borrow),
        None => action.default_binding(),
    }
}

fn set(overrides: &mut Overrides, action: Action, chord: Option<Binding<String>>) {
    if chord.as_ref().map(Binding::borrow) == action.default_binding() {
        overrides.remove(&action);
    } else {
        overrides.insert(action, chord);
    }
}

fn read_config(path: &Path) -> io::Result<Option<Overrides>> {
    let Some(bytes) = settings::read_config(path, BYTES)? else { return Ok(None) };
    let disk: File<BTreeMap<String, Option<Binding<String>>>> = serde_json::from_slice(&bytes)?;
    let mut overrides = Overrides::new();
    for (id, mut chord) in disk.overrides {
        let Some(action) = Action::ALL
            .iter()
            .copied()
            .find(|action| action.id() == id && *action != Action::Address)
        else {
            continue;
        };
        if let Some(chord) = &mut chord {
            let key = key_name(&chord.key);
            let key = bracket_key(&key, &mut chord.modifiers);
            if key != chord.key.as_str() {
                chord.key = key.to_owned();
            }
        }
        action
            .validate(chord.as_ref().map(Binding::borrow))
            .map_err(io::Error::other)?;
        set(&mut overrides, action, chord);
    }
    // Keep existing custom chords when a new board shortcut or a moved default claims one.
    for action in [
        Action::NewBoard,
        Action::OpenBoardFolder,
        Action::CloseTile,
        Action::NewNote,
        Action::NewHtml,
        Action::Close,
        Action::StepLeft,
        Action::StepRight,
        Action::StepUp,
        Action::StepDown,
        Action::PreviousTile,
        Action::NextTile,
        Action::ZoomInToPreset,
        Action::ZoomOutToPreset,
        Action::NavigateForward,
        Action::OpenFileAsCode,
        Action::ReviewChanges,
        Action::ReviewBranch,
        Action::HideBoardChrome,
        Action::BringToFront,
        Action::SendToBack,
        Action::Copy,
        Action::Paste,
        Action::Duplicate,
        Action::SelectAll,
        Action::PasteMentions,
        Action::MentionCurrent,
        Action::RemoveLastMention,
        Action::IncreaseChromeTextSize,
        Action::DecreaseChromeTextSize,
        Action::ResetChromeTextSize,
        Action::Draw,
        Action::CopyAsImage,
        Action::SaveAsPng,
        Action::ZoomContentIn,
        Action::ZoomContentOut,
        Action::ResetContentZoom,
    ] {
        let taken = |chord| overrides.values().flatten().any(|custom| custom.borrow() == chord);
        if !overrides.contains_key(&action) && action.default_binding().is_some_and(taken) {
            let second = action.second_binding().filter(|&second| !taken(second));
            overrides.insert(action, second.map(Binding::own));
        }
    }
    // Validate the final assignment rather than each override against intermediate defaults.
    for (index, &action) in Action::ALL.iter().enumerate() {
        if let Some(chord) = assigned(&overrides, action)
            && let Some(other) = Action::ALL[..index]
                .iter()
                .copied()
                .find(|&other| assigned(&overrides, other) == Some(chord))
        {
            return Err(io::Error::other(format!(
                "{} and {} have the same shortcut.",
                other.label(),
                action.label()
            )));
        }
    }
    Ok(Some(overrides))
}

fn encode(overrides: &Overrides) -> serde_json::Result<Vec<u8>> {
    serde_json::to_vec_pretty(&File {
        overrides: overrides
            .iter()
            .map(|(action, chord)| (action.id(), chord))
            .collect::<BTreeMap<_, _>>(),
    })
}

fn last_good(path: &Path) -> PathBuf {
    settings::recovery_dir(path).join("shortcuts.json")
}

fn load_config(path: &Path) -> (Baseline, Option<String>) {
    let saved = last_good(path);
    let load = || -> io::Result<Baseline> {
        if path.symlink_metadata().is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            && saved.symlink_metadata().is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        {
            return Ok(Baseline::Absent);
        }
        let lock = path.with_extension("lock");
        let guard = settings::recovery_result(&lock, settings::config_lock(&lock));
        match read_config(path)? {
            None => {
                if guard.is_some() {
                    let _ = settings::recovery_result(&saved, settings::forget(&saved));
                }
                Ok(Baseline::Absent)
            }
            Some(overrides) => {
                if guard.is_some() {
                    let result = encode(&overrides).map_err(io::Error::from)
                        .and_then(|bytes| settings::remember(&saved, BYTES, &bytes));
                    let _ = settings::recovery_result(&saved, result);
                }
                Ok(Baseline::Present(Arc::new(overrides)))
            }
        }
    };
    match load() {
        Ok(baseline) => (baseline, None),
        Err(error) => {
            let overrides = read_config(&saved).ok().flatten().map(Arc::new);
            let source = if overrides.is_some() { "last good shortcuts" } else { "defaults" };
            (Baseline::Recovery(overrides), Some(format!("shortcuts.json: {error}. Using {source}.")))
        }
    }
}

enum WriteMode {
    Edit(Baseline),
    Restore(Baseline),
    ResetDesktop,
}

fn write_bindings(
    path: &Path,
    overrides: &Overrides,
    mode: &WriteMode,
    #[cfg(test)] probe: impl Fn(WriteStep),
) -> io::Result<()> {
    #[cfg(test)]
    probe(WriteStep::Lock);
    let _lock = settings::config_lock(&path.with_extension("lock"))?;
    #[cfg(test)]
    probe(WriteStep::Read);
    let current = read_config(path);
    let unchanged = match mode {
        WriteMode::ResetDesktop => true,
        WriteMode::Restore(_) if current.is_err() => true,
        WriteMode::Edit(baseline) | WriteMode::Restore(baseline) => match (current.as_ref(), baseline) {
            (Ok(None), Baseline::Absent | Baseline::Recovery(_)) => true,
            (Ok(Some(current)), Baseline::Present(loaded)) => current == loaded.as_ref(),
            (Err(_), _) => return current.map(|_| ()),
            _ => false,
        },
    };
    if !unchanged {
        return Err(io::Error::other(
            "Another viewer changed these shortcuts. Restart this viewer and try again.",
        ));
    }
    let bytes = encode(overrides)?;
    if !current.as_ref().is_ok_and(|current| current.as_ref() == Some(overrides)) {
        let replace = || {
            #[cfg(test)]
            probe(WriteStep::Replace);
            crate::viewer::atomic_private_write(path, path.parent().unwrap(), &bytes)
        };
        if matches!(mode, WriteMode::Edit(_)) {
            replace()?;
        } else {
            settings::replace_preserving_draft(path, replace)?;
        }
    }
    let saved = last_good(path);
    let _ = settings::recovery_result(&saved, settings::remember(&saved, BYTES, &bytes));
    Ok(())
}

#[cfg(test)]
enum WriteStep {
    Lock,
    Read,
    Replace,
}

struct Conflict {
    action: Action,
    other: Action,
    chord: Binding<String>,
}

#[derive(Default)]
enum Page {
    #[default]
    Closed,
    Browse,
    Record(Action),
    Conflict(Conflict),
}

#[derive(Clone, Copy)]
enum Command {
    Record(Action),
    Clear(Action),
    Reset(Action),
    RestoreDefaults,
    Swap,
    Cancel,
    Done,
}

#[derive(Clone, Copy)]
enum Pending {
    Load,
    Save,
}

pub(super) struct Save {
    path: PathBuf,
    overrides: Overrides,
    mode: WriteMode,
}

impl Save {
    pub(super) fn write(self) -> io::Result<Overrides> {
        write_bindings(
            &self.path,
            &self.overrides,
            &self.mode,
            #[cfg(test)]
            |_| {},
        )?;
        Ok(self.overrides)
    }
}

#[derive(Default)]
pub(crate) struct Shortcuts {
    path: Option<PathBuf>,
    baseline: Baseline,
    page: Page,
    pending: Option<Pending>,
    load_error: Option<String>,
    error: Option<String>,
    scroll: ScrollHandle,
}

impl Shortcuts {
    pub(super) fn load(path: Option<PathBuf>, cx: &mut Context<Viewer>) -> Self {
        let pending = path.clone().map(|path| {
            let read = cx
                .background_executor()
                .spawn(async move { load_config(&path) });
            cx.spawn(async move |this, cx| {
                let result = read.await;
                let _ = this.update(cx, |viewer, cx| {
                    viewer.shortcuts.finish_load(result);
                    if !viewer.shortcuts.overrides().is_empty() {
                        viewer.refresh_shortcut_menu(cx);
                        cx.notify();
                    } else if viewer.shortcuts.is_open() || viewer.settings_window.is_some() {
                        cx.notify();
                    }
                });
            })
            .detach();
            Pending::Load
        });
        Self {
            path,
            pending,
            ..Self::default()
        }
    }

    fn finish_load(&mut self, (baseline, error): (Baseline, Option<String>)) {
        self.pending = None;
        self.baseline = baseline;
        self.load_error = error;
    }

    fn overrides(&self) -> &Overrides {
        static DEFAULTS: Overrides = Overrides::new();
        match &self.baseline {
            Baseline::Present(overrides) | Baseline::Recovery(Some(overrides)) => overrides,
            _ => &DEFAULTS,
        }
    }

    pub(super) fn cancel_recording(&mut self) {
        if matches!(self.page, Page::Record(_)) {
            self.page = Page::Browse;
            self.error = None;
        }
    }

    pub(crate) fn lookup(&self, stroke: &Keystroke) -> Option<Action> {
        let key = key_name(&stroke.key);
        let mut modifiers = event_modifiers(&key, stroke.modifiers, MAC);
        let key = bracket_key(&key, &mut modifiers);
        self.bound(binding(key, modifiers))
    }

    fn bound(&self, chord: Binding<&str>) -> Option<Action> {
        let find = |has: &dyn Fn(Action) -> bool| Action::ALL.iter().copied().find(|&action| has(action));
        find(&|action| assigned(self.overrides(), action) == Some(chord))
            .or_else(|| find(&|action| action.second_binding() == Some(chord) && self.is_default(action)))
    }

    /// What `stroke` asks of the app while a terminal has the keyboard. On macOS the app's chords
    /// use Command, which no program in a terminal reads. Elsewhere they use Ctrl, and the shell's
    /// history, vim and agents need those: Ctrl with a letter always goes to the program, and with
    /// a symbol unless the user gave the app that chord. The same chord with Shift reaches the app.
    pub(super) fn lookup_from_terminal(&self, stroke: &Keystroke) -> Option<Action> {
        let bound = self.lookup(stroke).filter(|action| action.acts_from_terminal());
        let m = stroke.modifiers;
        if MAC || !m.control || m.alt || m.platform || m.function {
            return bound;
        }
        let name = key_name(&stroke.key);
        // X11 and Wayland report a shifted bracket as its symbol, without Shift.
        let (key, shift) = match name.as_ref() {
            "{" => ("[", true),
            "}" => ("]", true),
            key => (key, m.shift),
        };
        if key != "space" && !printable(key) {
            return bound;
        }
        if shift {
            let plain = Keystroke { key: key.into(), modifiers: Modifiers { shift: false, ..m }, key_char: None };
            return bound.or_else(|| self.lookup(&plain).filter(|action| action.acts_from_terminal()));
        }
        let letter = key != "space" && key.chars().all(char::is_alphabetic);
        // A chord to leave the terminal has no use anywhere else, so it stays with the app.
        bound.filter(|&action| action == Action::LeaveTile || !letter && !self.is_default(action))
    }

    pub(super) fn display(&self, action: Action) -> Option<String> {
        let chord = assigned(self.overrides(), action)?.display();
        // The keys of a step differ in the key alone.
        let second = action.second_binding().filter(|&second| action.walk_heading().is_some() && self.bound(second) == Some(action));
        Some(match second {
            Some(second) if self.is_default(action) => format!("{chord} or {}", second.key.to_uppercase()),
            _ => chord,
        })
    }

    pub(crate) fn is_default(&self, action: Action) -> bool {
        !self.overrides().contains_key(&action)
    }

    pub(crate) fn open(&mut self) {
        if !self.is_open() {
            self.page = Page::Browse;
            self.scroll = ScrollHandle::new();
        }
    }

    pub(super) fn close(&mut self) {
        self.command(Command::Done);
    }

    pub(crate) fn is_open(&self) -> bool {
        !matches!(self.page, Page::Closed)
    }

    pub(super) fn can_restore(&self) -> bool {
        self.path.is_some() && self.pending.is_none()
    }

    pub(super) fn begin_desktop_reset(&mut self) -> Option<Save> {
        if !self.can_restore() {
            return None;
        }
        self.error = None;
        self.begin_save(Overrides::new(), WriteMode::ResetDesktop)
    }

    fn begin_save(&mut self, overrides: Overrides, mode: WriteMode) -> Option<Save> {
        let Some(path) = self.path.clone() else {
            self.error = Some(
                "Could not save keyboard shortcuts: no absolute user config directory is set".into(),
            );
            return None;
        };
        // One writer at a time: even a stale result check cannot undo an out-of-order rename.
        self.pending = Some(Pending::Save);
        Some(Save {
            path,
            overrides,
            mode,
        })
    }

    pub(super) fn finish_save(&mut self, result: io::Result<Overrides>) -> bool {
        self.pending = None;
        match result {
            Ok(candidate) => {
                if self.is_open() {
                    self.page = Page::Browse;
                }
                self.load_error = None;
                let changed = *self.overrides() != candidate;
                if changed || !matches!(self.baseline, Baseline::Present(_)) {
                    self.baseline = Baseline::Present(Arc::new(candidate));
                }
                changed
            }
            Err(err) => {
                self.error = Some(format!("Could not save keyboard shortcuts: {err}"));
                false
            }
        }
    }

    fn change(&mut self, action: Action, chord: Option<Binding<&str>>) -> Option<Save> {
        if let Err(err) = action.validate(chord) {
            self.error = Some(err.into());
            return None;
        }
        if assigned(self.overrides(), action) == chord {
            self.page = Page::Browse;
            return None;
        }
        if let Some(chord) = chord
            && let Some(other) = Action::ALL
                .iter()
                .copied()
                .find(|&other| other != action && assigned(self.overrides(), other) == Some(chord))
        {
            if other.validate(assigned(self.overrides(), action)).is_err() {
                self.error = Some(format!(
                    "Cannot swap: {} cannot use this action’s current shortcut. Clear that shortcut first.",
                    other.label()
                ));
                return None;
            }
            self.page = Page::Conflict(Conflict {
                action,
                other,
                chord: chord.own(),
            });
            return None;
        }
        let mut candidate = self.overrides().clone();
        set(&mut candidate, action, chord.map(Binding::own));
        self.begin_save(candidate, WriteMode::Edit(self.baseline.clone()))
    }

    fn command(&mut self, command: Command) -> Option<Save> {
        if !matches!(command, Command::Done)
            && (self.pending.is_some()
                || self.load_error.is_some() && !matches!(command, Command::RestoreDefaults))
        {
            return None;
        }
        self.error = None;
        match command {
            Command::Record(action) => {
                self.page = if matches!(self.page, Page::Record(recording) if recording == action) {
                    Page::Browse
                } else {
                    Page::Record(action)
                };
            }
            Command::Clear(action) => {
                self.page = Page::Browse;
                return self.change(action, None);
            }
            Command::Reset(action) => {
                self.page = Page::Browse;
                return self.change(action, action.default_binding());
            }
            Command::RestoreDefaults => return self.begin_save(Overrides::new(), WriteMode::Restore(self.baseline.clone())),
            Command::Swap => {
                if let Page::Conflict(conflict) = &self.page {
                    let mut candidate = self.overrides().clone();
                    set(
                        &mut candidate,
                        conflict.other,
                        assigned(self.overrides(), conflict.action).map(Binding::own),
                    );
                    set(
                        &mut candidate,
                        conflict.action,
                        Some(conflict.chord.clone()),
                    );
                    return self.begin_save(candidate, WriteMode::Edit(self.baseline.clone()));
                }
            }
            Command::Cancel => self.page = Page::Browse,
            Command::Done => self.page = Page::Closed,
        }
        None
    }

    fn handle_key(&mut self, stroke: &Keystroke, held: bool) -> Option<Save> {
        if held || stroke.is_modifier_key() {
            return None;
        }
        let key = key_name(&stroke.key);
        if stroke.modifiers == PLAIN && key == "escape" {
            return self.command(if self.pending.is_some() || matches!(self.page, Page::Browse) {
                Command::Done
            } else {
                Command::Cancel
            });
        }
        if self.pending.is_some() || self.load_error.is_some() {
            return None;
        }
        match self.page {
            Page::Record(action) => {
                self.error = None;
                let mut modifiers = event_modifiers(&key, stroke.modifiers, MAC);
                let key = bracket_key(&key, &mut modifiers);
                self.change(action, Some(binding(key, modifiers)))
            }
            Page::Conflict(_) if stroke.modifiers == PLAIN && key == "enter" => {
                self.command(Command::Swap)
            }
            _ => None,
        }
    }

    pub(super) fn render(&self, chrome: super::ChromeTextSize, cx: &Context<Viewer>) -> Div {
        let control = |label, highlighted, command, cx: &Context<Viewer>| {
            control(label, highlighted, command, cx).text_size(chrome.px(13.)).h(chrome.px(32.))
        };
        if let Some(pending) = self.pending {
            let panel = div()
                .text_size(chrome.px(15.))
                .child(chrome_heading("Keyboard Shortcuts", chrome))
                .child(hint(match pending {
                    Pending::Load => "Loading shortcuts…",
                    Pending::Save => "Saving shortcuts…",
                }, chrome))
                .child(control("Done", true, Command::Done, cx));
            return modal(panel, 48., cx, |_| {});
        }
        let recording = match self.page {
            Page::Record(action) => Some(action),
            _ => None,
        };
        let conflict = match &self.page {
            Page::Conflict(conflict) => Some(conflict),
            _ => None,
        };
        let mut shown = "";
        let small = |label, command| control(label, false, command, cx).h(chrome.px(24.)).px_2().text_size(chrome.px(12.));
        let list = div()
            .id("shortcut-rows")
            .flex()
            .flex_col()
            .size_full()
            .pr_2()
            .gap_1()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(commands().flat_map(|(menu, action)| {
                let title = (shown != menu).then(|| {
                    shown = menu;
                    div()
                        .flex_none()
                        .px_2()
                        .pt_3()
                        .text_size(chrome.px(12.))
                        .text_color(rgb(MUTED))
                        .child(menu)
                });
                let selected = recording == Some(action);
                let changes = action != Action::Address && conflict.is_none() && self.load_error.is_none();
                let row = list_row(selected)
                    .group("shortcut")
                    .h_auto()
                    .min_h(chrome.px(36.))
                    .py_1()
                    .flex_wrap()
                    .child(div().min_w_0().flex_1().text_size(chrome.px(13.)).child(action.label()))
                    .child(div()
                        .relative()
                        .flex_none()
                        // Over the end of a long name, so that they take no room from it.
                        .children(changes.then(|| {
                            div()
                                .absolute()
                                .right(gpui::relative(1.))
                                .top_0()
                                .h_full()
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_1()
                                .bg(rgb(HIGHLIGHT))
                                .when(!selected, |changes| changes.invisible().group_hover("shortcut", |changes| changes.visible()))
                                .children([("Clear", Command::Clear(action)), ("Reset", Command::Reset(action))].map(|(label, command)| small(label, command)))
                        }))
                        .child(match self.display(action) {
                            Some(keys) => super::style::key(keys, chrome).h(chrome.px(22.)).text_size(chrome.px(12.)),
                            None => hint("None", chrome),
                        }))
                    .children(changes.then(|| small(if selected { "Cancel" } else { "Record" }, Command::Record(action))))
                    .when(action == Action::Address, |row| row.child(hint("Fixed", chrome)));
                title.into_iter().chain(std::iter::once(row))
            }));
        let status = if let Some(conflict) = conflict {
            Some(div()
                .flex_none()
                .flex()
                .flex_col()
                .gap_2()
                .p_2()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(HAIRLINE))
                .child(format!(
                    "{} already uses {}.",
                    conflict.other.label(),
                    conflict.chord.borrow().display()
                ))
                .child(hint(format!(
                    "Swap the shortcuts for {} and {}?",
                    conflict.action.label(),
                    conflict.other.label()
                ), chrome))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(control("Swap", true, Command::Swap, cx))
                        .child(control("Cancel", false, Command::Cancel, cx)),
                ))
        } else if let Some(action) = recording {
            Some(hint(format!(
                "Press a shortcut for {}. Escape cancels recording.",
                action.label()
            ), chrome))
        } else {
            None
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .children(status.map(|status| status.px_2()))
            .children([&self.load_error, &self.error].into_iter().flatten().map(|error| hint(error.clone(), chrome).px_2().text_color(rgb(ERROR))))
            .child(div().relative().flex_1().min_h_0().child(list).child(scroll_cue(self.scroll.clone())))
            .when(conflict.is_none(), |body| {
                body.child(div().flex().flex_none().px_2().pt_2().border_t_1().border_color(rgb(HAIRLINE))
                    .child(control("Restore Defaults", false, Command::RestoreDefaults, cx)))
            });
        dialog(Tab::Shortcuts, body, chrome, cx, |_| {}, |viewer| viewer.shortcuts.close())
    }
}

impl Viewer {
    pub(super) fn shortcut_key(&mut self, stroke: &Keystroke, held: bool, cx: &mut Context<Self>) {
        let save = self.shortcuts.handle_key(stroke, held);
        self.save_shortcuts(save, cx);
    }

    fn save_shortcuts(&mut self, save: Option<Save>, cx: &mut Context<Self>) {
        if let Some(save) = save {
            let work = cx.background_executor().spawn(async move { save.write() });
            cx.spawn(async move |this, cx| {
                let result = work.await;
                let _ = this.update(cx, |viewer, cx| {
                    if viewer.shortcuts.finish_save(result) {
                        viewer.refresh_shortcut_menu(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }
}

fn hint(text: impl IntoElement, chrome: super::ChromeTextSize) -> Div {
    div()
        .flex_none()
        .text_size(chrome.px(12.))
        .text_color(rgb(MUTED))
        .child(text)
}

fn control(label: &'static str, highlighted: bool, command: Command, cx: &Context<Viewer>) -> Div {
    button(label, highlighted, highlighted).on_mouse_down(
        MouseButton::Left,
        cx.listener(move |viewer, event: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            if event.click_count == 1 {
                let save = viewer.shortcuts.command(command);
                viewer.save_shortcuts(save, cx);
            }
        }),
    )
}

#[cfg(test)]
#[path = "shortcuts_config_tests.rs"]
mod tests;
