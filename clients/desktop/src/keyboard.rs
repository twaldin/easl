//! The window's own record of its keys on X11, which GPUI's key events leave gaps in.
//!
//! GPUI reads the window's events in batches, and of a batch it drops a key's release that another
//! release follows, as of `f` let go just before Ctrl, or that the same key's press follows within
//! 20 ms: that release never reaches the window, which then takes the key's next press for a repeat
//! of it. So the viewer selects the window's key and focus events, the keys down as the keyboard or
//! the pointer comes in, and its clicks, on a connection of its own too ([`X11Keys`]), and the
//! server sends them there just as it sends them to GPUI, each one and in order: from the window's
//! creation on, so also as the keyboard comes back while the window's thread is stopped, and none of
//! the keys while another window has the keyboard. Nothing waits on that connection: the window's
//! thread reads what came when GPUI reports a key, a change of the modifiers, a click, a scroll, or
//! the keyboard's coming or going, and follows it press by press ([`KeyLog`]).

use gpui::{Keystroke, Window};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
};
use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT,
    connection::Connection,
    errors::ConnectionError,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _},
        xkb::{
            self, ConnectionExt as _, EventType, ID, MapPart, PerClientFlag, SelectEventsAux,
            SelectEventsAuxStateNotify, StatePart,
        },
        xproto::{
            AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _,
            CreateWindowAux, EventMask, KeyButMask, WindowClass,
        },
    },
    xcb_ffi::XCBConnection,
};
use xkbcommon::xkb as xkbc;

/// The most reports the record keeps for GPUI, including presses an input method may keep. A key past
/// it is lost, so it holds more than a tool that types a long text can send while the window is busy.
const REPORTS: usize = 1 << 14;

/// The longest that the window's thread waits for the server to send what GPUI reported: then it
/// does without it, as for a key pressed before the window's keys were selected.
const SYNC: Duration = Duration::from_millis(10);

/// A set of keycodes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Keycodes([u64; 4]);

impl Keycodes {
    fn contains(self, code: u8) -> bool {
        self.0[usize::from(code >> 6)] & 1 << (code & 63) != 0
    }

    fn insert(&mut self, code: u8) {
        self.0[usize::from(code >> 6)] |= 1 << (code & 63);
    }

    fn remove(&mut self, code: u8) {
        self.0[usize::from(code >> 6)] &= !(1 << (code & 63));
    }

    /// The keys down in a `KeymapNotify` event: a bit for each of the keycodes from 8 on.
    fn keymap(bits: &[u8; 31]) -> Self {
        let mut keys = Self::default();
        for (byte, bits) in (1..).zip(bits) {
            keys.0[byte / 8] |= u64::from(*bits) << (8 * (byte % 8));
        }
        keys
    }

    fn retain(&mut self, keys: Self) {
        for (these, those) in self.0.iter_mut().zip(keys.0) {
            *these &= those;
        }
    }
}

/// What the server reported of the window's keys.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Report {
    /// A key went down that GPUI reports as a key-down event: any key but a modifier.
    Press(u8),
    /// A non-modifier under the last map, still waiting for GPUI and a newer map.
    PendingPress(u8, KeyButMask, xkbc::Keysym),
    /// A modifier went down, which GPUI reports as no key-down event.
    Modifier,
    Release(u8),
    /// The window got the keyboard, or lost it.
    Focus(bool),
    /// The keys down as the window got the keyboard, or the pointer came in: X11 reports them right
    /// after.
    Keymap(Keycodes),
    /// A button went down on the window that GPUI reports as a mouse-down event.
    Click,
}

/// A press that GPUI reports as a key-down event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Press {
    pub code: u8,
    /// Its key was down already: with detectable auto-repeat, X11 repeats a key held down as
    /// presses alone, and the one release comes once it is let go.
    pub repeat: bool,
    /// It repeats the key whose press opened or closed a dialog: [`X11Keys::latch`].
    pub latched: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum KeyDown {
    Observed(Press),
    Missing,
    Overflow,
}

/// The window's keys as the server reported them, taken in step with GPUI's events.
#[derive(Default)]
struct KeyLog {
    /// What GPUI may not have reported yet, with runs of a single press stored once.
    reports: VecDeque<(Report, usize)>,
    /// Non-modifier keys down at the end of the reports, used to skip modifier-only releases.
    /// Modifiers have no GPUI press callback; XKB state and each key event carry their masks.
    pressed: Keycodes,
    /// Callbacks for the prefix already applied on overflow, before the retained reports.
    missed_presses: usize,
    missed_boundaries: [usize; 3],
    /// Key-down callbacks that could not match a press under the old keymap.
    unmatched_pending: usize,
    /// The keys down, as of the reports taken.
    down: Keycodes,
    /// The key of the press that GPUI reported last, if it came here.
    last: Option<u8>,
    /// The key down since its press opened or closed a dialog, by its keycode, which Shift does not
    /// change as it changes the key's name.
    latched: Option<u8>,
    captured: Keycodes,
    watched_releases: Keycodes,
    releases: VecDeque<u8>,
}

impl KeyLog {
    fn push(&mut self, report: Report) {
        match report {
            Report::Modifier => return,
            Report::Press(code) | Report::PendingPress(code, ..) => self.pressed.insert(code),
            Report::Release(code) => {
                if !self.pressed.contains(code) {
                    return;
                }
                self.pressed.remove(code);
            }
            Report::Keymap(keys) => self.pressed.retain(keys),
            _ => {}
        }
        if let Some((last, count)) = self.reports.back_mut()
            && *last == report
        {
            match report {
                Report::Press(_) | Report::PendingPress(..) => {
                    *count += 1;
                    return;
                }
                Report::Keymap(_) => return,
                _ => {}
            }
        }
        if self.reports.len() == REPORTS
            && let Some((oldest, count)) = self.reports.pop_front()
        {
            // Advance the physical state even when GPUI's callback can no longer be matched.
            self.take(oldest);
            if matches!(oldest, Report::Press(_) | Report::PendingPress(..)) {
                self.missed_presses += count;
            } else if let Some(index) = Self::boundary(oldest) {
                self.missed_boundaries[index] += 1;
            }
        }
        self.reports.push_back((report, 1));
    }

