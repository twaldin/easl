//! A GPUI app of its own on a thread of its own, with one window that no display shows. Its frames
//! are drawn by the renderer of a real window, but only into pictures. So the app's own thread, and
//! what the user sees, never wait for a picture.

use futures_channel::oneshot;
use gpui::{
    Action, AnyWindowHandle, App, Application, ApplicationHandle, BackgroundExecutor, Bounds, Capslock, ClipboardItem,
    CursorStyle, DevicePixels, DispatchEventResult, DummyKeyboardMapper, Entity, ForegroundExecutor, GpuSpecs, Keymap,
    Menu, MenuItem, Modifiers, OperatingSystem, PathPromptOptions, Pixels, Platform, PlatformAtlas, PlatformDispatcher,
    PlatformDisplay, PlatformHeadlessRenderer, PlatformInfo, PlatformInput, PlatformInputHandler, PlatformKeyboardLayout,
    PlatformKeyboardMapper, PlatformTarget, PlatformTextSystem, PlatformWindow, Point, Priority, PromptButton, PromptLevel,
    Render, RequestFrameOptions, Result, RunnableVariant, Scene, Size, Task, TextRenderingMode, ThermalState, Window,
    WindowAppearance, WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowHandle, WindowOptions, WindowParams,
    WindowVisibility, px, size,
};
use gpui_wgpu::WgpuHeadlessRenderer;
use image::RgbaImage;
use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle};
use std::{
    cell::RefCell,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, OnceLock, mpsc},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

/// Whether this app can draw without a window.
pub(crate) const DRAWS: bool = true;

/// What an offscreen app shares with the app that shows windows: its fonts and its worker threads.
struct Shared {
    text: Arc<dyn PlatformTextSystem>,
    workers: Arc<dyn PlatformDispatcher>,
}

static SHARED: OnceLock<Shared> = OnceLock::new();

/// Lends `platform`'s fonts and workers to the offscreen apps of this process.
pub(crate) fn share(platform: &dyn Platform) {
    let _ = SHARED.set(Shared { text: platform.text_system(), workers: platform.background_executor().dispatcher().clone() });
}

/// The app, and its one window with a `V` in it. It belongs to the thread that made it.
pub(crate) struct Offscreen<V> {
    app: ApplicationHandle,
    surface: Rc<Surface>,
    window: WindowHandle<V>,
    tasks: mpsc::Receiver<RunnableVariant>,
}

impl<V: Render> Offscreen<V> {
    pub(crate) fn new(build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static) -> Result<Self> {
        let Some(shared) = SHARED.get() else { return absent() };
        let surface = Rc::new(Surface {
            renderer: RefCell::new(WgpuHeadlessRenderer::new()?),
            state: RefCell::new(SurfaceState { size: size(px(1.), px(1.)), scale: 1., input: None }),
            picture: RefCell::new(None),
            frame: RefCell::new(None),
            resized: RefCell::new(None),
        });
        let (send, tasks) = mpsc::channel();
        let dispatcher = Arc::new(Dispatcher { thread: thread::current().id(), workers: shared.workers.clone(), tasks: send });
        let opened = Rc::new(RefCell::new(None));
        let app = Application::new_inaccessible(Rc::new(Desk { surface: surface.clone(), dispatcher, text: shared.text.clone() }))
            .run_embedded({
                let opened = opened.clone();
                move |cx| {
                    cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
                    *opened.borrow_mut() = Some(cx.open_window(WindowOptions::default(), build));
                }
            });
        let window = opened.take().expect("the launch callback ran")?;
        Ok(Self { app, surface, window, tasks })
    }

    pub(crate) fn update<R>(&self, update: impl FnOnce(&mut V, &mut Window, &mut gpui::Context<V>) -> R) -> R {
        self.app.update(|cx| self.window.update(cx, update)).expect("the window is never closed")
    }