    fn take(&mut self, report: Report) -> Option<Press> {
        match report {
            Report::Press(code) | Report::PendingPress(code, ..) => {
                let repeat = self.down.contains(code);
                self.down.insert(code);
                // Another key's press, or this one's again, ends the latch; a modifier's does not.
                if !repeat {
                    self.latched = None;
                }
                let latched = self.latched == Some(code) || self.captured.contains(code);
                return Some(Press {
                    code,
                    repeat,
                    latched,
                });
            }
            Report::Release(code) => {
                self.down.remove(code);
                self.captured.remove(code);
                if self.watched_releases.contains(code) {
                    self.watched_releases.remove(code);
                    self.releases.push_back(code);
                }
                if self.latched == Some(code) {
                    self.latched = None;
                }
            }
            // A key let go while another window had the keyboard comes up there: the keys still
            // down come right after the keyboard does.
            Report::Keymap(keys) => {
                self.down.retain(keys);
                self.captured.retain(keys);
                self.latched = self.latched.filter(|code| self.down.contains(*code));
            }
            Report::Modifier | Report::Focus(_) | Report::Click => {}
        }
        None
    }

    #[cfg(test)]
    fn press(&mut self) -> KeyDown {
        self.press_matching(None, false)
    }

    /// The press of GPUI's key-down event, taken with all that came before it, if it has come.
    /// GPUI reports every press but a modifier's, one at a time and in order.
    fn press_matching(&mut self, key: Option<&Keystroke>, count_miss: bool) -> KeyDown {
        if self.missed_presses != 0 {
            self.missed_presses -= 1;
            self.last = None;
            return KeyDown::Overflow;
        }
        while let Some((report, count)) = self.reports.front_mut() {
            let report = *report;
            // A key that became a modifier has no GPUI callback. Skip it only when we find
            // this callback's press; an unmatched callback must not consume a later key.
            if let Report::PendingPress(_, _, sym) = report
                && let Some(key) = key
                && !matches_keystroke(sym, key)
            {
                let Some(index) = self.reports.iter().position(|(report, _)| match report {
                    Report::PendingPress(_, _, sym) => matches_keystroke(*sym, key),
                    _ => false,
                }) else {
                    self.unmatched_pending += usize::from(count_miss);
                    break;
                };
                for _ in 0..index {
                    let (report, _) = self.reports.pop_front().unwrap();
                    if !matches!(report, Report::PendingPress(..)) {
                        self.take(report);
                    }
                }
                self.unmatched_pending = 0;
                continue;
            }
            *count -= 1;
            if *count == 0 {
                self.reports.pop_front();
            }
            if let Some(press) = self.take(report) {
                self.last = Some(press.code);
                return KeyDown::Observed(press);
            }
        }
        self.last = None;
        KeyDown::Missing
    }

    /// Advances past reclassified presses whose callbacks were already delivered, in log order.
    fn discard_delivered(&mut self) {
        let mut remaining = std::mem::take(&mut self.unmatched_pending);
        while remaining != 0
            && let Some(index) = self
                .reports
                .iter()
                .position(|(report, _)| matches!(report, Report::Press(_)))
        {
            for _ in 0..index {
                let (report, _) = self.reports.pop_front().unwrap();
                self.take(report);
            }
            let (report, count) = self.reports.front_mut().unwrap();
            let report = *report;
            let consumed = remaining.min(*count);
            remaining -= consumed;
            *count -= consumed;
            if *count == 0 {
                self.reports.pop_front();
            }
            self.take(report);
        }
    }

    /// Takes releases and keys down before the next press, click or focus change: a release after
    /// a click came after it too, and waits for it.
    fn settle(&mut self) {
        while let Some(&(report @ (Report::Release(_) | Report::Keymap(_)), _)) =
            self.reports.front()
        {
            self.reports.pop_front();
            self.take(report);
        }
    }

    /// GPUI reported that the window got the keyboard, or lost it: takes all up to that report,
    /// if it has come, and the keys down right after it. A press before it that no key-down event
    /// took goes with it, as one that an input method kept: then the next key-down event takes its
    /// own press again.
    fn focus(&mut self, focused: bool) -> bool {
        let focus = Report::Focus(focused);
        if self.missed_boundary(focus) {
            return true;
        }
        if !self.through(focus) {
            return false;
        }
        if let Some(&(report @ Report::Keymap(_), _)) = self.reports.front() {
            self.reports.pop_front();
            self.take(report);
        }
        true
    }

    /// GPUI reported a click: takes all up to it, if it has come.
    fn click(&mut self) -> bool {
        self.missed_boundary(Report::Click) || self.through(Report::Click)
    }

    fn boundary(report: Report) -> Option<usize> {
        match report {
            Report::Focus(false) => Some(0),
            Report::Focus(true) => Some(1),
            Report::Click => Some(2),
            _ => None,
        }
    }

    fn missed_boundary(&mut self, report: Report) -> bool {
        let missed = &mut self.missed_boundaries[Self::boundary(report).unwrap()];
        if *missed == 0 {
            return false;
        }
        *missed -= 1;
        true
    }

    /// Takes all up to the first `report`, if it has come.
    fn through(&mut self, report: Report) -> bool {
        let Some(index) = self.reports.iter().position(|(next, _)| *next == report) else {
            return false;
        };
        for _ in 0..=index {
            if let Some((report, _)) = self.reports.pop_front() {
                self.take(report);
            }
        }
        self.missed_presses = 0;
        self.unmatched_pending = 0;
        self.missed_boundaries = [0; 3];
        true
    }

    /// The key of GPUI's last key-down event opened or closed a dialog: until it comes up, its
    /// repeats do nothing.
    fn latch(&mut self) {
        self.latched = self.last.filter(|code| self.down.contains(*code));
    }
}

/// The keyboard's keymap and the state of it that picks the keysym a key types, as GPUI follows
/// them: GPUI reports a key's press as no key-down event when that keysym is a modifier's.
struct Classifier {
    state: xkbc::State,
    event: xkbc::State,
}

// SAFETY: these states and their keymap/context are owned together. No XKB object or non-atomic
// reference count is accessed by both threads at once.
unsafe impl Send for Classifier {}

#[derive(Default)]
struct Keyboard {
    classifier: Option<Classifier>,
    pending: Option<Receiver<Option<Classifier>>>,
    state_since_reload: Option<xkb::StateNotifyEvent>,
    dirty: bool,
    current: bool,
}

impl Keyboard {
    fn invalidate(&mut self) {
        self.dirty = true;
        self.current = false;
    }