    /// Makes the window `width` by `height` points, of `scale` pixels each.
    pub(crate) fn resize(&self, [width, height]: [f64; 2], scale: f32) {
        {
            let mut state = self.surface.state.borrow_mut();
            (state.size, state.scale) = (size(px(width as f32), px(height as f32)), scale);
        }
        let callback = self.surface.resized.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback(self.surface.state.borrow().size, scale);
            *self.surface.resized.borrow_mut() = Some(callback);
        }
    }

    /// Draws a frame, and its picture if `size` tells how many pixels that has.
    pub(crate) fn frame(&self, size: Option<[u32; 2]>) -> Option<Result<RgbaImage>> {
        self.update(|_, window, _| window.refresh());
        *self.surface.picture.borrow_mut() = size.map(Picture::Wanted);
        let mut callback = self.surface.frame.borrow_mut().take().expect("the window asks for frames");
        callback(RequestFrameOptions { require_presentation: true, ..Default::default() });
        *self.surface.frame.borrow_mut() = Some(callback);
        match self.surface.picture.take() {
            Some(Picture::Drawn(picture)) => Some(picture),
            _ => None,
        }
    }

    /// Runs what the app has to do, and waits for that until `until`. False: nothing came.
    pub(crate) fn turn(&self, until: Instant) -> bool {
        let Ok(task) = self.tasks.recv_timeout(until.saturating_duration_since(Instant::now())) else { return false };
        task.run();
        while let Ok(task) = self.tasks.try_recv() {
            task.run();
        }
        true
    }
}

enum Picture {
    Wanted([u32; 2]),
    Drawn(Result<RgbaImage>),
}

type OnFrame = Box<dyn FnMut(RequestFrameOptions)>;
type OnResize = Box<dyn FnMut(Size<Pixels>, f32)>;

struct SurfaceState {
    size: Size<Pixels>,
    scale: f32,
    input: Option<PlatformInputHandler>,
}

struct Surface {
    renderer: RefCell<WgpuHeadlessRenderer>,
    state: RefCell<SurfaceState>,
    picture: RefCell<Option<Picture>>,
    frame: RefCell<Option<OnFrame>>,
    resized: RefCell<Option<OnResize>>,
}

/// The app's window, as GPUI has it.
struct Sheet(Rc<Surface>);

impl HasWindowHandle for Sheet {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl HasDisplayHandle for Sheet {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::NotSupported)
    }
}

impl PlatformWindow for Sheet {
    fn bounds(&self) -> Bounds<Pixels> {
        Bounds { origin: Point::default(), size: self.content_size() }
    }
    fn is_maximized(&self) -> bool {
        false
    }
    fn window_bounds(&self) -> WindowBounds {
        WindowBounds::Windowed(self.bounds())
    }
    fn content_size(&self) -> Size<Pixels> {
        self.0.state.borrow().size
    }
    fn resize(&mut self, _: Size<Pixels>) {}
    fn scale_factor(&self) -> f32 {
        self.0.state.borrow().scale
    }
    fn appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }
    fn display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }
    fn mouse_position(&self) -> Point<Pixels> {
        // Over nothing.
        Point::new(px(-1e6), px(-1e6))
    }
    fn modifiers(&self) -> Modifiers {
        Modifiers::default()
    }
    fn capslock(&self) -> Capslock {
        Capslock::default()
    }
    fn set_input_handler(&mut self, input: PlatformInputHandler) {
        self.0.state.borrow_mut().input = Some(input);
    }
    fn take_input_handler(&mut self) -> Option<PlatformInputHandler> {
        self.0.state.borrow_mut().input.take()
    }
    fn prompt(&self, _: PromptLevel, _: &str, _: Option<&str>, _: &[PromptButton]) -> Option<oneshot::Receiver<usize>> {
        None
    }
    fn activate(&self) {}
    fn is_active(&self) -> bool {
        false
    }
    fn visibility(&self) -> WindowVisibility {
        WindowVisibility::Visible
    }
    fn is_hovered(&self) -> bool {
        false
    }
    fn background_appearance(&self) -> WindowBackgroundAppearance {
        WindowBackgroundAppearance::Opaque
    }
    fn set_title(&mut self, _: &str) {}
    fn set_background_appearance(&self, _: WindowBackgroundAppearance) {}
    fn minimize(&self) {}
    fn zoom(&self) {}
    fn toggle_fullscreen(&self) {}
    fn is_fullscreen(&self) -> bool {
        false
    }
    fn on_request_frame(&self, callback: OnFrame) {
        *self.0.frame.borrow_mut() = Some(callback);
    }
    fn on_input(&self, _: Box<dyn FnMut(PlatformInput) -> DispatchEventResult>) {}
    fn on_active_status_change(&self, _: Box<dyn FnMut(bool)>) {}
    fn on_visibility_change(&self, _: Box<dyn FnMut(WindowVisibility)>) {}
    fn on_hover_status_change(&self, _: Box<dyn FnMut(bool)>) {}
    fn on_resize(&self, callback: OnResize) {
        *self.0.resized.borrow_mut() = Some(callback);
    }
    fn on_moved(&self, _: Box<dyn FnMut()>) {}
    fn on_display_changed(&self, _: Box<dyn FnMut()>) {}
    fn on_should_close(&self, _: Box<dyn FnMut() -> bool>) {}
    fn on_hit_test_window_control(&self, _: Box<dyn FnMut() -> Option<WindowControlArea>>) {}
    fn on_close(&self, _: Box<dyn FnOnce()>) {}
    fn on_appearance_changed(&self, _: Box<dyn FnMut()>) {}
    fn draw(&self, scene: &Scene) {
        let mut picture = self.0.picture.borrow_mut();
        if let Some(Picture::Wanted([width, height])) = *picture {
            let pixels = size(DevicePixels(width as i32), DevicePixels(height as i32));
            *picture = Some(Picture::Drawn(self.0.renderer.borrow_mut().render_scene_to_image(scene, pixels)));
        }
    }
    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.renderer.borrow().sprite_atlas()
    }
    fn is_subpixel_rendering_supported(&self) -> bool {
        false
    }
    fn gpu_specs(&self) -> Option<GpuSpecs> {
        None
    }
    fn update_ime_position(&self, _: Bounds<Pixels>) {}
}

/// Background work goes to the workers of the app that shows windows.
struct Dispatcher {
    thread: ThreadId,
    workers: Arc<dyn PlatformDispatcher>,
    tasks: mpsc::Sender<RunnableVariant>,
}

impl PlatformDispatcher for Dispatcher {
    fn is_main_thread(&self) -> bool {
        thread::current().id() == self.thread
    }
    fn dispatch(&self, runnable: RunnableVariant, priority: Priority) {
        self.workers.dispatch(runnable, priority);
    }
    fn dispatch_on_main_thread(&self, runnable: RunnableVariant, _: Priority) {
        if let Err(mpsc::SendError(runnable)) = self.tasks.send(runnable) {
            // The app is gone, and what the task holds may only be dropped on its thread.
            std::mem::forget(runnable);
        }
    }
    fn dispatch_after(&self, duration: Duration, runnable: RunnableVariant) {
        self.workers.dispatch_after(duration, runnable);
    }
    fn spawn_realtime(&self, f: Box<dyn FnOnce() + Send>) {
        self.workers.spawn_realtime(f);
    }
}

struct Layout;

impl PlatformKeyboardLayout for Layout {
    fn id(&self) -> &str {
        ""
    }
    fn name(&self) -> &str {
        ""
    }
}

/// The platform of an app without a desktop.
struct Desk {
    surface: Rc<Surface>,
    dispatcher: Arc<Dispatcher>,
    text: Arc<dyn PlatformTextSystem>,
}

fn absent<T>() -> Result<T> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported).into())
}

fn unasked<T>() -> oneshot::Receiver<Result<Option<T>>> {
    oneshot::channel().1
}