    fn reload(&mut self) {
        if !self.dirty || self.pending.is_some() {
            return;
        }
        // One worker at a time, with a separate connection even for the initial fetch.
        let (sender, receiver) = mpsc::channel();
        if thread::Builder::new()
            .spawn(move || {
                let classifier = XCBConnection::connect(None)
                    .ok()
                    .and_then(|(connection, _)| {
                        let xkb = connection.xkb_use_extension(1, 0).ok()?.reply().ok()?;
                        if !xkb.supported {
                            return None;
                        }
                        Classifier::load(&connection)
                    });
                let _ = sender.send(classifier);
            })
            .is_ok()
        {
            self.pending = Some(receiver);
            self.dirty = false;
        }
    }

    fn refresh(&mut self, log: &mut KeyLog) {
        let Some(result) = self.pending.as_ref().map(Receiver::try_recv) else {
            return;
        };
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        self.pending = None;
        let state = self.state_since_reload.take();
        // A newer map notification arrived while this one was being read. Keep the last map
        // for matching pending keys until the worker can read the newer one.
        if self.dirty {
            return;
        }
        if let Ok(Some(mut classifier)) = result {
            if let Some(event) = state {
                classifier.report(&event);
            }
            // A press that became a modifier has no GPUI callback to take it.
            log.reports.retain_mut(|(report, _)| {
                if let Report::PendingPress(code, mods, _) = *report {
                    if classifier.modifier(code, mods) {
                        return false;
                    }
                    *report = Report::Press(code);
                }
                true
            });
            log.discard_delivered();
            self.classifier = Some(classifier);
            self.current = true;
        }
    }

    fn record_press(&mut self, code: u8, mods: KeyButMask, log: &mut KeyLog) {
        self.refresh(log);
        self.reload();
        let Some(classifier) = &mut self.classifier else {
            return; // Until the initial map comes in, let GPUI handle the key.
        };
        let sym = classifier.keysym(code, mods);
        log.push(if sym.is_modifier_key() {
            Report::Modifier
        } else if !self.current {
            Report::PendingPress(code, mods, sym)
        } else {
            Report::Press(code)
        });
    }

    fn report(&mut self, event: xkb::StateNotifyEvent) {
        if self.pending.is_some() {
            self.state_since_reload = Some(event);
        }
        if let Some(classifier) = &mut self.classifier {
            classifier.report(&event);
        }
    }
}

impl Classifier {
    fn load(connection: &XCBConnection) -> Option<Self> {
        let context = xkbc::Context::new(xkbc::CONTEXT_NO_FLAGS);
        let device = xkbc::x11::get_core_keyboard_device_id(connection);
        if device < 0 {
            return None;
        }
        let flags = xkbc::KEYMAP_COMPILE_NO_FLAGS;
        let keymap = xkbc::x11::keymap_new_from_device(&context, connection, device, flags);
        if keymap.get_raw_ptr().is_null() {
            return None;
        }
        let state = xkbc::x11::state_new_from_device(&keymap, connection, device);
        let event = xkbc::State::new(&keymap);
        (!state.get_raw_ptr().is_null() && !event.get_raw_ptr().is_null())
            .then_some(Self { state, event })
    }

    /// The server reported a change of the latched or locked modifiers or of the layout.
    fn report(&mut self, event: &xkb::StateNotifyEvent) {
        self.state.update_mask(
            event.base_mods.into(),
            event.latched_mods.into(),
            event.locked_mods.into(),
            event.base_group as u32,
            event.latched_group as u32,
            event.locked_group.into(),
        );
    }

    /// Whether the key `code`, pressed with the modifiers `mods` down, is a modifier, as GPUI tells:
    /// by the keysym that the key types at the level that those modifiers, the latched and locked
    /// ones, and the layout pick, so that Shift and the physical Caps Lock are a modifier with
    /// `caps:escape_shifted_capslock` and Caps Lock alone is not.
    fn modifier(&mut self, code: u8, mods: KeyButMask) -> bool {
        self.keysym(code, mods).is_modifier_key()
    }

    fn keysym(&mut self, code: u8, mods: KeyButMask) -> xkbc::Keysym {
        let latched = self.state.serialize_mods(xkbc::STATE_MODS_LATCHED);
        let locked = self.state.serialize_mods(xkbc::STATE_MODS_LOCKED);
        // Shift, Lock, Control and Mod1 to Mod5.
        let down = u32::from(u16::from(mods) & 0xff) & !(latched | locked);
        self.event.update_mask(
            down,
            latched,
            locked,
            self.state.serialize_layout(xkbc::STATE_LAYOUT_DEPRESSED),
            self.state.serialize_layout(xkbc::STATE_LAYOUT_LATCHED),
            self.state.serialize_layout(xkbc::STATE_LAYOUT_LOCKED),
        );
        self.event.key_get_one_sym(code.into())
    }
}

fn matches_keystroke(sym: xkbc::Keysym, key: &Keystroke) -> bool {
    use xkbc::Keysym;

    if let Some(ch) = sym.key_char() {
        let mut buf = [0; 4];
        let text = ch.encode_utf8(&mut buf);
        if key.key_char.as_deref() == Some(text) || key.key.eq_ignore_ascii_case(text) {
            return true;
        }
    }
    match sym {
        Keysym::Return => key.key == "enter",
        Keysym::Prior | Keysym::KP_Prior => key.key == "pageup",
        Keysym::Next | Keysym::KP_Next => key.key == "pagedown",
        Keysym::ISO_Left_Tab => key.key == "tab",
        _ => {
            let name = xkbc::keysym_get_name(sym);
            name.eq_ignore_ascii_case(&key.key)
                || name
                    .strip_prefix("KP_")
                    .or_else(|| name.strip_prefix("XF86"))
                    .is_some_and(|name| name.eq_ignore_ascii_case(&key.key))
        }
    }
}

/// The window's own record of its keys, on a connection of the viewer's own: [the module](self).
pub(crate) struct X11Keys {
    connection: XCBConnection,
    keyboard: Keyboard,
    /// An unmapped window of the viewer's own, which it sends itself an event through: [`Self::sync`].
    marker: u32,
    /// The last event that [`Self::sync`] sent itself.
    synced: u32,
    log: KeyLog,
}