impl Platform for Desk {
    fn platform_info(&self) -> PlatformInfo {
        PlatformInfo { os: OperatingSystem::Linux, target: PlatformTarget::Native }
    }
    fn background_executor(&self) -> BackgroundExecutor {
        BackgroundExecutor::new(self.dispatcher.clone())
    }
    fn foreground_executor(&self) -> ForegroundExecutor {
        ForegroundExecutor::new(self.dispatcher.clone())
    }
    fn text_system(&self) -> Arc<dyn PlatformTextSystem> {
        self.text.clone()
    }
    fn run(&self, launched: Box<dyn FnOnce()>) {
        launched();
    }
    fn quit(&self) {}
    fn restart(&self, _: Option<PathBuf>, _: Vec<OsString>) {}
    fn activate(&self, _: bool) {}
    fn hide(&self) {}
    fn hide_other_apps(&self) {}
    fn unhide_other_apps(&self) {}
    fn displays(&self) -> Vec<Rc<dyn PlatformDisplay>> {
        Vec::new()
    }
    fn primary_display(&self) -> Option<Rc<dyn PlatformDisplay>> {
        None
    }
    fn on_displays_changed(&self, _: Box<dyn FnMut()>) {}
    fn active_window(&self) -> Option<AnyWindowHandle> {
        None
    }
    fn open_window(&self, _: AnyWindowHandle, _: WindowParams) -> Result<Box<dyn PlatformWindow>> {
        Ok(Box::new(Sheet(self.surface.clone())))
    }
    fn window_appearance(&self) -> WindowAppearance {
        WindowAppearance::Dark
    }
    fn open_url(&self, _: &str) {}
    fn on_open_urls(&self, _: Box<dyn FnMut(Vec<String>)>) {}
    fn register_url_scheme(&self, _: &str) -> Task<Result<()>> {
        Task::ready(absent())
    }
    fn prompt_for_paths(&self, _: PathPromptOptions) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        unasked()
    }
    fn prompt_for_new_path(&self, _: &Path, _: Option<&str>) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        unasked()
    }
    fn can_select_mixed_files_and_dirs(&self) -> bool {
        false
    }
    fn reveal_path(&self, _: &Path) {}
    fn open_with_system(&self, _: &Path) {}
    fn on_quit(&self, _: Box<dyn FnMut() -> bool>) {}
    fn on_reopen(&self, _: Box<dyn FnMut()>) {}
    fn on_system_sleep(&self, _: Box<dyn FnMut()>) {}
    fn on_system_wake(&self, _: Box<dyn FnMut()>) {}
    fn set_menus(&self, _: Vec<Menu>, _: &Keymap) {}
    fn set_dock_menu(&self, _: Vec<MenuItem>, _: &Keymap) {}
    fn on_app_menu_action(&self, _: Box<dyn FnMut(&dyn Action)>) {}
    fn on_will_open_app_menu(&self, _: Box<dyn FnMut()>) {}
    fn on_validate_app_menu_command(&self, _: Box<dyn FnMut(&dyn Action) -> bool>) {}
    fn thermal_state(&self) -> ThermalState {
        ThermalState::Nominal
    }
    fn on_thermal_state_change(&self, _: Box<dyn FnMut()>) {}
    fn prevent_idle_sleep(&self, _: &str) -> Task<Result<gpui::ActivityGuard>> {
        Task::ready(absent())
    }
    fn app_path(&self) -> Result<PathBuf> {
        absent()
    }
    fn path_for_auxiliary_executable(&self, _: &str) -> Result<PathBuf> {
        absent()
    }
    fn set_cursor_style(&self, _: CursorStyle) {}
    fn hide_cursor_until_mouse_moves(&self) {}
    fn is_cursor_visible(&self) -> bool {
        false
    }
    fn should_auto_hide_scrollbars(&self) -> bool {
        false
    }
    fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        None
    }
    fn write_to_clipboard(&self, _: ClipboardItem) {}
    fn read_from_primary(&self) -> Option<ClipboardItem> {
        None
    }
    fn write_to_primary(&self, _: ClipboardItem) {}
    fn write_credentials(&self, _: &str, _: &str, _: &[u8]) -> Task<Result<()>> {
        Task::ready(absent())
    }
    fn read_credentials(&self, _: &str) -> Task<Result<Option<(String, Vec<u8>)>>> {
        Task::ready(absent())
    }
    fn delete_credentials(&self, _: &str) -> Task<Result<()>> {
        Task::ready(absent())
    }
    fn keyboard_layout(&self) -> Box<dyn PlatformKeyboardLayout> {
        Box::new(Layout)
    }
    fn keyboard_mapper(&self) -> Rc<dyn PlatformKeyboardMapper> {
        Rc::new(DummyKeyboardMapper)
    }
    fn on_keyboard_layout_change(&self, _: Box<dyn FnMut()>) {}
}