impl X11Keys {
    /// The record of `window`'s keys, if it is an X11 window and the server tells a key held down
    /// from its presses: XKB's detectable auto-repeat, which this sets on GPUI's connection too. By
    /// default each repeat comes as a release and a press, and GPUI drops that release only when it
    /// reads the two together: a release read alone let go of the latch on the key held down
    /// ([`crate::answering::Answering::held`]), and the repeat after it acted as a press, typing
    /// into the dialog that the key had opened. Then each release that GPUI reports is a key's own.
    pub fn open(window: &Window) -> Option<Self> {
        use raw_window_handle::{
            HasDisplayHandle as _, HasWindowHandle, RawDisplayHandle, RawWindowHandle,
        };
        let (RawDisplayHandle::Xcb(display), RawWindowHandle::Xcb(handle)) = (
            window.display_handle().ok()?.as_raw(),
            // Not GPUI's own handle of the window.
            HasWindowHandle::window_handle(window).ok()?.as_raw(),
        ) else {
            return None;
        };
        // SAFETY: the connection is GPUI's, open until the application quits, which it does only
        // once the window has closed; and this only borrows it, here: it leaves the connection
        // open when it is dropped.
        let gpui =
            unsafe { XCBConnection::from_raw_xcb_connection(display.connection?.as_ptr(), false) }
                .ok()?;
        if !repeats_detectably(&gpui) {
            // GPUI's own guess then tells a repeat's release, which comes with its press, from a
            // key's, if it reads the two together.
            eprintln!(
                "X11 has no detectable auto-repeat: a held key repeats as releases and presses"
            );
            return None;
        }
        let keys = Self::select(handle.window.get());
        if keys.is_none() {
            eprintln!(
                "X11 sends the window's keys to no connection of the viewer's own: GPUI can drop a \
                 release read with another key's"
            );
        }
        keys
    }

    /// Selects `window`'s keys, clicks and changes of the keyboard on a connection of the viewer's
    /// own, which nothing selects on the root window: none of another window's keys come to it.
    fn select(window: u32) -> Option<Self> {
        let (connection, screen) = XCBConnection::connect(None).ok()?;
        let xkb = connection.xkb_use_extension(1, 0).ok()?.reply().ok()?;
        if !xkb.supported || !repeats_detectably(&connection) {
            return None;
        }
        // What GPUI follows to tell a modifier: a new keymap, and the latched and locked modifiers
        // and the layout, which change rarely, but whichever window has the keyboard.
        let parts = MapPart::KEY_TYPES
            | MapPart::KEY_SYMS
            | MapPart::MODIFIER_MAP
            | MapPart::EXPLICIT_COMPONENTS
            | MapPart::KEY_ACTIONS
            | MapPart::KEY_BEHAVIORS
            | MapPart::VIRTUAL_MODS
            | MapPart::VIRTUAL_MOD_MAP;
        let state = StatePart::MODIFIER_LATCH
            | StatePart::MODIFIER_LOCK
            | StatePart::GROUP_BASE
            | StatePart::GROUP_LATCH
            | StatePart::GROUP_LOCK;
        let details = SelectEventsAux::new().state_notify(SelectEventsAuxStateNotify {
            affect_state: state,
            state_details: state,
        });
        connection
            .xkb_select_events(
                ID::USE_CORE_KBD.into(),
                EventType::default(),
                EventType::NEW_KEYBOARD_NOTIFY | EventType::MAP_NOTIFY,
                parts,
                parts,
                &details,
            )
            .ok()?
            .check()
            .ok()?;
        // A click, which a release after it must not pass ([`KeyLog::settle`]). GPUI selects its
        // buttons as XI2 events, so none comes to a core client; and its press still takes the
        // pointer, as GPUI selected it first: the motion and the release come to GPUI alone.
        connection
            .xinput_xi_query_version(2, 0)
            .ok()?
            .reply()
            .ok()?;
        let clicks = xinput::EventMask {
            deviceid: xinput::Device::ALL_MASTER.into(),
            mask: vec![xinput::XIEventMask::BUTTON_PRESS],
        };
        connection
            .xinput_xi_select_events(window, &[clicks])
            .ok()?
            .check()
            .ok()?;
        let events = EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::FOCUS_CHANGE
            | EventMask::KEYMAP_STATE;
        connection
            .change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(events))
            .ok()?
            .check()
            .ok()?;
        let marker = connection.generate_id().ok()?;
        connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                marker,
                connection.setup().roots[screen].root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_ONLY,
                COPY_FROM_PARENT,
                &CreateWindowAux::new(),
            )
            .ok()?
            .check()
            .ok()?;
        let mut keyboard = Keyboard::default();
        keyboard.invalidate();
        keyboard.reload();
        Some(Self {
            connection,
            keyboard,
            marker,
            synced: 0,
            log: KeyLog::default(),
        })
    }

    /// The press that GPUI reports as a key-down event now, if the server reported it here: not
    /// one that came before the window's keys were selected.
    pub fn press(&mut self, key: &Keystroke) -> Result<KeyDown, ConnectionError> {
        self.read()?;
        let press = self.log.press_matching(Some(key), false);
        if press != KeyDown::Missing {
            return Ok(press);
        }
        // GPUI read it first, and the server sent it here when it sent it to GPUI.
        self.sync()?;
        Ok(self.log.press_matching(Some(key), true))
    }

    /// Takes the releases before the next press or click, which GPUI may have dropped.
    pub fn settle(&mut self) -> Result<(), ConnectionError> {
        self.read()?;
        self.log.settle();
        // GPUI can read a release before the server has sent it here, and no later key may bring it.
        if self.log.down != Keycodes::default() {
            self.sync()?;
            self.log.settle();
        }
        Ok(())
    }

    /// GPUI reported that the window got the keyboard, or lost it, as the server reported it here
    /// too.
    pub fn focus(&mut self, focused: bool) -> Result<(), ConnectionError> {
        if !focused {
            self.log.captured = Keycodes::default();
        }
        self.read()?;
        if !self.log.focus(focused) {
            self.sync()?;
            self.log.focus(focused);
        }
        Ok(())
    }

    pub(crate) fn watch_last_release(&mut self) -> Option<u8> {
        let code = self.log.last?;
        self.log.watched_releases.insert(code);
        Some(code)
    }

    pub(crate) fn pop_release(&mut self) -> Option<u8> {
        self.log.releases.pop_front()
    }

    /// GPUI reported a click, as the server reported it here too: the keys are as they were then.
    pub fn click(&mut self) -> Result<(), ConnectionError> {
        self.read()?;
        if !self.log.click() {
            self.sync()?;
            self.log.click();
        }
        Ok(())
    }

    /// Reads what the server has sent, as on a scroll, which brings no click: the server holds
    /// none of it for the connection.
    pub fn drain(&mut self) -> Result<(), ConnectionError> {
        self.read().map(drop)
    }

    /// GPUI's last key-down event opened or closed a dialog: until its key comes up, its repeats
    /// are [`Press::latched`], even with Shift pressed meanwhile, and the keyboard's going and
    /// coming back.
    pub fn latch(&mut self) {
        self.log.latch();
    }

    pub(crate) fn capture_press(&mut self) {
        if let Some(code) = self.log.last {
            self.log.captured.insert(code);
        }
    }

    pub(crate) fn last_press(&self) -> Option<u8> {
        self.log.last
    }

    /// Clears a dialog/editor latch on the current press when an owned repeating chord takes it.
    pub(crate) fn unlatch_last(&mut self) {
        if self.log.latched == self.log.last {
            self.log.latched = None;
        }
    }

    /// Whether the key `code` is down, as of the reports taken.
    pub fn is_down(&self, code: u8) -> bool {
        self.log.down.contains(code)
    }

    /// Reads what the server has sent, without waiting for more: whether that has the event that
    /// [`Self::sync`] sent itself last.
    fn read(&mut self) -> Result<bool, ConnectionError> {
        self.keyboard.refresh(&mut self.log);
        let mut synced = false;
        while let Some(event) = self.connection.poll_for_event()? {
            let report = match event {
                Event::KeyPress(key) => {
                    self.keyboard
                        .record_press(key.detail, key.state, &mut self.log);
                    continue;
                }
                Event::KeyRelease(key) => Report::Release(key.detail),
                Event::FocusIn(_) => Report::Focus(true),
                Event::FocusOut(_) => Report::Focus(false),
                Event::KeymapNotify(keymap) => Report::Keymap(Keycodes::keymap(&keymap.keys)),
                // Not the wheel's, which GPUI reports as a scroll.
                Event::XinputButtonPress(button) if matches!(button.detail, 1..=3 | 8 | 9) => {
                    Report::Click
                }
                Event::XkbStateNotify(state) => {
                    self.keyboard.report(state);
                    continue;
                }
                Event::XkbMapNotify(_) | Event::XkbNewKeyboardNotify(_) => {
                    self.keyboard.invalidate();
                    continue;
                }
                Event::ClientMessage(message) if message.window == self.marker => {
                    synced |= message.data.as_data32()[0] == self.synced;
                    continue;
                }
                _ => continue,
            };
            self.log.push(report);
        }
        Ok(synced)
    }

    /// Reads all that the server sent before now, waiting for it [`SYNC`] at most: the server
    /// sends the event that the viewer sends itself after all that it sent before.
    fn sync(&mut self) -> Result<(), ConnectionError> {
        self.synced = self.synced.wrapping_add(1);
        let marker =
            ClientMessageEvent::new(32, self.marker, AtomEnum::NONE, [self.synced, 0, 0, 0, 0]);
        // With no event mask, it goes to the window's own client.
        self.connection
            .send_event(false, self.marker, EventMask::NO_EVENT, marker)?;
        self.connection.flush()?;
        let deadline = Instant::now() + SYNC;
        while !self.read()? {
            let Some(left) = deadline
                .checked_duration_since(Instant::now())
                .and_then(|left| Timespec::try_from(left).ok())
            else {
                break;
            };
            match poll(
                &mut [PollFd::new(&self.connection, PollFlags::IN)],
                Some(&left),
            ) {
                Ok(_) | Err(Errno::INTR) => {}
                Err(error) => return Err(ConnectionError::IoError(error.into())),
            }
        }
        Ok(())
    }
}

/// Has the server send `connection` a key held down as its presses alone, then one release.
fn repeats_detectably(connection: &impl Connection) -> bool {
    let repeats = PerClientFlag::DETECTABLE_AUTO_REPEAT;
    let none = 0u32.into();
    connection
        .xkb_per_client_flags(ID::USE_CORE_KBD.into(), repeats, repeats, none, none, none)
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .is_some_and(|flags| flags.value.contains(repeats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Report::{Click, Focus, Keymap, Modifier, Press as Down, Release as Up};

    const BRACKET: u8 = 34;
    const CTRL: u8 = 37;
    const A: u8 = 38;
    const F: u8 = 41;
    const SHIFT: u8 = 50;
    const X: u8 = 53;
    const SLASH: u8 = 61;
    const SPACE: u8 = 65;
    const CAPS: u8 = 66;

    fn reported(reports: &[Report]) -> KeyLog {
        let mut log = KeyLog::default();
        for report in reports {
            log.push(*report);
        }
        log
    }

    fn press(code: u8, repeat: bool) -> KeyDown {
        KeyDown::Observed(Press {
            code,
            repeat,
            latched: false,
        })
    }

    #[test]
    fn watched_releases_survive_a_batch_gpui_only_reports_one_of() {
        let mut log = reported(&[Down(F), Down(A), Up(A), Up(F)]);
        assert_eq!(log.press(), press(F, false));
        log.watched_releases.insert(F);
        assert_eq!(log.press(), press(A, false));
        log.watched_releases.insert(A);
        log.settle();
        assert_eq!(log.releases.into_iter().collect::<Vec<_>>(), [A, F]);
    }

    fn latched(code: u8) -> KeyDown {
        KeyDown::Observed(Press {
            code,
            repeat: true,
            latched: true,
        })
    }

    fn keys(codes: &[u8]) -> Keycodes {
        let mut keys = Keycodes::default();
        for code in codes {
            keys.insert(*code);
        }
        keys
    }

    #[test]
    fn a_press_repeats_its_key_only_until_the_key_comes_up() {
        let mut log = reported(&[
            Down(SLASH),
            Down(SLASH),
            Down(SLASH),
            Up(SLASH),
            Down(SLASH),
        ]);
        assert_eq!(log.press(), press(SLASH, false));
        assert_eq!(log.press(), press(SLASH, true));
        assert_eq!(log.press(), press(SLASH, true));
        assert_eq!(log.press(), press(SLASH, false));
        assert_eq!(log.press(), KeyDown::Missing);
    }

    #[test]
    fn each_key_down_event_takes_one_press_and_leaves_the_rest() {
        // `/` let go and pressed again 5 ms later, while the thread is stopped, so that GPUI reads
        // both together and drops the release: the first key-down event takes the first press
        // alone, and the second, after the release, does not repeat it.
        let mut log = reported(&[Down(SLASH), Up(SLASH), Down(SLASH), Up(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        assert_eq!(
            log.reports,
            [(Up(SLASH), 1), (Down(SLASH), 1), (Up(SLASH), 1)]
        );
        assert_eq!(log.press(), press(SLASH, false));
        log.settle();
        assert!(log.reports.is_empty() && !log.down.contains(SLASH));
        // A modifier's press is no key-down event.
        let mut log = reported(&[Modifier, Down(A), Down(X)]);
        assert_eq!(log.press(), press(A, false));
        assert_eq!(log.press(), press(X, false));
    }

    #[test]
    fn a_key_let_go_just_before_a_modifier_comes_up() {
        // Ctrl+F opens Find, and `f` comes up 40 ms before Ctrl, both while the thread is stopped:
        // GPUI drops the release of `f`, and its next press still does not repeat it.
        let mut log = reported(&[Modifier, Down(F), Up(F), Up(CTRL)]);
        assert_eq!(log.press(), press(F, false));
        log.push(Down(F));
        assert_eq!(log.press(), press(F, false));
        // Ctrl let go while `f` repeats: its repeats still repeat it.
        let mut log = reported(&[Modifier, Down(F), Down(F), Up(CTRL), Down(F)]);
        assert_eq!(log.press(), press(F, false));
        assert_eq!(log.press(), press(F, true));
        assert_eq!(log.press(), press(F, true));
    }

    #[test]
    fn a_latched_key_repeats_to_no_effect_until_it_comes_up() {
        // `/` opens Find, and its repeats are latched, with Shift pressed meanwhile too, which
        // makes them `?`, and Ctrl let go.
        let mut log = reported(&[
            Down(SLASH),
            Down(SLASH),
            Modifier,
            Down(SLASH),
            Up(SHIFT),
            Down(SLASH),
            Up(SLASH),
            Down(SLASH),
        ]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        assert_eq!(log.press(), latched(SLASH));
        assert_eq!(log.press(), latched(SLASH));
        assert_eq!(log.press(), latched(SLASH));
        // Let go, it acts at its next press.
        assert_eq!(log.press(), press(SLASH, false));
        // Another key's press ends the latch, as a modifier's does not.
        let mut log = reported(&[Down(SLASH), Down(A), Down(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        assert_eq!(log.press(), press(A, false));
        assert_eq!(log.press(), press(SLASH, true));
        // A key-down event that the record lacks latches nothing.
        let mut log = reported(&[Down(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        assert_eq!(log.press(), KeyDown::Missing);
        log.latch();
        assert_eq!(log.latched, None);
    }

    #[test]
    fn a_captured_step_stays_consumed_across_another_press_until_release() {
        let mut log = reported(&[Down(F), Down(A), Down(F), Up(F), Down(F)]);
        assert_eq!(log.press(), press(F, false));
        log.captured.insert(log.last.unwrap());
        assert_eq!(log.press(), press(A, false));
        assert_eq!(log.press(), latched(F));
        assert_eq!(log.press(), press(F, false));
    }

    #[test]
    fn a_key_held_as_the_keyboard_leaves_and_comes_back_stays_down_and_latched() {
        // `/` held down opens Find, and the keyboard leaves while it repeats, and comes back with
        // `/` still down: its repeats there do nothing, as before it left, live or queued.
        let mut log = reported(&[Down(SLASH), Down(SLASH), Focus(false)]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        assert_eq!(log.press(), latched(SLASH));
        assert!(log.focus(false) && log.down.contains(SLASH));
        for report in [Focus(true), Keymap(keys(&[SLASH])), Down(SLASH), Up(SLASH)] {
            log.push(report);
        }
        assert!(log.focus(true) && log.reports.len() == 2);
        assert_eq!(log.press(), latched(SLASH));
        log.settle();
        assert_eq!((log.down, log.latched), (Keycodes::default(), None));
        // Let go while another window has the keyboard, it acts at its next press, even queued
        // right behind the keyboard's return, and so does a key pressed and let go there.
        let mut log = reported(&[Modifier, Down(F), Down(A), Up(A), Down(F), Focus(false)]);
        assert_eq!(log.press(), press(F, false));
        log.latch();
        assert_eq!(log.press(), press(A, false));
        assert_eq!(log.press(), press(F, true));
        log.latch();
        assert!(log.focus(false));
        for report in [Focus(true), Keymap(keys(&[A])), Down(F), Down(A)] {
            log.push(report);
        }
        assert_eq!(log.press(), press(F, false));
        assert_eq!(log.press(), press(A, false));
        // The pointer coming in reports the keys down too.
        let mut log = reported(&[Down(X), Keymap(keys(&[CTRL])), Down(X)]);
        assert_eq!(log.press(), press(X, false));
        assert_eq!(log.press(), press(X, false));
    }

    #[test]
    fn the_keyboards_return_and_the_keys_behind_it_come_in_order() {
        // The keyboard comes back while the thread is stopped, with `/` let go and pressed again
        // 5 ms later behind it.
        let mut log = reported(&[Focus(true), Keymap(keys(&[])), Down(SLASH), Up(SLASH)]);
        log.push(Down(SLASH));
        assert!(log.focus(true));
        assert_eq!(log.press(), press(SLASH, false));
        assert_eq!(log.press(), press(SLASH, false));
    }

    #[test]
    fn a_change_of_the_keyboard_takes_the_presses_that_no_key_down_event_took() {
        // An input method kept `a` and `x`: each change of the keyboard that GPUI reports takes
        // what came up to it, which lines the record up with GPUI's key-down events again. A
        // change that has not come takes nothing.
        let mut log = reported(&[
            Down(A),
            Up(A),
            Down(X),
            Focus(false),
            Focus(true),
            Keymap(keys(&[])),
            Down(SLASH),
        ]);
        assert!(log.focus(false));
        assert_eq!(
            log.reports,
            [(Focus(true), 1), (Keymap(keys(&[])), 1), (Down(SLASH), 1)]
        );
        assert!(!log.focus(false) && log.reports.len() == 3);
        assert!(log.focus(true));
        assert_eq!(log.press(), press(SLASH, false));
        assert!(!log.focus(true) && !log.down.contains(X));
    }

    #[test]
    fn space_comes_up_before_the_next_press_or_click_but_not_past_it() {
        // Space let go just before `x`, while the thread is stopped: GPUI drops its release, and
        // the record lets Space up before the next click.
        let mut log = reported(&[Down(SPACE), Down(X), Up(SPACE), Up(X), Click]);
        assert_eq!(log.press(), press(SPACE, false));
        assert_eq!(log.press(), press(X, false));
        log.settle();
        assert!(!log.down.contains(SPACE) && !log.down.contains(X));
        assert!(log.click() && log.reports.is_empty());
        // Space let go, then `a` pressed and let go 20 ms later: Space comes up before `a`'s
        // key-down event, which the release leaves to take its own press.
        let mut log = reported(&[Down(SPACE), Up(SPACE), Down(A), Up(A)]);
        assert_eq!(log.press(), press(SPACE, false));
        log.settle();
        assert!(!log.down.contains(SPACE));
        assert_eq!(log.press(), press(A, false));
        // A release behind a press that GPUI has yet to report waits for it, and so does one
        // behind a change of the keyboard.
        let mut log = reported(&[Down(SPACE), Down(A), Up(SPACE), Focus(false), Up(A)]);
        assert_eq!(log.press(), press(SPACE, false));
        log.settle();
        assert!(log.down.contains(SPACE));
        assert_eq!(log.press(), press(A, false));
        log.settle();
        assert!(!log.down.contains(SPACE) && log.down.contains(A));
        assert_eq!(log.reports, [(Focus(false), 1), (Up(A), 1)]);
        // Neither half of a modifier-only tap needs to wait for the next callback.
        let log = reported(&[Modifier, Up(CTRL), Down(A)]);
        assert_eq!(log.reports, [(Down(A), 1)]);
        // Space held over a drag, behind `x` tapped, comes up after the click, not with `x`.
        let mut log = reported(&[Down(SPACE), Down(X), Up(X), Click, Up(SPACE)]);
        assert_eq!(log.press(), press(SPACE, false));
        assert_eq!(log.press(), press(X, false));
        log.settle();
        assert!(log.down.contains(SPACE) && !log.down.contains(X));
        assert!(log.click() && log.down.contains(SPACE));
        log.settle();
        assert!(!log.down.contains(SPACE) && !log.click());
    }

    #[test]
    fn modifier_taps_do_not_displace_releases_or_held_enter() {
        const ENTER: u8 = 36;
        let mut log = reported(&[Down(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        log.push(Up(SLASH));
        for _ in 0..513 {
            log.push(Modifier);
            log.push(Up(SHIFT));
        }
        log.push(Down(SLASH));
        assert_eq!(log.press(), press(SLASH, false));
        log.push(Up(SLASH));
        log.push(Down(ENTER));
        assert_eq!(log.press(), press(ENTER, false));
        log.latch();
        for _ in 0..513 {
            log.push(Modifier);
            log.push(Up(SHIFT));
            log.push(Down(ENTER));
        }
        for _ in 0..513 {
            assert_eq!(log.press(), latched(ENTER));
        }
    }

    #[test]
    fn queued_shifted_repeats_keep_the_slash_latch_until_release() {
        let mut log = reported(&[Down(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        log.push(Modifier);
        for _ in 0..562 {
            log.push(Down(SLASH));
        }
        for _ in 0..800 {
            log.push(Keymap(keys(&[SLASH, SHIFT])));
        }
        log.push(Up(SLASH));
        log.push(Down(A));
        assert_eq!(log.reports.len(), 4);
        for _ in 0..562 {
            assert_eq!(log.press(), latched(SLASH));
        }
        assert_eq!(log.press(), press(A, false));
        assert!(!log.down.contains(SLASH) && log.latched.is_none());
    }

    #[test]
    fn distinct_overflow_applies_releases_but_cannot_take_a_later_press_early() {
        let mut log = reported(&[Down(SLASH)]);
        assert_eq!(log.press(), press(SLASH, false));
        log.latch();
        for _ in 0..3 {
            log.push(Down(SLASH));
        }
        log.push(Up(SLASH));
        for _ in 0..REPORTS / 2 {
            log.push(Down(A));
            log.push(Up(A));
        }
        log.push(Down(SLASH));
        assert_eq!(log.reports.len(), REPORTS);
        assert!(!log.down.contains(SLASH) && log.latched.is_none());
        for _ in 0..4 {
            assert_eq!(log.press(), KeyDown::Overflow);
        }
        for _ in 1..REPORTS / 2 {
            assert_eq!(log.press(), press(A, false));
        }
        assert_eq!(log.press(), press(SLASH, false));
    }

    #[test]
    fn overflow_does_not_mistake_a_later_focus_or_click_for_an_evicted_one() {
        let mut log = reported(&[Focus(true), Click]);
        for _ in 0..REPORTS {
            log.push(Down(A));
            log.push(Up(A));
        }
        log.push(Focus(true));
        log.push(Click);
        log.push(Down(SLASH));
        assert!(log.focus(true) && log.click());
        assert_eq!(log.press(), KeyDown::Overflow);
        assert!(log.focus(true) && log.click());
        assert_eq!(log.press(), press(SLASH, false));
    }

    #[test]
    fn a_keymap_events_bits_name_keycodes_from_8() {
        let mut bits = [0; 31];
        bits[0] = 1;
        bits[6] = 1 << 5;
        bits[30] = 1 << 7;
        assert_eq!(Keycodes::keymap(&bits), keys(&[8, SLASH, 255]));
    }

    #[test]
    fn a_modifier_is_a_key_whose_keysym_is_a_modifiers_at_the_level_it_types() {
        let mut classifier = test_classifier(true);
        let none = KeyButMask::default();
        assert!(classifier.modifier(SHIFT, none));
        assert!(!classifier.modifier(CAPS, none));
        assert!(classifier.modifier(CAPS, KeyButMask::SHIFT));
        assert!(!classifier.modifier(SLASH, KeyButMask::SHIFT));
        // Caps Lock locked picks no level of a key whose type leaves Lock out.
        classifier.state.update_mask(0, 0, 2, 0, 0, 0);
        assert!(!classifier.modifier(CAPS, KeyButMask::LOCK));
        assert!(classifier.modifier(CAPS, KeyButMask::SHIFT | KeyButMask::LOCK));
    }

    #[test]
    fn a_keymap_swap_reclassifies_presses_still_waiting_for_gpui() {
        let (sender, receiver) = mpsc::channel();
        let mut keyboard = Keyboard {
            classifier: Some(test_classifier(true)),
            pending: Some(receiver),
            ..Keyboard::default()
        };
        let mut log = KeyLog::default();
        let mods = KeyButMask::default();
        keyboard.record_press(CAPS, mods, &mut log);
        assert_eq!(log.press(), press(CAPS, false));
        log.push(Up(CAPS));
        keyboard.record_press(CAPS, mods, &mut log);
        log.push(Up(CAPS));
        keyboard.record_press(SLASH, mods, &mut log);

        sender.send(Some(test_classifier(false))).unwrap();
        keyboard.refresh(&mut log);
        assert_eq!(log.press(), press(SLASH, false));
    }

    #[test]
    fn a_stale_caps_tap_cannot_take_the_callback_for_held_slash() {
        let (_sender, receiver) = mpsc::channel();
        let mut keyboard = Keyboard {
            classifier: Some(test_classifier(true)),
            pending: Some(receiver),
            ..Keyboard::default()
        };
        let mut log = KeyLog::default();
        let mods = KeyButMask::default();
        keyboard.record_press(CAPS, mods, &mut log);
        log.push(Up(CAPS));
        keyboard.record_press(SLASH, mods, &mut log);
        let mut key = Keystroke {
            modifiers: Default::default(),
            key: "z".into(),
            key_char: None,
        };
        // This callback may be a formerly-modifier key, absent under the old map.
        // Its press must not take the buffered slash.
        assert_eq!(log.press_matching(Some(&key), true), KeyDown::Missing);
        key.key = "/".into();
        assert_eq!(log.press_matching(Some(&key), true), press(SLASH, false));
        log.latch();
        keyboard.record_press(SLASH, KeyButMask::SHIFT, &mut log);
        key.key = "?".into();
        assert_eq!(log.press_matching(Some(&key), true), latched(SLASH));
    }

    #[test]
    fn remapped_presses_do_not_shift_key_down_callbacks_after_reload() {
        for (presses, modifiers) in [(1, false), (3, false), (3, true)] {
            let (sender, receiver) = mpsc::channel();
            let mut keyboard = Keyboard {
                classifier: Some(test_classifier(true)),
                pending: Some(receiver),
                ..Keyboard::default()
            };
            let mut log = KeyLog::default();
            let mods = KeyButMask::default();
            let mut key = Keystroke {
                modifiers: Default::default(),
                key: "]".into(),
                key_char: None,
            };
            for i in 0..presses {
                if modifiers {
                    for code in [SHIFT, CAPS] {
                        keyboard.record_press(code, mods, &mut log);
                        log.push(Up(code));
                    }
                }
                keyboard.record_press(BRACKET, mods, &mut log);
                assert_eq!(log.press_matching(Some(&key), false), KeyDown::Missing);
                assert_eq!(log.press_matching(Some(&key), true), KeyDown::Missing);
                if i == 0 && presses > 1 {
                    log.push(Up(BRACKET));
                }
            }
            // A press that has not had its callback must survive the reload.
            if presses > 1 {
                keyboard.record_press(SLASH, mods, &mut log);
            }
            sender
                .send(Some(classifier_with_bracket(!modifiers, "bracketright")))
                .unwrap();
            keyboard.refresh(&mut log);
            if presses == 1 {
                keyboard.record_press(SLASH, mods, &mut log);
            }
            key.key = "/".into();
            assert_eq!(log.press_matching(Some(&key), true), press(SLASH, false));
            log.latch();
            keyboard.record_press(SLASH, mods, &mut log);
            assert_eq!(log.press_matching(Some(&key), true), latched(SLASH));

            keyboard.record_press(BRACKET, mods, &mut log);
            key.key = "]".into();
            assert_eq!(log.press_matching(Some(&key), true), press(BRACKET, true));
        }
    }

    #[test]
    fn a_click_clears_misses_before_it_without_discarding_later_presses() {
        let (sender, receiver) = mpsc::channel();
        let mut keyboard = Keyboard {
            classifier: Some(test_classifier(true)),
            pending: Some(receiver),
            ..Keyboard::default()
        };
        let mut log = KeyLog::default();
        let mods = KeyButMask::default();
        let mut key = Keystroke {
            modifiers: Default::default(),
            key: "]".into(),
            key_char: None,
        };
        keyboard.record_press(BRACKET, mods, &mut log);
        assert_eq!(log.press_matching(Some(&key), true), KeyDown::Missing);
        log.push(Up(BRACKET));
        log.push(Click);
        keyboard.record_press(SLASH, mods, &mut log);
        assert!(log.click());

        sender
            .send(Some(classifier_with_bracket(true, "bracketright")))
            .unwrap();
        keyboard.refresh(&mut log);
        key.key = "/".into();
        assert_eq!(log.press_matching(Some(&key), true), press(SLASH, false));
    }

    #[test]
    fn a_failed_reload_keeps_the_last_keymap() {
        let (sender, receiver) = mpsc::channel();
        let mut keyboard = Keyboard {
            classifier: Some(test_classifier(true)),
            pending: Some(receiver),
            ..Keyboard::default()
        };
        let mut log = KeyLog::default();
        sender.send(None).unwrap();
        keyboard.record_press(CAPS, KeyButMask::default(), &mut log);
        assert_eq!(log.press(), press(CAPS, false));
        assert!(keyboard.pending.is_none());
    }

    fn test_classifier(shifted_caps: bool) -> Classifier {
        classifier_with_bracket(shifted_caps, "bracketleft")
    }

    fn classifier_with_bracket(shifted_caps: bool, bracket: &str) -> Classifier {
        // Caps types Escape only at the unshifted level under `caps:escape_shifted_capslock`.
        let keymap = r#"xkb_keymap {
            xkb_keycodes {
                minimum = 8; maximum = 255; <AD11> = 34; <LFSH> = 50; <AB10> = 61; <CAPS> = 66;
            };
            xkb_types {
                type "ONE_LEVEL" { modifiers = none; level_name[Level1] = "Any"; };
                type "TWO_LEVEL" {
                    modifiers = Shift; map[Shift] = Level2;
                    level_name[Level1] = "Base"; level_name[Level2] = "Shift";
                };
            };
            xkb_compat {
                interpret Shift_L { action = SetMods(modifiers = Shift); };
                interpret Caps_Lock { action = LockMods(modifiers = Lock); };
            };
            xkb_symbols {
                key <AD11> { [ bracketleft ] };
                key <LFSH> { [ Shift_L ] };
                key <AB10> { type = "TWO_LEVEL", [ slash, question ] };
                key <CAPS> { type = "TWO_LEVEL", [ Escape, Caps_Lock ] };
                modifier_map Shift { <LFSH> };
                modifier_map Lock { <CAPS> };
            };
        };"#;
        let context = xkbc::Context::new(
            xkbc::CONTEXT_NO_DEFAULT_INCLUDES | xkbc::CONTEXT_NO_ENVIRONMENT_NAMES,
        );
        let keymap = keymap.replace("bracketleft", bracket);
        let keymap = if shifted_caps {
            keymap
        } else {
            keymap.replace("[ Escape, Caps_Lock ]", "[ Caps_Lock, Caps_Lock ]")
        };
        let keymap = xkbc::Keymap::new_from_string(
            &context,
            keymap,
            xkbc::KEYMAP_FORMAT_TEXT_V1,
            xkbc::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the keymap compiles");
        Classifier {
            state: xkbc::State::new(&keymap),
            event: xkbc::State::new(&keymap),
        }
    }
}
