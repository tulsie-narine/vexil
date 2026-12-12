//! The editor window registry: one video editor window per `.cap` project,
//! and the app quits once the last one closes.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui::{
    App, AppContext as _, Bounds, Global, Pixels, Size, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, point, px, size,
};

use crate::{
    editor_timeline,
    editor_window::{self, EditorWindow},
    i18n::tr,
    platform,
    recording::StudioFinalization,
    session::{Phase, RecordingSession, StudioEditorPresentation},
};

#[cfg(any(target_os = "macos", test))]
mod editor_placement;

pub(crate) fn display_work_area(
    target: Option<&scap_targets::Display>,
    cx: &App,
) -> Option<Bounds<Pixels>> {
    #[cfg(target_os = "macos")]
    let display = target
        .and_then(|target| target.id().to_string().parse::<u64>().ok())
        .and_then(|id| cx.find_display(gpui::DisplayId::new(id)));
    #[cfg(not(target_os = "macos"))]
    let display = target.and_then(|target| platform_display_for_capture(target, cx));
    #[cfg(target_os = "linux")]
    if uses_wayland() {
        return target.and_then(capture_display_bounds);
    }
    // gpui's X11 display is the whole X screen, which spans every monitor:
    // with more than one, each takes its own monitor's bounds.
    #[cfg(target_os = "linux")]
    if let Some(area) = target.and_then(|target| x11_monitor_area(target, cx)) {
        return Some(area);
    }
    let display = display.or_else(|| cx.primary_display())?;
    let available = display.visible_bounds();
    #[cfg(target_os = "macos")]
    {
        let id = u64::from(display.id()).to_string().parse().ok()?;
        let bounds = scap_targets::Display::from_id(&id)
            .as_ref()
            .and_then(capture_display_bounds)?;
        Some(global_macos_work_area(available, bounds))
    }
    #[cfg(not(target_os = "macos"))]
    Some(available)
}

#[cfg(target_os = "linux")]
pub(crate) fn uses_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        && (std::env::var_os("DISPLAY").is_none()
            || std::env::var("XDG_SESSION_TYPE")
                .is_ok_and(|session| session.eq_ignore_ascii_case("wayland")))
}

#[cfg(not(target_os = "macos"))]
fn platform_display_for_capture(
    target: &scap_targets::Display,
    cx: &App,
) -> Option<std::rc::Rc<dyn gpui::PlatformDisplay>> {
    #[cfg(target_os = "linux")]
    if let Some(uuid) = target.raw_handle().wayland_uuid()
        && let Some(display) = cx
            .displays()
            .into_iter()
            .find(|display| display.uuid().is_ok_and(|candidate| candidate == uuid))
    {
        return Some(display);
    }
    #[cfg(target_os = "windows")]
    if let Ok(id) = target.id().to_string().parse::<u64>()
        && let Some(display) = cx.find_display(gpui::DisplayId::new(id))
    {
        return Some(display);
    }
    let displays = cx.displays();
    // A named output that matched nothing is not matched by position either.
    #[cfg(target_os = "linux")]
    let named = target.raw_handle().wayland_uuid().is_some();
    #[cfg(not(target_os = "linux"))]
    let named = false;
    let bounds = capture_display_bounds(target).filter(|_| !named);
    let mut matching = displays
        .iter()
        .filter(|display| bounds.is_some_and(|bounds| display.bounds().contains(&bounds.center())));
    let found = matching.next().cloned();
    #[cfg(target_os = "linux")]
    let found = found.filter(|_| !(uses_wayland() && matching.next().is_some()));
    #[cfg(target_os = "linux")]
    if found.is_none() && uses_wayland() {
        // One output on each side cannot be the wrong one, whatever its name
        // or position (a compositor may report neither the same way to both).
        if displays.len() == 1 && scap_targets::Display::list().len() == 1 {
            return displays.into_iter().next();
        }
        tracing::warn!(
            uuid = ?target.raw_handle().wayland_uuid(),
            ?bounds,
            candidates = ?displays
                .iter()
                .map(|display| {
                    (
                        display
                            .uuid()
                            .map(|uuid| uuid.to_string())
                            .unwrap_or_else(|error| error.to_string()),
                        display.bounds(),
                    )
                })
                .collect::<Vec<_>>(),
            "no Wayland output matches the capture display"
        );
    }
    found
}

pub(crate) fn gpui_display_id(
    target: Option<&scap_targets::Display>,
    cx: &App,
) -> Option<gpui::DisplayId> {
    #[cfg(target_os = "windows")]
    {
        target
            .and_then(|target| platform_display_for_capture(target, cx))
            .map(|display| display.id())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (target, cx);
        None
    }
}

/// `display`'s bounds in gpui's points on an X11 screen with more than one
/// monitor; `None` with one, where the screen is the monitor.
#[cfg(target_os = "linux")]
pub(crate) fn x11_monitor_area(display: &scap_targets::Display, cx: &App) -> Option<Bounds<Pixels>> {
    if scap_targets::Display::list().len() < 2 {
        return None;
    }
    let (root_width, _) = crate::x11_query::root_size()?;
    let screen = cx.primary_display()?.bounds();
    x11_points(capture_display_bounds(display)?, root_width, screen.size.width)
}

/// `area` (gpui's points) less the window manager's panels and docks on an
/// X11 screen with one monitor, as `_NET_WORKAREA` has them; `area` as it is
/// elsewhere, or when the window manager says nothing usable about it.
/// `_NET_WORKAREA` is one rectangle for the whole X screen, so with more than
/// one monitor a panel on one would also cut into the others.
#[cfg(target_os = "linux")]
pub(crate) fn x11_panel_free(area: Bounds<Pixels>, cx: &App) -> Bounds<Pixels> {
    if uses_wayland() || scap_targets::Display::list().len() > 1 {
        return area;
    }
    let work = crate::x11_query::work_area()
        .zip(crate::x11_query::root_size())
        .and_then(|((x, y, width, height), (root_width, _))| {
            let pixels = Bounds {
                origin: point(px(x as f32), px(y as f32)),
                size: size(px(width as f32), px(height as f32)),
            };
            x11_points(
                pixels,
                root_width,
                cx.primary_display()?.bounds().size.width,
            )
        });
    work.map_or(area, |work| clear_of_panels(area, work))
}

/// The part of `area` inside the screen's `work` area; a cut that leaves
/// less than half of `area` either way is not taken.
#[cfg(target_os = "linux")]
fn clear_of_panels(area: Bounds<Pixels>, work: Bounds<Pixels>) -> Bounds<Pixels> {
    let clear = area.intersect(&work);
    if clear.size.width * 2. < area.size.width || clear.size.height * 2. < area.size.height {
        area
    } else {
        clear
    }
}

/// The X11 monitor holding `point` (gpui's global points), where the X screen
/// has more than one.
#[cfg(target_os = "linux")]
pub(crate) fn x11_monitor_at(point: (f32, f32), cx: &App) -> Option<(f32, f32, f32, f32)> {
    scap_targets::Display::list()
        .iter()
        .filter_map(|display| x11_monitor_area(display, cx))
        .map(|area| {
            (
                f32::from(area.origin.x),
                f32::from(area.origin.y),
                f32::from(area.size.width),
                f32::from(area.size.height),
            )
        })
        .find(|(x, y, width, height)| {
            point.0 >= *x && point.0 < x + width && point.1 >= *y && point.1 < y + height
        })
}

/// Monitor `bounds` in X11 pixels as gpui points, given the root's width in
/// pixels and in points.
#[cfg(target_os = "linux")]
fn x11_points(bounds: Bounds<Pixels>, root_pixels: u32, root_points: Pixels) -> Option<Bounds<Pixels>> {
    let points = f32::from(root_points);
    if root_pixels == 0 || points <= 0. {
        return None;
    }
    let scale = points / root_pixels as f32;
    Some(Bounds {
        origin: point(bounds.origin.x * scale, bounds.origin.y * scale),
        size: size(bounds.size.width * scale, bounds.size.height * scale),
    })
}

fn capture_display_bounds(display: &scap_targets::Display) -> Option<Bounds<Pixels>> {
    let bounds = display.raw_handle().logical_bounds()?;
    Some(Bounds {
        origin: point(
            px(bounds.position().x() as f32),
            px(bounds.position().y() as f32),
        ),
        size: size(
            px(bounds.size().width() as f32),
            px(bounds.size().height() as f32),
        ),
    })
}

#[cfg(target_os = "macos")]
fn global_macos_work_area(
    mut available: Bounds<Pixels>,
    display: Bounds<Pixels>,
) -> Bounds<Pixels> {
    // GPUI's macOS work area is relative to its own display's top-left corner
    // (`visible_bounds` in gpui_macos). Windows opened without a display ID need
    // primary-display coordinates, so a display above or below the primary one
    // has to carry its global origin across.
    available.origin += display.origin;
    available
}

fn inset_work_area(available: Bounds<Pixels>) -> Bounds<Pixels> {
    let inset = point(
        px(16.).min((available.size.width - px(1.)).max(px(0.)) / 2.),
        px(16.).min((available.size.height - px(1.)).max(px(0.)) / 2.),
    );
    Bounds {
        origin: available.origin + inset,
        size: size(
            (available.size.width - inset.x * 2.).max(px(1.)),
            (available.size.height - inset.y * 2.).max(px(1.)),
        ),
    }
}

fn fit_window_bounds(bounds: Bounds<Pixels>, available: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = size(
        bounds.size.width.min(available.size.width).max(px(1.)),
        bounds.size.height.min(available.size.height).max(px(1.)),
    );
    Bounds {
        origin: point(
            bounds.origin.x.clamp(
                available.origin.x,
                available.origin.x + (available.size.width - size.width).max(px(0.)),
            ),
            bounds.origin.y.clamp(
                available.origin.y,
                available.origin.y + (available.size.height - size.height).max(px(0.)),
            ),
        ),
        size,
    }
}

fn opening_window_placement(
    preferred: Size<Pixels>,
    cx: &App,
) -> (Bounds<Pixels>, Option<gpui::DisplayId>) {
    let target = scap_targets::Display::get_containing_cursor();
    let display_id = gpui_display_id(target.as_ref(), cx);
    let bounds = match display_work_area(target.as_ref(), cx) {
        Some(available) => {
            let available = inset_work_area(available);
            fit_window_bounds(
                Bounds::centered_at(available.center(), preferred),
                available,
            )
        }
        None => Bounds::centered(display_id, preferred, cx),
    };
    (bounds, display_id)
}

fn fitted_window_min_size(preferred: Size<Pixels>, bounds: Bounds<Pixels>) -> Size<Pixels> {
    size(
        preferred.width.min(bounds.size.width),
        preferred.height.min(bounds.size.height),
    )
}

pub struct AppWindows {
    /// One editor per `.cap` path, reused on re-open.
    pub editors: Vec<(PathBuf, WindowHandle<EditorWindow>)>,
    deleting_editors: HashSet<PathBuf>,
    preparing_cleanup: crate::editor_preparing::PreparingCleanupRegistry,
}

impl Global for AppWindows {}

pub(crate) fn flush_pending_editor_saves(cx: &mut App) -> Result<(), String> {
    if !cx.has_global::<AppWindows>() {
        return Ok(());
    }

    let editors: Vec<_> = cx
        .global::<AppWindows>()
        .editors
        .iter()
        .map(|(_, handle)| *handle)
        .collect();

    for handle in editors {
        if let Ok(result) = handle.update(cx, |editor, _, cx| editor.flush_pending_saves(cx)) {
            result?;
        }
    }
    Ok(())
}

pub fn init(cx: &mut App) {
    cx.set_global(AppWindows {
        editors: Vec::new(),
        deleting_editors: HashSet::new(),
        preparing_cleanup: crate::editor_preparing::PreparingCleanupRegistry::default(),
    });
}

/// The Wayland app id and X11 class of every Cap window. It names the
/// installed `Cap.desktop`, which is how GNOME, KDE and Hyprland attach a
/// window to its launcher entry, icon and dock item; a window without it shows
/// up as an unnamed "Unknown" app.
#[cfg(target_os = "linux")]
pub(crate) const APP_ID: &str = "Vexil";

/// The app id Cap's windows carry. GNOME Shell asks the portals' questions
/// (screenshot access) only for the focused app, matched as the window's app
/// id against the id Cap gave the portals, so a launch that named itself
/// `so.cap.Cap` there names its windows the same.
#[cfg(target_os = "linux")]
pub(crate) fn app_id() -> &'static str {
    if crate::linux_portal_id::windows_use_portal_app_id() {
        return crate::linux_portal_id::PORTAL_APP_ID;
    }
    APP_ID
}

/// The gpui fork's error for a retained visibility request replaced by a newer
/// one (`apps/desktop-gpui/patches/zed-linux.patch`).
#[cfg(target_os = "linux")]
const VISIBILITY_SUPERSEDED: &str = "Window visibility request superseded";

// -- Editor -----------------------------------------------------------------

/// The canonical form of a `.cap` path, so the same bundle reached by two
/// spellings is one window. `EditorWindowIds` compares `PathBuf`s directly;
/// canonicalising is strictly the safer version of the same rule.
fn editor_key(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Open (or focus) the editor for a `.cap` bundle. Opening the same project
/// twice focuses the first window.
///
/// Must be reached through `cx.defer` from anything inside an entity update:
/// opening a window paints it synchronously and would double-lease the caller.
pub fn open_editor(project_path: PathBuf, cx: &mut App) {
    let key = editor_key(&project_path);
    let session = RecordingSession::global(cx);
    let preparing = session
        .read(cx)
        .preparing_studio_editor()
        .filter(|pending| editor_key(&pending.project_path) == key)
        .cloned();
    if preparing
        .as_ref()
        .is_some_and(|pending| !pending.capture_stopped)
    {
        return;
    }
    let finalization = preparing.map(|pending| pending.finalization);
    if let Some(window_id) = open_editor_window(project_path, finalization, cx) {
        session.update(cx, |session, _| {
            if let Some(pending) = session.preparing_studio_editor_mut()
                && editor_key(&pending.project_path) == key
            {
                pending.presentation = StudioEditorPresentation::Opened(window_id);
            }
        });
    }
}

fn open_editor_window(
    project_path: PathBuf,
    finalization: Option<StudioFinalization>,
    cx: &mut App,
) -> Option<gpui::WindowId> {
    let key = editor_key(&project_path);
    if cx.global::<AppWindows>().deleting_editors.contains(&key) {
        crate::library::release_fresh_blank(&key, cx);
        tracing::info!(path = %key.display(), "recording deletion is still settling; editor remains closed");
        return None;
    }

    if !crate::library::is_fresh_blank(&key) {
        cx.add_recent_document(&project_path);
    }

    if let Some(window_id) = cx
        .global::<AppWindows>()
        .editors
        .iter()
        .find(|(path, _)| path == &key)
        .map(|(_, handle)| handle.window_id())
    {
        tracing::info!(
            path = %key.display(),
            "editor already open for this project; focusing it"
        );
        reveal_editor_window(&key, cx);
        return Some(window_id);
    }

    let preferred = size(
        px(editor_window::EDITOR_WIDTH),
        px(editor_window::EDITOR_HEIGHT),
    );
    #[cfg(target_os = "macos")]
    let (bounds, display_id) = match editor_placement::opening_bounds(cx) {
        Some(bounds) => (bounds, None),
        None => opening_window_placement(preferred, cx),
    };
    #[cfg(not(target_os = "macos"))]
    let (bounds, display_id) = opening_window_placement(preferred, cx);

    let Some(open_project) = crate::library::ProjectOpenInEditor::begin(&key) else {
        crate::library::release_fresh_blank(&key, cx);
        tracing::info!(path = %key.display(), "project is being edited or deleted; editor remains closed");
        return None;
    };

    let handle = cx.open_window(
        WindowOptions {
            #[cfg(target_os = "linux")]
            app_id: Some(crate::app_windows::app_id().into()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            // Native traffic lights, inset to (20, 32):
            // `CapWindowId::Editor::traffic_lights_position` is
            // `Some(Some(LogicalPosition::new(20.0, 32.0)))`, and the header's
            // left group reserves an `h-full w-16` spacer for them.
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Vexil".into()),
                appears_transparent: true,
                traffic_light_position: editor_window::TRAFFIC_LIGHTS,
            }),
            app_owns_titlebar_drag: true,
            // An ordinary window that activates the dock icon
            // (`activates_dock()` lists Editor); no level or Spaces treatment.
            kind: WindowKind::Normal,
            focus: true,
            show: true,
            is_resizable: true,
            is_minimizable: true,
            window_min_size: Some(fitted_window_min_size(preferred, bounds)),
            // Opaque, and no native material: `is_transparent()`
            // (`windows.rs:1069-1082`) does not list Editor, and
            // `applyMacOSWindowMaterial` runs only in the `(window-chrome)`
            // layout -- `/editor` is a sibling route, not one of its children.
            ..Default::default()
        },
        {
            let key = key.clone();
            move |window, cx| {
                cx.new(|cx| {
                    let mut editor = EditorWindow::new(key, window, cx);
                    editor.hold_project(open_project);
                    editor
                })
            }
        },
    );

    let handle = match handle {
        Ok(handle) => handle,
        Err(error) => {
            tracing::error!("editor window failed to open: {error:#}");
            crate::library::release_fresh_blank(&key, cx);
            return None;
        }
    };

    cx.global_mut::<AppWindows>()
        .editors
        .push((key.clone(), handle));

    handle
        .update(cx, |view, window, cx| {
            platform::kick_display_link(window);
            #[cfg(target_os = "windows")]
            platform::maximize_if_larger_than_work_area(window, cx);
            #[cfg(target_os = "macos")]
            editor_placement::track(window, cx);
            view.focus_root(window, cx);
            tracing::info!(
                number = platform::window_number(window),
                path = %key.display(),
                "editor window opened"
            );
        })
        .ok();
    #[cfg(target_os = "windows")]
    if let Some(native) = handle
        .update(cx, |_, window, _| platform::native_window(window))
        .ok()
        .flatten()
    {
        cx.spawn(async move |_| {
            if let Err(error) = platform::install_session_end_handler(&native, end_windows_session)
            {
                tracing::warn!(%error, "could not install the Windows session end handler");
            }
        })
        .detach();
    }

    reveal_editor_window(&key, cx);
    prewarm_shared_wgpu_device(cx);
    if finalization.is_some() {
        tracing::info!(path = %key.display(), "preparing editor shell created");
        let frame_path = key.clone();
        handle.update(cx, |_, window, _| {
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |_, _| {
                    tracing::info!(path = %frame_path.display(), "preparing editor first frame cycle completed");
                });
            });
            window.refresh();
        }).ok();
    }
    load_editor_project(key, handle, finalization, cx);
    Some(handle.window_id())
}

/// Windows ends the process at logoff or shutdown without running
/// `on_app_quit`, so the marker that means "this session crashed" clears here.
#[cfg(target_os = "windows")]
fn end_windows_session() {
    crate::crash_capture::mark_clean_exit();
}

struct CachedWgpuDevice {
    shared: cap_rendering::SharedWgpuDevice,
    lost: Arc<std::sync::atomic::AtomicBool>,
}

static SHARED_WGPU_DEVICE: std::sync::LazyLock<tokio::sync::Mutex<Option<CachedWgpuDevice>>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(None));

impl CachedWgpuDevice {
    fn new(shared: cap_rendering::SharedWgpuDevice) -> Self {
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost_flag = lost.clone();
        shared
            .device
            .set_device_lost_callback(move |reason, message| {
                tracing::warn!(?reason, %message, "shared wgpu device lost");
                lost_flag.store(true, std::sync::atomic::Ordering::Release);
            });
        Self { shared, lost }
    }

    fn try_reuse(&self) -> Option<cap_rendering::SharedWgpuDevice> {
        use std::sync::atomic::Ordering;

        if self.lost.load(Ordering::Acquire) {
            return None;
        }
        // wgpu 25 can defer the loss callback until poll, and a driver error
        // while reading the fence can make poll itself panic.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.shared.device.poll(wgpu::PollType::Poll)
        }))
        .ok()?
        .ok()?;
        (!self.lost.load(Ordering::Acquire)).then(|| self.shared.clone())
    }
}

pub(crate) async fn shared_wgpu_device() -> Option<cap_rendering::SharedWgpuDevice> {
    let mut guard = SHARED_WGPU_DEVICE.lock().await;
    if let Some(cached) = guard.as_ref() {
        if let Some(shared) = cached.try_reuse() {
            return Some(shared);
        }
        tracing::warn!("shared wgpu device was lost; recreating");
        *guard = None;
    }
    let started = std::time::Instant::now();
    match cap_rendering::create_shared_device().await {
        Ok(shared) => {
            tracing::info!(
                elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
                software = shared.is_software_adapter,
                "shared wgpu device ready"
            );
            crate::store::EditorPreviewQuality::note_rendering_adapter(shared.is_software_adapter);
            *guard = Some(CachedWgpuDevice::new(shared.clone()));
            Some(shared)
        }
        Err(error) => {
            tracing::warn!(%error, "could not precreate shared wgpu device");
            crate::store::EditorPreviewQuality::note_rendering_adapter(true);
            None
        }
    }
}

/// Set once anything has asked for the shared device -- an editor, a
/// screenshot editor or a recording -- so the launch warmup leaves the GPU to
/// it instead of compiling pipelines alongside.
static GPU_WORK_REQUESTED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "macos")]
fn gpu_work_requested() -> bool {
    GPU_WORK_REQUESTED.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn prewarm_shared_wgpu_device(cx: &App) {
    GPU_WORK_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
    gpui_tokio::Tokio::spawn(cx, async {
        let _ = shared_wgpu_device().await;
    })
    .detach();
}

const LAUNCH_RENDER_WARMUP_DELAY: std::time::Duration = std::time::Duration::from_secs(3);

/// The first editor open in a process paid for the system font scan, the
/// shared device and the renderer's first pipeline compiles and draw before
/// its first frame: 0.7-1.2 s, against ~0.2 s for every later open. This warms
/// them a few seconds after launch, off the main thread. The layers are
/// dropped again; only the driver's compiled pipelines, the device and the
/// font database stay.
pub(crate) fn schedule_launch_render_warmup(cx: &App) {
    gpui_tokio::Tokio::spawn(cx, async {
        tokio::time::sleep(LAUNCH_RENDER_WARMUP_DELAY).await;
        let started = std::time::Instant::now();
        if tokio::task::spawn_blocking(cap_rendering::prewarm_fonts)
            .await
            .is_err()
        {
            return;
        }
        let fonts_ms = started.elapsed().as_secs_f64() * 1000.0;
        let renderer_ms = warm_renderer().await;
        tracing::info!(fonts_ms, ?renderer_ms, "launch render warmup finished");
    })
    .detach();
}

#[cfg(target_os = "macos")]
async fn warm_renderer() -> Option<f64> {
    if gpu_work_requested() {
        return None;
    }
    let shared = shared_wgpu_device().await?;
    if gpu_work_requested() {
        return None;
    }
    let started = std::time::Instant::now();
    let (device, queue, software) = (
        shared.device.clone(),
        shared.queue.clone(),
        shared.is_software_adapter,
    );
    let mut layers = tokio::task::spawn_blocking(move || {
        (!gpu_work_requested())
            .then(|| cap_rendering::RendererLayers::new_with_options(&device, &queue, software))
    })
    .await
    .ok()??;
    if gpu_work_requested() {
        return None;
    }
    if let Err(error) = cap_rendering::prewarm_first_frame(shared, &mut layers).await {
        tracing::warn!(%error, "launch render warmup frame failed");
    }
    drop(layers);
    Some(started.elapsed().as_secs_f64() * 1000.0)
}

#[cfg(not(target_os = "macos"))]
async fn warm_renderer() -> Option<f64> {
    None
}

fn editor_audio_output() -> Arc<cap_editor::AudioOutput> {
    if std::env::var("CAP_GPUI_MUTE_AUDIO").is_ok_and(|value| value == "1") {
        Arc::new(cap_editor::AudioOutput::new_headless(Box::new(|_, _| {})))
    } else {
        Arc::new(cap_editor::AudioOutput::new())
    }
}

fn start_preparing_editor(
    path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    finalization: StudioFinalization,
    audio_output: Arc<cap_editor::AudioOutput>,
    cx: &mut App,
) -> crate::editor_preparing::PreparingJoin {
    let resolution = editor_window::preview_resolution(
        crate::store::GeneralSettings::load().editor_preview_quality,
    );
    let (consumer, joined, frames) = crate::editor_preparing::spawn(
        finalization,
        resolution,
        audio_output,
        &gpui_tokio::Tokio::handle(cx),
    );
    cx.global_mut::<AppWindows>()
        .preparing_cleanup
        .register(path.clone(), joined.clone());
    let mut updates = consumer.updates();
    handle
        .update(cx, |view, window, cx| {
            view.begin_preparing(consumer);
            cx.notify();
            window.refresh();
        })
        .ok();
    cx.spawn({
        let path = path.clone();
        async move |cx| {
            loop {
                let update = updates.borrow_and_update().clone();
                if let Some(update) = update {
                    let current_window = cx.update(|cx| {
                        cx.global::<AppWindows>()
                            .editors
                            .iter()
                            .any(|(key, current)| {
                                key == &path && current.window_id() == handle.window_id()
                            })
                    });
                    if !current_window
                        || handle
                            .update(cx, |view, window, cx| {
                                view.preparing_progress_arrived(update, window, cx)
                            })
                            .is_err()
                    {
                        return;
                    }
                }
                if updates.changed().await.is_err() {
                    return;
                }
            }
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(preparing) = frames.recv_async().await {
            let frame = match preparing.output {
                cap_editor::EditorFrameOutput::Rgba(frame) => {
                    let image = cx
                        .background_executor()
                        .spawn(async move { editor_window::frame_image(&frame) })
                        .await;
                    let Some(image) = image else { continue };
                    editor_window::EditorPreviewFrame::Image(image)
                }
                #[cfg(target_os = "macos")]
                cap_editor::EditorFrameOutput::Surface(surface) => {
                    editor_window::surface_preview_frame(surface)
                }
                cap_editor::EditorFrameOutput::Nv12(_) => continue,
            };
            let current_window = cx.update(|cx| {
                cx.global::<AppWindows>()
                    .editors
                    .iter()
                    .any(|(key, current)| key == &path && current.window_id() == handle.window_id())
            });
            if !current_window {
                return;
            }
            if handle
                .update(cx, |view, window, cx| {
                    view.preparing_frame_arrived(
                        &preparing.epoch,
                        &preparing.identity,
                        preparing.request.sequence,
                        editor_window::EditorFrame {
                            frame: editor_window::ArrivingFrame::Ready(frame),
                            layout: preparing.layout,
                            number: preparing.request.frame_number,
                        },
                        window,
                        cx,
                    );
                })
                .is_err()
            {
                return;
            }
        }
    })
    .detach();
    joined
}

/// Build the `EditorInstance` and get frame 0 on screen.
///
/// Everything expensive is off the UI thread: the pre-flight validation runs
/// on gpui's background executor, and the instance -- decoders, renderer,
/// preview renderer, all of which are tokio-spawned -- is constructed on the
/// `gpui_tokio` runtime. `EditorInstance::new` on the main thread would block
/// it for however long the first segment takes to open.
fn load_editor_project(
    path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    finalization: Option<StudioFinalization>,
    cx: &mut App,
) {
    load_editor_project_candidate(path, handle, finalization, None, cx);
}

pub(crate) fn retry_preparing_editor(
    path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    previous: Arc<cap_editor::EditorInstance>,
    cx: &mut App,
) {
    load_editor_project_candidate(path, handle, None, Some(previous), cx);
}

fn load_editor_project_candidate(
    path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    finalization: Option<StudioFinalization>,
    previous: Option<Arc<cap_editor::EditorInstance>>,
    cx: &mut App,
) {
    let ordinary_open = finalization.is_none() && previous.is_none();
    let preparing_output = finalization.as_ref().map(|_| editor_audio_output());
    let current_join =
        finalization
            .as_ref()
            .zip(preparing_output.as_ref())
            .map(|(finalization, output)| {
                start_preparing_editor(
                    path.clone(),
                    handle,
                    finalization.clone(),
                    output.clone(),
                    cx,
                )
            });
    let continuing_join = current_join.clone();
    let mut preparing_joins = if previous.is_some() {
        Vec::new()
    } else {
        cx.global_mut::<AppWindows>()
            .preparing_cleanup
            .pending(&path)
    };
    if let Some(joined) = current_join
        && !preparing_joins.iter().any(|pending| pending.same(&joined))
    {
        preparing_joins.push(joined);
    }
    cx.spawn(async move |cx| {
        let finalized = match finalization {
            Some(finalization) => finalization.wait().await,
            None => Ok(()),
        };
        let mut completed_audio = None;
        let mut live_handoff = None;
        for joined in &preparing_joins {
            if finalized.is_ok()
                && continuing_join
                    .as_ref()
                    .is_some_and(|current| current.same(joined))
                && let Some(handoff) = joined.continuing_handoff().await
            {
                match handoff.take_completed_audio().await {
                    Ok(audio) => {
                        completed_audio = Some(audio);
                        live_handoff = Some(handoff);
                        continue;
                    }
                    Err(_) => {
                        handoff.cancel();
                    }
                }
            }
            let completed = match joined.wait().await {
                Ok(completed) => completed,
                Err(message) => {
                    handle
                        .update(cx, |view, window, cx| view.set_error(message, window, cx))
                        .ok();
                    return;
                }
            };
            let audio = completed.take_audio();
            let accepted = handle
                .update(cx, |view, window, cx| {
                    let accepted = view.finish_preparing(&completed);
                    cx.notify();
                    window.refresh();
                    accepted
                })
                .unwrap_or(false);
            if accepted && finalized.is_ok() {
                completed_audio = audio;
            }
        }
        cx.update(|cx| {
            cx.global_mut::<AppWindows>()
                .preparing_cleanup
                .prune_completed()
        });
        if let Err(message) = finalized {
            handle
                .update(cx, |view, window, cx| view.set_error(message, window, cx))
                .ok();
            return;
        }
        if handle.update(cx, |_, _, _| ()).is_err() {
            return;
        }
        if ordinary_open {
            let active = cx.update(|cx| {
                RecordingSession::global(cx)
                    .read(cx)
                    .active_project_dir()
                    .map(Path::to_path_buf)
            });
            let recover_path = path.clone();
            let recovered = cx
                .background_executor()
                .spawn(async move {
                    crate::library::recover_interrupted_for_editing(
                        &recover_path,
                        active.as_deref(),
                        |path| editor_window::preflight(path).is_ok(),
                    )
                })
                .await;
            if let Err(message) = recovered {
                handle
                    .update(cx, |view, window, cx| view.set_error(message, window, cx))
                    .ok();
                return;
            }
        }
        let preflight_path = path.clone();
        let summary = cx
            .background_executor()
            .spawn(async move { editor_window::preflight(&preflight_path) })
            .await;

        let summary = match summary {
            Ok(summary) => summary,
            Err(message) => {
                handle
                    .update(cx, |view, window, cx| view.set_error(message, window, cx))
                    .ok();
                return;
            }
        };
        tracing::info!(
            path = %path.display(),
            clips = summary.timeline.clips.len(),
            duration = format!("{:.3}", summary.duration),
            camera = summary.has_camera,
            cursor = summary.has_cursor_data,
            "editor project validated"
        );
        log_timeline_model(&summary.timeline);
        let recordings = summary.recordings.clone();
        if handle.update(cx, |_, _, _| ()).is_err() {
            return;
        }

        // The frame seam. Bounded and try_send-only: the renderer is already
        // latest-wins (`editor.rs:242-312`), so a full queue means the UI is
        // behind and the newest frame is the one that matters.
        let (frame_tx, frame_rx) = flume::bounded(4);
        let stats = Arc::new(editor_window::PumpStats::default());
        // The playhead seam. `on_state_change` is called from the
        // `cap-playback` OS thread and from tokio workers, so it may only
        // store and poke; the drain below is what touches the entity.
        let (playhead, playhead_rx) = editor_window::PlayheadSignal::new();
        let instance_path = path.clone();
        let task = cx.update(|cx| {
            let frame_stats = stats.clone();
            let playhead = playhead.clone();
            gpui_tokio::Tokio::spawn(cx, async move {
                // `EditorInstance::new`: the real constructor, exactly as the
                // Tauri app calls it (`lib.rs:6592`) -- except under
                // `CAP_GPUI_MUTE_AUDIO=1`, which swaps in the headless audio
                // output (the integration test's constructor) so playback
                // stays silent: verification probes must be able to run while
                // the user is on a call, and the editor otherwise plays the
                // recording's audio through the default output the moment
                // Play is pressed (the stream prewarms at load,
                // `editor_instance.rs:305`). The video pump is identical on
                // both paths.
                //
                let state_cb = editor_window::make_state_callback(playhead);
                let frame_cb = editor_window::make_frame_callback(frame_tx, frame_stats);
                #[cfg(target_os = "macos")]
                let frame_format = cap_editor::EditorFrameFormat::BgraSurface;
                #[cfg(not(target_os = "macos"))]
                let frame_format = cap_editor::EditorFrameFormat::Rgba;
                if let Some(previous) = previous {
                    return previous
                        .recreate_preparing_candidate(state_cb, frame_cb, frame_format)
                        .await;
                }
                let shared_device = shared_wgpu_device().await;
                let instance = cap_editor::EditorInstance::new_with_startup_inputs(
                    instance_path,
                    state_cb,
                    frame_cb,
                    shared_device,
                    frame_format,
                    preparing_output.unwrap_or_else(editor_audio_output),
                    cap_editor::EditorStartupInputs {
                        recordings: Some(recordings),
                        completed_audio,
                    },
                )
                .await?;
                if let Some(handoff) = live_handoff {
                    instance.install_preparing_handoff(&handoff).await?;
                }
                Ok::<_, String>(instance)
            })
        });

        let instance = match task.await {
            Ok(Ok(instance)) => instance,
            Ok(Err(error)) => {
                handle
                    .update(cx, |view, window, cx| view.set_error(error, window, cx))
                    .ok();
                return;
            }
            Err(join_error) => {
                handle
                    .update(cx, |view, window, cx| {
                        view.set_error(tr::dialog::open_recording_failed(join_error), window, cx)
                    })
                    .ok();
                return;
            }
        };

        tracing::info!(path = %path.display(), "editor instance ready");
        let (total, config) = {
            let config = instance.project_config.1.borrow().clone();
            let total = config
                .timeline
                .as_ref()
                .map_or(0.0, |timeline| timeline.duration());
            (total, config)
        };
        let has_camera = instance
            .recordings
            .segments
            .iter()
            .any(|segment| segment.camera.is_some());
        let multiple_clips = instance.recordings.segments.len() > 1;
        log_timeline_model(&editor_timeline::TimelineModel::build(
            &config,
            has_camera,
            multiple_clips,
        ));
        if handle
            .update(cx, |view, window, cx| {
                // Loading controls can queue a save before the engine is ready.
                // Publish the loaded config and instance together so those edits
                // cannot replace the saved project with the initial defaults.
                view.pending_save().borrow_mut().discard();
                view.set_summary(summary, window, cx);
                view.set_project(config, window, cx);
                view.set_instance(instance.clone());
                view.apply_pending_auto_zoom(window, cx);
                view.refine_caption_timings(window, cx);
            })
            .is_err()
        {
            instance.dispose().await;
            return;
        }

        #[cfg(not(target_os = "macos"))]
        let preview_as_image = handle
            .update(cx, |_, window, _| {
                editor_window::preview_as_image(window.gpu_specs())
            })
            .unwrap_or(false);
        cx.spawn({
            let stats = stats.clone();
            let pump_instance = Arc::downgrade(&instance);
            async move |cx| {
                while let Ok((output, layout)) = frame_rx.recv_async().await {
                    let (frame, number) = match output {
                        #[cfg(not(target_os = "macos"))]
                        cap_editor::EditorFrameOutput::Rgba(rgba) if !preview_as_image => {
                            if !editor_window::frame_can_stream(&rgba) {
                                tracing::warn!(
                                    "a rendered frame could not be converted for display"
                                );
                                continue;
                            }
                            let number = rgba.frame_number;
                            (editor_window::ArrivingFrame::Rgba(rgba), number)
                        }
                        cap_editor::EditorFrameOutput::Rgba(rgba) => {
                            let stats = stats.clone();
                            let number = rgba.frame_number;
                            let image = cx
                                .background_executor()
                                .spawn(
                                    async move { editor_window::frame_image_timed(&rgba, &stats) },
                                )
                                .await;
                            let Some(image) = image else {
                                tracing::warn!(
                                    "a rendered frame could not be converted for display"
                                );
                                continue;
                            };
                            (
                                editor_window::ArrivingFrame::Ready(
                                    editor_window::EditorPreviewFrame::Image(image),
                                ),
                                number,
                            )
                        }
                        cap_editor::EditorFrameOutput::Nv12(frame) => {
                            tracing::warn!(
                                number = frame.frame_number,
                                "buffer-backed NV12 preview is unsupported"
                            );
                            continue;
                        }
                        #[cfg(target_os = "macos")]
                        cap_editor::EditorFrameOutput::Surface(surface) => {
                            let number = surface.frame_number;
                            (
                                editor_window::ArrivingFrame::Ready(
                                    editor_window::surface_preview_frame(surface),
                                ),
                                number,
                            )
                        }
                    };
                    if handle
                        .update(cx, |view, window, cx| {
                            if !view.holds_instance(&pump_instance) {
                                return;
                            }
                            view.frame_arrived(
                                editor_window::EditorFrame {
                                    frame,
                                    layout,
                                    number,
                                },
                                window,
                                cx,
                            )
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
        .detach();

        // The playhead drain. The signal is latest-wins, so this reads the
        // atomic rather than a queue: at 60Hz a backlog would only ever
        // describe the past.
        let playhead_instance = Arc::downgrade(&instance);
        let playhead = Arc::downgrade(&playhead);
        cx.spawn(async move |cx| {
            while playhead_rx.recv_async().await.is_ok() {
                let Some(frame) = playhead.upgrade().map(|signal| signal.position()) else {
                    return;
                };
                if handle
                    .update(cx, |view, window, cx| {
                        if view.holds_instance(&playhead_instance) {
                            view.playhead_changed(frame, window, cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        // The transport driver: one task, applying the window's desired
        // transport state to the instance. Everything it calls locks
        // `instance.state`, so none of it may run on the UI thread.
        let (transport, driver, engine_stopped_rx) = editor_window::transport();
        let driver_instance = instance.clone();
        cx.update(|cx| {
            gpui_tokio::Tokio::spawn(cx, async move {
                editor_window::run_transport(driver_instance, driver).await;
            })
            .detach();
        });

        // The engine-stop drain: the driver's message that the engine died on
        // its own (end of timeline under a live seek, warmup abort, error),
        // delivered on the main thread like every other foreign-thread seam.
        let stopped_instance = instance.clone();
        cx.spawn(async move |cx| {
            while engine_stopped_rx.recv_async().await.is_ok() {
                if handle
                    .update(cx, |view, window, cx| {
                        if view.is_instance(&stopped_instance) {
                            view.engine_stopped(window, cx);
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();

        load_editor_waveforms(instance.clone(), handle, cx);

        if handle
            .update(cx, |view, window, cx| {
                view.set_transport(transport, stats, total, window, cx)
            })
            .is_err()
        {
            return;
        }

        drive_auto_sidebar(handle, cx).await;
        drive_auto_playback(path, handle, cx).await;
        crate::transcript::automation::run(handle, cx).await;
        drive_auto_export(handle, cx).await;
    })
    .detach();
}

async fn drive_auto_export(handle: WindowHandle<EditorWindow>, cx: &mut gpui::AsyncApp) {
    if let Ok(page) = std::env::var("CAP_GPUI_AUTO_EXPORT_PAGE") {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(300))
            .await;
        let _ = handle.update(cx, |view, window, cx| {
            view.open_export(window, cx);
            if let Some(export) = view.export.as_mut() {
                let flags: Vec<&str> = page.split(',').collect();
                export.advanced_open = flags.contains(&"advanced");
                if flags.contains(&"tracks") {
                    export.use_tracks(None);
                }
            }
            cx.notify();
        });
        return;
    }
    let Some(path) = std::env::var_os("CAP_GPUI_AUTO_EXPORT").map(PathBuf::from) else {
        return;
    };

    cx.background_executor()
        .timer(std::time::Duration::from_millis(300))
        .await;
    if let Ok(style) = std::env::var("CAP_GPUI_AUTO_AUDIO_VISUALS") {
        let _ = handle.update(cx, |view, window, cx| {
            view.enable_audio_visuals_for_automation(&style, window, cx)
        });
        cx.background_executor()
            .timer(std::time::Duration::from_secs(2))
            .await;
    }
    let _ = handle.update(cx, |view, window, cx| {
        view.open_export(window, cx);
        let tracks = std::env::var("CAP_GPUI_AUTO_EXPORT_TRACKS").ok();
        if let Some(export) = view.export.as_mut()
            && let Some(tracks) = tracks.as_deref()
        {
            export.use_tracks(Some(tracks));
        } else if let Some(export) = view.export.as_mut()
            && let Some(format) = path
                .extension()
                .and_then(|extension| extension.to_str())
                .and_then(cap_export::audio::AudioExportFormat::from_extension)
        {
            export.set_destination(crate::editor_export::ExportDestination::File);
            export.format = crate::editor_export::ExportFormatKind::Audio;
            export.audio_format = format;
        } else if let Some(export) = view.export.as_mut() {
            export.set_destination(crate::editor_export::ExportDestination::File);
            export.format = if path.extension().is_some_and(|extension| extension == "gif") {
                crate::editor_export::ExportFormatKind::Gif
            } else {
                crate::editor_export::ExportFormatKind::Mp4
            };
            if export.format == crate::editor_export::ExportFormatKind::Gif {
                if export.resolution == crate::editor_export::ExportResolution::P4k {
                    export.resolution = crate::editor_export::ExportResolution::P1080;
                }
                if export.fps > 30 {
                    export.fps = 30;
                }
            }
        }
        view.normalize_loaded_export_options();
        tracing::info!(path = %path.display(), "auto editor export requested");
        view.start_export(window, cx);
    });
}

/// One line per timeline load naming every row and its segment count. The
/// track set is derived from the project's own content, so this is how a
/// fixture is checked to have actually deserialised rather than falling back
/// to the default config.
fn log_timeline_model(model: &editor_timeline::TimelineModel) {
    tracing::info!(
        rows = model.rows.len(),
        track_height = model.track_height(),
        total = format!("{:.3}", model.total_duration),
        clip = model.clips.len(),
        zoom = model.zoom.len(),
        scene = model.scene.len(),
        three_d = model.three_d.len(),
        text = model.text.len(),
        mask = model.mask.len(),
        audio = model.audio.len(),
        caption = model.caption.len(),
        keyboard = model.keyboard.len(),
        "editor timeline model"
    );
}

/// The clip track's waveforms (`get_mic_waveforms` / `get_system_audio_waveforms`,
/// `apps/desktop/src-tauri/src/lib.rs:4392-4434`).
///
/// Deliberately fire-and-forget, exactly as the frontend's own
/// `commands.getMicWaveforms().then(setMicWaveforms)` is
/// (`ED/context.ts:1526-1539`): the decode runs in the background after the
/// editor opens and may resolve well after the first frame, so nothing waits on
/// it and a failed track simply renders as an empty waveform. `AudioLoader::get`
/// awaits a tokio watch channel, so it runs on the tokio runtime; the peak
/// extraction itself is a per-sample loop over a whole track, which goes to the
/// background executor rather than the UI thread.
fn load_editor_waveforms(
    instance: Arc<cap_editor::EditorInstance>,
    handle: WindowHandle<EditorWindow>,
    cx: &mut gpui::AsyncApp,
) {
    cx.spawn(async move |cx| {
        let task = cx.update(|cx| {
            gpui_tokio::Tokio::spawn(cx, async move {
                let mut mic = Vec::with_capacity(instance.segment_medias.len());
                let mut system = Vec::with_capacity(instance.segment_medias.len());
                for segment in instance.segment_medias.iter() {
                    for (loader, out) in [
                        (&segment.audio, &mut mic),
                        (&segment.system_audio, &mut system),
                    ] {
                        out.push(loader.get().await.ok().flatten());
                    }
                }
                (mic, system)
            })
        });
        let Ok((mic, system)) = task.await else {
            return;
        };
        let peaks = cx
            .background_executor()
            .spawn(async move {
                let [mic, system] = [mic, system].map(|tracks| {
                    tracks
                        .into_iter()
                        .map(|audio| {
                            Arc::new(match audio {
                                Some(audio) => editor_timeline::waveform_peaks(
                                    &audio.sample_slices().collect::<Vec<_>>(),
                                    audio.channels(),
                                ),
                                None => Vec::new(),
                            })
                        })
                        .collect::<Vec<_>>()
                });
                (mic, system)
            })
            .await;
        let _ = handle.update(cx, |view, window, cx| {
            tracing::info!(
                mic = peaks.0.iter().filter(|peaks| !peaks.is_empty()).count(),
                system = peaks.1.iter().filter(|peaks| !peaks.is_empty()).count(),
                "editor waveforms ready"
            );
            view.set_waveforms(peaks.0, peaks.1, window, cx)
        });
    })
    .detach();
}

/// `CAP_GPUI_AUTO_SIDEBAR=<tab>[:<scroll>]` selects a config-sidebar tab and
/// optionally scrolls its body, `CAP_GPUI_AUTO_CAMERA3D=add[:<time>]|auto`
/// makes a 3D shot, and `CAP_GPUI_AUTO_SELECT=<track>:<i>[,<i>]` selects
/// timeline segments so their panel opens. In debug builds
/// `CAP_GPUI_AUTO_PANEL=style|transcript|clips` switches the side panel's tab
/// first, the way a click on its switcher does.
///
/// They exist for the same reason as every other `CAP_GPUI_AUTO_*` hook, plus
/// one specific to this pane: **a synthetic wheel does not scroll the sidebar's
/// body.** A `CGEvent` scroll delivered over the sidebar reaches the app (the
/// timeline's own wheel handler logs one when the pointer is over the strip)
/// but moves nothing when it lands on the scroll body, so a tab taller than
/// 470px cannot be photographed below the fold without this.
async fn drive_auto_sidebar(handle: WindowHandle<EditorWindow>, cx: &mut gpui::AsyncApp) {
    let panel = std::env::var("CAP_GPUI_AUTO_PANEL")
        .ok()
        .filter(|_| cfg!(debug_assertions));
    let tab = std::env::var("CAP_GPUI_AUTO_SIDEBAR").ok();
    let select = std::env::var("CAP_GPUI_AUTO_SELECT").ok();
    let canvas = std::env::var("CAP_GPUI_AUTO_CANVAS").ok();
    let crop = std::env::var("CAP_GPUI_AUTO_CROP").ok();
    let clip_menu = std::env::var("CAP_GPUI_AUTO_CLIP_MENU").ok();
    let camera3d = std::env::var("CAP_GPUI_AUTO_CAMERA3D").ok();
    let add_track = std::env::var("CAP_GPUI_AUTO_ADD_TRACK").ok();
    let transition = std::env::var("CAP_GPUI_AUTO_TRANSITION").ok();
    let generate_zoom =
        std::env::var("CAP_GPUI_AUTO_GENERATE_ZOOM").is_ok_and(|value| value == "1");
    let pick_background =
        std::env::var("CAP_GPUI_AUTO_PICK_BACKGROUND").is_ok_and(|value| value == "1");
    let desktop_background =
        std::env::var("CAP_GPUI_AUTO_DESKTOP_BACKGROUND").is_ok_and(|value| value == "1");
    if panel.is_none()
        && tab.is_none()
        && select.is_none()
        && canvas.is_none()
        && crop.is_none()
        && clip_menu.is_none()
        && camera3d.is_none()
        && add_track.is_none()
        && transition.is_none()
        && !generate_zoom
        && !pick_background
        && !desktop_background
    {
        return;
    }
    cx.background_executor()
        .timer(std::time::Duration::from_millis(1200))
        .await;

    if desktop_background {
        handle
            .update(cx, |view, window, cx| {
                view.import_desktop_background(window, cx)
            })
            .ok();
    }

    if let Some(name) = panel {
        let started = std::time::Instant::now();
        while !handle
            .update(cx, |view, _, _| view.project_ready())
            .unwrap_or(true)
            && started.elapsed() < std::time::Duration::from_secs(20)
        {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(50))
                .await;
        }
        handle
            .update(cx, |view, window, cx| {
                view.auto_select_panel(&name, window, cx)
            })
            .ok();
    }

    if let Some(spec) = tab {
        let (name, scroll) = match spec.split_once(':') {
            Some((name, scroll)) => (name.to_string(), scroll.parse::<f32>().ok()),
            None => (spec, None),
        };
        handle
            .update(cx, |view, window, cx| {
                view.auto_select_sidebar_tab(&name, scroll, window, cx)
            })
            .ok();
    }

    // `CAP_GPUI_AUTO_CAMERA3D=add[:<time>]|auto`: make a 3D shot the way the
    // lane's own chips make one. Before the selection hook, so a probe can
    // create a shot and then photograph its panel.
    if let Some(spec) = camera3d {
        handle
            .update(cx, |view, window, cx| view.auto_camera3d(&spec, window, cx))
            .ok();
    }

    if generate_zoom {
        handle
            .update(cx, |view, window, cx| view.generate_auto_zoom(window, cx))
            .ok();
    }

    if pick_background {
        handle
            .update(cx, |view, window, cx| {
                view.pick_background_image(window, cx)
            })
            .ok();
    }

    if let Some(spec) = select {
        handle
            .update(cx, |view, _window, cx| view.auto_select_segments(&spec, cx))
            .ok();
    }

    // `CAP_GPUI_AUTO_CANVAS=1`: select the on-canvas display box, which a
    // click on it does. Before the crop hook, because opening the crop dialog
    // hides the overlay.
    if std::env::var("CAP_GPUI_AUTO_CANVAS").is_ok_and(|value| value == "1") {
        handle
            .update(cx, |view, window, cx| view.auto_canvas_select(window, cx))
            .ok();
    }

    // `CAP_GPUI_AUTO_CROP=1[:16x9][:nosnap]`: open the crop dialog through the
    // toolbar's own handler.
    if let Ok(spec) = std::env::var("CAP_GPUI_AUTO_CROP")
        && !spec.is_empty()
    {
        handle
            .update(cx, |view, window, cx| view.auto_crop(&spec, window, cx))
            .ok();
    }

    // `CAP_GPUI_AUTO_CLIP_MENU=<index>[:split]`: open clip `<index>`'s settings
    // menu the way a right-click on it does, optionally splitting the first
    // clip at 40% first so the merge rows have a neighbour to act on.
    if let Some(spec) = clip_menu {
        handle
            .update(cx, |view, window, cx| {
                view.auto_clip_menu(&spec, window, cx)
            })
            .ok();
    }

    // `CAP_GPUI_AUTO_TRANSITION=<index>[:<kind>]`: open the popover for the
    // transition into clip `<index>` (adding a cross dissolve first if the
    // cut has none, and switching it to `<kind>` when given), the way a click
    // on the transition does.
    if let Some(spec) = transition {
        handle
            .update(cx, |view, window, cx| {
                view.auto_transition(&spec, window, cx)
            })
            .ok();
    }

    // `CAP_GPUI_AUTO_ADD_TRACK=1` opens the add-track tray;
    // `CAP_GPUI_AUTO_ADD_TRACK=<text|mask|style|audio|...>` opens it and picks
    // that tile, then treats the player as hovered so its overlay draws.
    if let Some(spec) = add_track {
        handle
            .update(cx, |view, window, cx| {
                view.auto_add_track(&spec, window, cx)
            })
            .ok();
    }
}

/// `CAP_GPUI_AUTO_PLAYBACK=<seconds>` presses play once the project is up and
/// pauses N seconds later; `CAP_GPUI_AUTO_PLAYBACK_TORTURE=<cycles>` runs
/// play/pause/seek cycles instead. Both exist for the same reason as every
/// other `CAP_GPUI_AUTO_*` hook: unprivileged synthetic clicks are dropped, so
/// a verification run needs a way to press the button.
async fn drive_auto_playback(
    project_path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    cx: &mut gpui::AsyncApp,
) {
    let play_secs = std::env::var("CAP_GPUI_AUTO_PLAYBACK")
        .ok()
        .and_then(|value| value.parse::<f64>().ok());
    let torture = std::env::var("CAP_GPUI_AUTO_PLAYBACK_TORTURE")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    // `CAP_GPUI_AUTO_SEEK=0.6`: a paused seek to 60% along the timeline, the
    // way a click on the ruler there does it.
    let seek = std::env::var("CAP_GPUI_AUTO_SEEK")
        .ok()
        .and_then(|value| value.parse::<f64>().ok());
    let seek_time = std::env::var("CAP_GPUI_AUTO_SEEK_TIME")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0);
    // `CAP_GPUI_AUTO_SCRUB_PLAYING=<n>`: a synthetic ruler drag during
    // playback -- n seeks at 33ms intervals sweeping 20% to 70% of the
    // timeline. This is the live-seek path's perf gate: every seek lands on a
    // RUNNING engine through `seek_to_time`, exactly as a real drag does.
    let scrub_playing = std::env::var("CAP_GPUI_AUTO_SCRUB_PLAYING")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    // `CAP_GPUI_AUTO_FRAME_STATS=<seconds>`: redraw every frame for that long
    // and log the frame intervals, alongside any playback below.
    let frame_stats = std::env::var("CAP_GPUI_AUTO_FRAME_STATS")
        .ok()
        .and_then(|value| value.parse::<f64>().ok());
    if play_secs.is_none()
        && torture.is_none()
        && seek.is_none()
        && seek_time.is_none()
        && scrub_playing.is_none()
        && frame_stats.is_none()
    {
        return;
    }

    let sleep = |cx: &gpui::AsyncApp, millis: u64| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(millis))
    };
    // Let the first frame land and the decoders warm before the stopwatch
    // starts, the way a human would.
    sleep(cx, 1500).await;

    if let Some(cycles) = torture {
        tracing::info!(cycles, "auto playback torture: start");
        for cycle in 0..cycles {
            if handle
                .update(cx, |view, window, cx| view.toggle_play(window, cx))
                .is_err()
            {
                return;
            }
            sleep(cx, 320).await;
            if handle
                .update(cx, |view, window, cx| view.toggle_play(window, cx))
                .is_err()
            {
                return;
            }
            sleep(cx, 80).await;
            // A deterministic walk over the timeline rather than a random one,
            // so a failure is reproducible.
            let fraction = (cycle % 7) as f64 / 7.0;
            if handle
                .update(cx, |view, window, cx| {
                    view.seek_fraction(fraction, window, cx)
                })
                .is_err()
            {
                return;
            }
            sleep(cx, 120).await;
            tracing::info!(cycle = cycle + 1, "auto playback torture: cycle done");
        }
        tracing::info!(cycles, "auto playback torture: complete");
    }

    if let Some(fraction) = seek {
        handle
            .update(cx, |view, window, cx| {
                view.seek_fraction(fraction, window, cx)
            })
            .ok();
        tracing::info!(fraction, "auto seek");
    }

    if let Some(seconds) = seek_time {
        handle
            .update(cx, |view, _window, cx| {
                let seconds = seconds.min(view.total_duration());
                view.seek_to_time(seconds, cx);
                tracing::info!(seconds, "auto seek to recording time");
            })
            .ok();
    }

    if let Some(n) = scrub_playing {
        if handle
            .update(cx, |view, window, cx| view.toggle_play(window, cx))
            .is_err()
        {
            return;
        }
        sleep(cx, 800).await;
        tracing::info!(n, "auto scrub-while-playing: start");
        for i in 0..n {
            let fraction = 0.2 + 0.5 * (i as f64 / n.max(1) as f64);
            if handle
                .update(cx, |view, window, cx| {
                    view.seek_fraction(fraction, window, cx)
                })
                .is_err()
            {
                return;
            }
            sleep(cx, 33).await;
        }
        tracing::info!("auto scrub-while-playing: drag done");
        sleep(cx, 2000).await;
        handle
            .update(cx, |view, _window, cx| view.stop_for_measurement(cx))
            .ok();
    }

    // `CAP_GPUI_AUTO_EDITOR_CLOSE=<secs>`: close the editor that many seconds
    // into playback, through `performClose:` -- the traffic light's own path,
    // so the window's `on_window_should_close` handler and `editor_closed`
    // both run. Proof that a playing editor tears down cleanly.
    // Once only: the reopened editor runs the same code with the same
    // environment, and a second close would be an infinite loop rather than a
    // test.
    static CLOSE_SCENARIO_DONE: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    let close_after = std::env::var("CAP_GPUI_AUTO_EDITOR_CLOSE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|_| !CLOSE_SCENARIO_DONE.swap(true, std::sync::atomic::Ordering::SeqCst));

    if let Some(seconds) = frame_stats {
        handle
            .update(cx, |view, window, cx| {
                view.measure_frame_times(seconds, window, cx)
            })
            .ok();
    }

    if let Some(secs) = play_secs {
        cx.update(|cx| cx.activate(true));
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_err()
        {
            return;
        }
        sleep(cx, 200).await;
        if handle
            .update(cx, |view, window, cx| {
                tracing::info!(active = window.is_window_active(), "auto playback focus");
                view.toggle_play(window, cx)
            })
            .is_err()
        {
            return;
        }
        tracing::info!(secs, "auto playback: playing");
        if let Some(close_after) = close_after {
            sleep(cx, (close_after * 1000.0) as u64).await;
            let native = handle
                .update(cx, |_, window, _| platform::native_window(window))
                .ok()
                .flatten();
            tracing::info!(
                close_after,
                "auto playback: closing the editor mid-playback"
            );
            if let Some(native) = &native {
                platform::close_native(native);
            }
            // ...and open it again, to prove the teardown left nothing
            // behind. The second window takes the ordinary path: its own
            // instance, its own pump, its own transport.
            sleep(cx, 2000).await;
            tracing::info!("auto playback: reopening the editor");
            cx.update(|cx| open_editor(project_path, cx));
            return;
        }
        sleep(cx, (secs * 1000.0) as u64).await;
        handle
            .update(cx, |view, _window, cx| view.stop_for_measurement(cx))
            .ok();
    }
}

/// An editor window is going away: drop it from the registry, dispose the
/// instance, and quit once the last editor has closed.
pub fn editor_closed(project_path: &Path, window_id: gpui::WindowId, cx: &mut App) {
    let key = editor_key(project_path);
    let Some(handle) =
        take_editor_window(&mut cx.global_mut::<AppWindows>().editors, &key, window_id)
    else {
        return;
    };

    RecordingSession::global(cx).update(cx, |session, _| {
        if let Some(pending) = session.preparing_studio_editor_mut()
            && editor_key(&pending.project_path) == key
        {
            pending.presentation.closed(window_id);
        }
    });

    handle.update(cx, |view, _, _| view.cancel_preparing()).ok();
    let preparing_joins = cx
        .global_mut::<AppWindows>()
        .preparing_cleanup
        .pending(&key);
    cx.spawn(async move |cx| {
        for joined in preparing_joins {
            if let Err(error) = joined.wait().await {
                tracing::warn!(%error, "Closed preparing editor cleanup failed");
                return;
            }
        }
        cx.update(|cx| {
            cx.global_mut::<AppWindows>()
                .preparing_cleanup
                .prune_completed()
        });
    })
    .detach();

    // `onCleanup(() => { clearTimeout(saveTimer); flushProjectConfig() })`
    // (`ED/context.ts:1246-1252`): a `.cap` closed inside the 250ms save
    // debounce still gets its last edit written.
    let discard_blank = crate::library::is_fresh_blank(&key);
    if let Ok(pending) = handle.update(cx, |view, _window, _cx| view.pending_save()) {
        if discard_blank {
            pending.borrow_mut().discard();
        } else {
            pending.borrow_mut().flush();
        }
    }
    let unused_media = (!discard_blank)
        .then(|| {
            handle
                .update(cx, |view, _window, _cx| view.unused_media_request())
                .ok()
                .flatten()
        })
        .flatten();
    let instance = handle
        .update(cx, |view, _window, _cx| view.take_instance())
        .ok()
        .flatten();
    if discard_blank {
        discard_fresh_blank_after_close(key.clone(), instance, cx);
    } else if let Some(instance) = instance {
        let refresh =
            gpui_tokio::Tokio::spawn(cx, async move { instance.dispose_with_thumbnail().await });
        let closed = key.clone();
        cx.spawn(async move |cx| {
            refresh.await.ok();
            cx.update(|cx| clean_unused_media(closed, unused_media, cx));
        })
        .detach();
    }

    restore_after_editor_close(&key, cx);
}

fn discard_fresh_blank_after_close(
    key: PathBuf,
    instance: Option<Arc<cap_editor::EditorInstance>>,
    cx: &mut App,
) {
    let windows = cx.global_mut::<AppWindows>();
    windows.deleting_editors.insert(key.clone());
    let release = instance.map(|instance| {
        gpui_tokio::Tokio::spawn(cx, async move { release_editor_instance(instance).await })
    });
    cx.spawn(async move |cx| {
        if let Some(release) = release {
            let _ = release.await;
        }
        let deleting = key.clone();
        let result = cx
            .background_executor()
            .spawn(async move { crate::library::delete_fresh_blank_directory(&deleting) })
            .await;
        cx.update(|cx| {
            cx.global_mut::<AppWindows>().deleting_editors.remove(&key);
            if let Err(error) = result {
                tracing::warn!(
                    path = %key.display(),
                    %error,
                    "could not discard untouched blank project; keeping it"
                );
            }
            quit_when_no_editors(cx);
        });
    })
    .detach();
}

/// Runs once the closed editor's engine has let go of the media, off the UI
/// thread, on a thread of its own (see `unused_media::move_to_trash`).
fn clean_unused_media(key: PathBuf, request: Option<crate::unused_media::Request>, cx: &mut App) {
    let Some(request) = request else {
        cx.background_executor()
            .spawn(async move { crate::unused_media::trash_leftovers(key) })
            .detach();
        return;
    };
    if let Some(reason) = unused_media_busy(&key, cx) {
        tracing::info!(path = %key.display(), reason, "Kept unused clip media");
        return;
    }
    let (ready_tx, ready_rx) = flume::bounded(1);
    let project = key.clone();
    let spawned = std::thread::Builder::new()
        .name("unused-media".into())
        .spawn(move || {
            let free = crate::unused_media::wait_until_free(&project, &request);
            ready_tx.send((free, request)).ok();
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "Could not start the unused clip media cleanup");
        return;
    }
    cx.spawn(async move |cx| {
        if let Ok((free, request)) = ready_rx.recv_async().await {
            cx.update(|cx| start_unused_media_cleanup(key, request, free, cx));
        }
    })
    .detach();
}

/// Everything that keeps a closed editor's project out of reach of the
/// cleanup, checked again once the media is free, since the project may have
/// been opened, exported or deleted while the cleanup waited.
fn unused_media_busy(key: &Path, cx: &App) -> Option<&'static str> {
    let session = RecordingSession::global(cx);
    let session = session.read(cx);
    let windows = cx.global::<AppWindows>();
    crate::unused_media::Busy {
        open_in_editor: windows.editors.iter().any(|(path, _)| path == key)
            || crate::library::ensure_not_open_in_editor(key).is_err(),
        deleting: windows.deleting_editors.contains(key) || crate::library::is_being_deleted(key),
        recording: crate::library::is_recording_in_progress(key)
            || session
                .active_project_dir()
                .is_some_and(|path| editor_key(path) == key)
            || session
                .preparing_studio_editor()
                .is_some_and(|pending| editor_key(&pending.project_path) == key),
    }
    .reason()
}

fn start_unused_media_cleanup(
    key: PathBuf,
    request: crate::unused_media::Request,
    free: bool,
    cx: &mut App,
) {
    if !free {
        tracing::info!(path = %key.display(), reason = "media still in use", "Kept unused clip media");
        return;
    }
    if let Some(reason) = unused_media_busy(&key, cx) {
        tracing::info!(path = %key.display(), reason, "Kept unused clip media");
        return;
    }
    let Some(claim) = crate::unused_media::Claim::take(&key) else {
        return;
    };
    let project = key;
    let spawned = std::thread::Builder::new()
        .name("unused-media".into())
        .spawn(move || {
            let started = std::time::Instant::now();
            let outcome = match cap_recording::upload_resume::UploadLock::acquire(&project) {
                Ok(_lock) => crate::unused_media::run(&project, &request),
                Err(error) => Err(format!("project in use: {error}")),
            };
            drop(claim);
            let elapsed_ms = started.elapsed().as_millis() as u64;
            match &outcome {
                Ok(outcome) => {
                    let trashed = crate::unused_media::trash_staged(
                        &project,
                        &crate::unused_media::move_to_trash,
                    );
                    tracing::info!(path = %project.display(), ?outcome, ?trashed, elapsed_ms, "Unused clip media cleanup finished");
                }
                Err(error) => {
                    tracing::warn!(path = %project.display(), %error, elapsed_ms, "Unused clip media cleanup failed");
                }
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "Could not start the unused clip media cleanup");
    }
}

fn take_editor_window(
    editors: &mut Vec<(PathBuf, WindowHandle<EditorWindow>)>,
    key: &Path,
    window_id: gpui::WindowId,
) -> Option<WindowHandle<EditorWindow>> {
    let index = editors
        .iter()
        .position(|(path, handle)| path == key && handle.window_id() == window_id)?;
    Some(editors.remove(index).1)
}

fn restore_after_editor_close(key: &Path, cx: &mut App) {
    let editors_left = cx.global::<AppWindows>().editors.len();
    tracing::info!(path = %key.display(), editors_left, "editor window closed");
    quit_when_no_editors(cx);
}

fn quit_when_no_editors(cx: &mut App) {
    let windows = cx.global::<AppWindows>();
    if windows.editors.is_empty() && windows.deleting_editors.is_empty() {
        crate::menus::quit(crate::menus::QuitSource::AppMenu, cx);
    }
}

fn editor_deletion_allowed(
    project_path: &Path,
    handle: WindowHandle<EditorWindow>,
    cx: &App,
) -> Result<(), String> {
    if !crate::library::known_recordings_dirs().iter().any(|root| {
        root.canonicalize()
            .is_ok_and(|root| project_path != root && project_path.starts_with(root))
    }) {
        return Err(tr::dialog::delete_recording::outside_library().into());
    }
    let windows = cx.global::<AppWindows>();
    if windows.deleting_editors.contains(project_path) {
        return Err(tr::dialog::delete_recording::already_deleting().into());
    }
    if !windows
        .editors
        .iter()
        .any(|(path, current)| path == project_path && *current == handle)
    {
        return Err(tr::dialog::delete_recording::editor_changed().into());
    }
    if RecordingSession::global(cx).read(cx).phase != Phase::Idle {
        return Err(tr::dialog::delete_recording::recording_active().into());
    }
    let editor = handle
        .read(cx)
        .map_err(|_| tr::dialog::delete_recording::editor_closed())?;
    if let Some(reason) = editor.deletion_blocked_reason() {
        return Err(reason.into());
    }
    Ok(())
}

pub(crate) fn request_editor_deletion(
    project_path: PathBuf,
    handle: WindowHandle<EditorWindow>,
    cx: &mut App,
) {
    let key = editor_key(&project_path);
    cx.spawn(async move |cx| {
        if let Err(error) = cx.update(|cx| editor_deletion_allowed(&key, handle, cx)) {
            platform::alert_dialog(tr::dialog::delete_recording::retained_title(), &error);
            return;
        }
        if !platform::confirm_dialog(
            "Vexil",
            tr::main::delete_recording_confirm(),
            tr::common::yes(),
            tr::common::no(),
            false,
        ) {
            return;
        }
        cx.update(|cx| crate::library::release_fresh_blank(&key, cx));
        close_editor_and_delete(key, handle, cx).await;
    })
    .detach();
}

/// Closes an editor window so its project can be deleted. Refuses, leaving
/// the window open and registered, while the editor is busy with something
/// that must not be cut short (an export, a clip import, still opening) or
/// cannot save its last edit.
fn close_editor_for_deletion(
    key: &Path,
    handle: WindowHandle<EditorWindow>,
    cx: &mut App,
) -> Result<Option<Arc<cap_editor::EditorInstance>>, String> {
    let windows = cx.global_mut::<AppWindows>();
    windows.deleting_editors.insert(key.to_path_buf());
    windows.editors.retain(|(_, current)| *current != handle);
    let result = handle.update(cx, |view, window, cx| {
        let instance = view.prepare_for_deletion(cx)?;
        window.remove_window();
        Ok::<_, String>(instance)
    });
    match result {
        Ok(Ok(instance)) => Ok(instance),
        Ok(Err(error)) => {
            let windows = cx.global_mut::<AppWindows>();
            windows.deleting_editors.remove(key);
            windows.editors.push((key.to_path_buf(), handle));
            Err(error)
        }
        Err(error) => {
            cx.global_mut::<AppWindows>().deleting_editors.remove(key);
            Err(tr::dialog::delete_recording::close_failed(error))
        }
    }
}

async fn close_editor_and_delete(
    key: PathBuf,
    handle: WindowHandle<EditorWindow>,
    cx: &mut gpui::AsyncApp,
) {
    let prepared = cx.update(|cx| {
        editor_deletion_allowed(&key, handle, cx)?;
        let ownership = cap_recording::upload_resume::UploadLock::acquire(&key)
            .map_err(tr::dialog::delete_recording::in_use)?;
        let instance = close_editor_for_deletion(&key, handle, cx)?;
        restore_after_editor_close(&key, cx);
        Ok::<_, String>((instance, ownership))
    });
    let (instance, ownership) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => {
            platform::alert_dialog(tr::dialog::delete_recording::retained_title(), &error);
            return;
        }
    };
    let deleting = key.clone();
    let task = cx.update(|cx| {
        gpui_tokio::Tokio::spawn(cx, async move {
            delete_after_editor_cleanup(
                async move {
                    if let Some(instance) = instance {
                        release_editor_instance(instance).await;
                    }
                    drop(ownership);
                    Ok(())
                },
                async move { crate::library::delete_recording_directory(&deleting) },
            )
            .await
        })
    });
    let notice = cx
        .background_executor()
        .timer(std::time::Duration::from_secs(10));
    futures_util::pin_mut!(task, notice);
    let result = match futures_util::future::select(&mut task, &mut notice).await {
        futures_util::future::Either::Left((result, _)) => result,
        futures_util::future::Either::Right(_) => {
            platform::alert_dialog(
                tr::dialog::delete_recording::finishing_title(),
                tr::dialog::delete_recording::finishing_body(),
            );
            task.await
        }
    }
    .unwrap_or_else(|error| Err(tr::dialog::delete_recording::failed(error)));
    cx.update(|cx| {
        cx.global_mut::<AppWindows>().deleting_editors.remove(&key);
        let windows = cx.global::<AppWindows>();
        if windows.editors.is_empty() && windows.deleting_editors.is_empty() {
            crate::audio_project::open_blank_in_editor(cx);
        }
    });
    match result {
        Ok(()) => {
            tracing::info!(path = %key.display(), "deleted a recording after closing its editor")
        }
        Err(error) => {
            tracing::error!(path = %key.display(), %error, "recording deletion failed");
            platform::alert_dialog(tr::dialog::delete_recording::failed_title(), &error);
        }
    }
}

async fn delete_after_editor_cleanup(
    cleanup: impl Future<Output = Result<(), String>>,
    delete: impl Future<Output = Result<(), String>>,
) -> Result<(), String> {
    cleanup.await?;
    delete.await
}

/// How long deleting from the editor waits for the editor's own tasks to let
/// go of its engine before it tries the delete anyway.
const EDITOR_RELEASE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// Stops the editor engine and waits until nothing holds it. The transport
/// driver, the engine-stop drain and the waveform loader each own a clone and
/// drop it only after they notice the window is gone, and playback tasks own
/// the segment media. The decoders inside keep the clip's media files open
/// until the last clone is dropped, and Windows refuses to delete an open
/// file, so deleting straight after `dispose` failed with a sharing violation.
async fn release_editor_instance(instance: Arc<cap_editor::EditorInstance>) {
    for segment in instance.segment_medias.iter() {
        for audio in [&segment.audio, &segment.system_audio] {
            if let Err(error) = audio.get().await {
                tracing::debug!(%error, "audio reader settled with an error before deletion");
            }
        }
    }
    instance.dispose().await;
    let engine = Arc::downgrade(&instance);
    let media = Arc::downgrade(&instance.segment_medias);
    drop(instance);
    let deadline = tokio::time::Instant::now() + EDITOR_RELEASE_TIMEOUT;
    while engine.strong_count() > 0 || media.strong_count() > 0 {
        if tokio::time::Instant::now() >= deadline {
            tracing::warn!(
                engine = engine.strong_count(),
                media = media.strong_count(),
                "the editor engine is still held; deleting anyway"
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// `addExistingRecordingToEditor` ends with `EditorInstances::remove(window)`
/// and the sidebar reloads the webview (`ClipsSidebar.tsx:513-517`,
/// `import.rs:1892`): the same bundle, re-read from disk. The native
/// spelling: tear this editor window down -- discarding its pending config
/// write, which is older than what the import just wrote -- and open a fresh
/// one on the same path. The registry entry goes first so `open_editor` does
/// not just refocus the dying window, and the main window never flashes in
/// between.
pub fn reload_editor(project_path: &Path, cx: &mut App) {
    let key = editor_key(project_path);
    if cx.global::<AppWindows>().deleting_editors.contains(&key) {
        return;
    }
    crate::library::release_fresh_blank(&key, cx);
    let handle = {
        let editors = &mut cx.global_mut::<AppWindows>().editors;
        let index = editors.iter().position(|(path, _)| path == &key);
        index.map(|index| editors.remove(index).1)
    };
    let transform = handle.and_then(|handle| {
        handle
            .update(cx, |view, _window, _cx| view.timeline_transform())
            .ok()
    });

    if let Some(handle) = handle {
        if let Ok(pending) = handle.update(cx, |view, _window, _cx| view.pending_save()) {
            pending.borrow_mut().discard();
        }
        let instance = handle
            .update(cx, |view, _window, _cx| view.take_instance())
            .ok()
            .flatten();
        if let Some(instance) = instance {
            gpui_tokio::Tokio::spawn(cx, async move { instance.dispose().await }).detach();
        }
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }

    tracing::info!(path = %key.display(), "reloading editor after import");
    open_editor(key.clone(), cx);
    if let Some(transform) = transform
        && let Some(handle) = editor_window_handle(&key, cx)
    {
        handle
            .update(cx, |view, _window, _cx| {
                view.restore_timeline_transform(transform)
            })
            .ok();
    }
}

pub(crate) fn switch_editor_project(from: &Path, to: PathBuf, cx: &mut App) {
    let key = editor_key(from);
    let handle = {
        let editors = &mut cx.global_mut::<AppWindows>().editors;
        let index = editors.iter().position(|(path, _)| path == &key);
        index.map(|index| editors.remove(index).1)
    };
    let transform = handle.and_then(|handle| {
        handle
            .update(cx, |view, _window, _cx| view.timeline_transform())
            .ok()
    });
    if let Some(handle) = handle {
        let instance = handle
            .update(cx, |view, _window, _cx| {
                view.pending_save().borrow_mut().discard();
                view.take_instance()
            })
            .ok()
            .flatten();
        if let Some(instance) = instance {
            gpui_tokio::Tokio::spawn(cx, async move { instance.dispose().await }).detach();
        }
        handle
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }
    tracing::info!(from = %key.display(), to = %to.display(), "switching editor to saved copy");
    let to = editor_key(&to);
    open_editor(to.clone(), cx);
    if let Some(transform) = transform
        && let Some(handle) = editor_window_handle(&to, cx)
    {
        handle
            .update(cx, |view, _window, _cx| {
                view.restore_timeline_transform(transform)
            })
            .ok();
    }
}

/// `editor_window_for_path` (`src-tauri/src/windows.rs:3699-3706`): the live
/// editor window for a `.cap` bundle, by the same path identity the registry
/// keys on.
fn editor_window_handle(project_path: &Path, cx: &App) -> Option<WindowHandle<EditorWindow>> {
    let key = editor_key(project_path);
    cx.global::<AppWindows>()
        .editors
        .iter()
        .find(|(path, _)| path == &key)
        .map(|(_, handle)| *handle)
}

/// How Linux takes the editor off screen for the picker and brings it back.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorVisibilityRoute {
    /// Wayland: hide the surface and keep the window, as the main window does.
    Retained,
    /// X11: map or unmap the window.
    X11,
    /// A Wayland window that cannot hide itself stays where it is.
    Unchanged,
}

#[cfg(target_os = "linux")]
fn editor_visibility_route(
    retained: bool,
    wayland_portal: bool,
    visible: bool,
) -> EditorVisibilityRoute {
    if retained {
        EditorVisibilityRoute::Retained
    } else if visible || !wayland_portal {
        EditorVisibilityRoute::X11
    } else {
        EditorVisibilityRoute::Unchanged
    }
}

/// The gpui fork's error for a window closed before it acknowledged a
/// retained visibility request.
#[cfg(target_os = "linux")]
const VISIBILITY_WINDOW_CLOSED: &str = "Window closed during visibility transition";

/// A clip recorded from the picker reloads the editor, which closes the old
/// window while it comes back. That is only fine when a new editor window
/// for the same project took its place; every other error is reported.
#[cfg(target_os = "linux")]
fn editor_window_replaced(error: &str, replaced: bool) -> bool {
    error == VISIBILITY_WINDOW_CLOSED && replaced
}

/// [`observe_visibility`] for an editor window, which a reload can replace.
#[cfg(target_os = "linux")]
fn observe_editor_visibility<F, E>(
    receipt: F,
    visible: bool,
    project_path: PathBuf,
    previous: gpui::AnyWindowHandle,
    cx: &mut App,
) where
    F: std::future::Future<Output = Result<anyhow::Result<(u64, bool)>, E>> + Send + 'static,
    E: std::error::Error + Send + Sync + 'static,
{
    let task = gpui_tokio::Tokio::spawn(cx, async move {
        let (_, acknowledged) =
            tokio::time::timeout(std::time::Duration::from_secs(3), receipt).await???;
        anyhow::ensure!(
            acknowledged == visible,
            "Unexpected retained visibility acknowledgement"
        );
        Ok::<_, anyhow::Error>(())
    });
    cx.spawn(async move |cx| {
        let Err(error) = task
            .await
            .map_err(|error| error.to_string())
            .and_then(|result| result.map_err(|error| error.to_string()))
        else {
            return;
        };
        if error == VISIBILITY_SUPERSEDED {
            tracing::debug!(visible, "editor window visibility request superseded");
            return;
        }
        let replaced = cx.update(|cx| {
            editor_window_handle(&project_path, cx)
                .is_some_and(|handle| gpui::AnyWindowHandle::from(handle) != previous)
        });
        if editor_window_replaced(&error, replaced) {
            tracing::info!(visible, "editor window replaced while it was coming back");
            return;
        }
        tracing::error!(%error, visible, "Could not restore retained window visibility");
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn set_linux_editor_visible(
    project_path: &Path,
    window: &mut gpui::Window,
    visible: bool,
    cx: &mut App,
) {
    match editor_visibility_route(
        window.retained_visibility().is_some(),
        cap_recording::screenshot::uses_wayland_portal(),
        visible,
    ) {
        EditorVisibilityRoute::Retained => match window.set_retained_visibility(visible) {
            Ok(receipt) => {
                let previous = window.window_handle();
                observe_editor_visibility(receipt, visible, project_path.to_path_buf(), previous, cx);
                if visible {
                    tracing::info!("editor window shown");
                } else {
                    tracing::info!("editor window hidden for picker");
                }
            }
            Err(error) => tracing::warn!(%error, visible, "could not set the editor window visibility"),
        },
        EditorVisibilityRoute::X11 => match platform::set_x11_window_visible(window, visible) {
            Ok(()) if !visible => tracing::info!("editor window hidden for picker"),
            Ok(()) => {}
            Err(error) if visible => tracing::warn!(%error, "could not show the X11 editor window"),
            Err(error) => tracing::warn!(%error, "could not hide the X11 editor window"),
        },
        EditorVisibilityRoute::Unchanged => {}
    }
}

/// The `unminimize()/show()/set_focus()` triple both Tauri finish paths run on
/// the target editor (`src-tauri/src/recording.rs:3231-3237, 3268-3274`) --
/// `makeKeyAndOrderFront:` covers all three here, plus the display-link kick
/// every reshow in this app needs.
fn reveal_editor_window(project_path: &Path, cx: &mut App) {
    let Some(handle) = editor_window_handle(project_path, cx) else {
        return;
    };
    let native = handle
        .update(cx, |_, window, cx| {
            #[cfg(not(target_os = "linux"))]
            let _ = cx;
            // Showing a window already on screen changes nothing.
            #[cfg(target_os = "linux")]
            set_linux_editor_visible(project_path, window, true, cx);
            platform::native_window(window)
        })
        .ok()
        .flatten();
    cx.spawn(async move |cx| {
        if let Some(native) = &native {
            platform::show_native(native);
        }
        cx.update(|cx| {
            cx.activate(true);
            handle
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    platform::kick_display_link(window);
                    cx.notify();
                    window.refresh();
                })
                .ok();
        });
    })
    .detach();
}


#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_destroyed_gpu_is_evicted_even_before_another_frame_is_submitted() {
        let Ok(shared) = cap_rendering::create_shared_device().await else {
            eprintln!("no wgpu device; skipping");
            return;
        };
        let cached = CachedWgpuDevice::new(shared);
        let reused = cached.try_reuse().expect("healthy GPU should be shared");
        reused.device.destroy();
        assert!(cached.try_reuse().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn editor_leaves_the_screen_for_the_picker_on_wayland() {
        use EditorVisibilityRoute::{Retained, Unchanged, X11};
        // Wayland hides and shows the editor the way it does the main window.
        assert_eq!(editor_visibility_route(true, true, false), Retained);
        assert_eq!(editor_visibility_route(true, true, true), Retained);
        // X11 maps and unmaps it, as before.
        assert_eq!(editor_visibility_route(false, false, false), X11);
        assert_eq!(editor_visibility_route(false, false, true), X11);
        // A Wayland window that cannot hide itself is left alone.
        assert_eq!(editor_visibility_route(false, true, false), Unchanged);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_replaced_editor_window_excuses_a_visibility_error() {
        assert!(editor_window_replaced(VISIBILITY_WINDOW_CLOSED, true));
        // Closed with nothing in its place is still an error.
        assert!(!editor_window_replaced(VISIBILITY_WINDOW_CLOSED, false));
        // So is every other failure, replaced or not.
        assert!(!editor_window_replaced(
            "Unexpected retained visibility acknowledgement",
            true
        ));
        assert!(!editor_window_replaced("deadline has elapsed", true));
    }

    #[test]
    fn small_display_keeps_editor_and_minimum_size_inside_the_work_area() {
        let available = inset_work_area(Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1024.), px(684.)),
        });
        let preferred = size(px(1275.), px(800.));
        let bounds = fit_window_bounds(
            Bounds::centered_at(available.center(), preferred),
            available,
        );
        assert_eq!(bounds.origin, point(px(16.), px(41.)));
        assert_eq!(bounds.size, size(px(992.), px(652.)));
        assert_eq!(fitted_window_min_size(preferred, bounds), bounds.size);
    }

    #[test]
    fn spacious_display_preserves_preferred_editor_size() {
        let available = inset_work_area(Bounds {
            origin: point(px(0.), px(25.)),
            size: size(px(1920.), px(995.)),
        });
        let preferred = size(px(1275.), px(800.));
        let centered = Bounds::centered_at(available.center(), preferred);
        assert_eq!(fit_window_bounds(centered, available), centered);
        assert_eq!(fitted_window_min_size(preferred, centered), preferred);
    }

    #[test]
    fn scaled_work_areas_fit_without_changing_logical_pixel_sizes() {
        for logical_size in [size(px(1280.), px(650.)), size(px(853.), px(455.))] {
            let available = inset_work_area(Bounds {
                origin: point(px(0.), px(0.)),
                size: logical_size,
            });
            let bounds = fit_window_bounds(
                Bounds::centered_at(available.center(), size(px(782.), px(775.))),
                available,
            );
            assert_eq!(bounds.size.width, px(782.));
            assert_eq!(bounds.size.height, logical_size.height - px(32.));
            let minimum = fitted_window_min_size(size(px(780.), px(560.)), bounds);
            assert!(minimum.width <= bounds.size.width);
            assert!(minimum.height <= bounds.size.height);
        }
    }

    #[test]
    fn tiny_work_area_cannot_produce_an_inverted_clamp_range() {
        let available = inset_work_area(Bounds {
            origin: point(px(10.), px(20.)),
            size: size(px(1.), px(1.)),
        });
        let bounds = fit_window_bounds(
            Bounds::centered_at(available.center(), size(px(782.), px(775.))),
            available,
        );
        assert_eq!(bounds, available);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_work_area_preserves_horizontal_and_vertical_display_origins() {
        for display_origin in [
            point(px(-1440.), px(0.)),
            point(px(1920.), px(0.)),
            point(px(0.), px(-900.)),
            point(px(0.), px(1080.)),
            point(px(1691.), px(-1080.)),
        ] {
            let display = Bounds {
                origin: display_origin,
                size: size(px(1440.), px(900.)),
            };
            let available = global_macos_work_area(
                Bounds {
                    origin: point(px(0.), px(25.)),
                    size: size(px(1440.), px(825.)),
                },
                display,
            );
            assert_eq!(available.origin, display_origin + point(px(0.), px(25.)));
            assert_eq!(available.size, size(px(1440.), px(825.)));
        }
    }

    #[test]
    fn old_editor_close_preserves_a_reopened_window_for_the_same_project() {
        let path = PathBuf::from("recording.cap");
        let old = WindowHandle::<EditorWindow>::new(1_u64.into());
        let current = WindowHandle::<EditorWindow>::new(2_u64.into());
        let other = WindowHandle::<EditorWindow>::new(3_u64.into());
        let mut editors = vec![(path.clone(), current), (PathBuf::from("other.cap"), other)];
        assert_eq!(
            take_editor_window(&mut editors, &path, old.window_id()),
            None
        );
        assert_eq!(editors.len(), 2);
        assert_eq!(
            take_editor_window(&mut editors, &path, current.window_id()),
            Some(current)
        );
        assert_eq!(editors, vec![(PathBuf::from("other.cap"), other)]);
    }

    struct DeleteFixture(PathBuf);

    impl DeleteFixture {
        fn new() -> Self {
            let directory = std::env::temp_dir()
                .join(format!("cap-editor-delete-{}", crate::store::new_uuid_v4()));
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("source.mp4"), b"retained recording bytes").unwrap();
            Self(directory)
        }
    }

    impl Drop for DeleteFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn recording_files_are_not_deleted_before_editor_cleanup_finishes() {
        let fixture = DeleteFixture::new();
        let source = fixture.0.join("source.mp4");
        let (complete, completed) = tokio::sync::oneshot::channel();
        let deletion = delete_after_editor_cleanup(
            async { completed.await.map_err(|error| error.to_string()) },
            async { std::fs::remove_file(&source).map_err(|error| error.to_string()) },
        );
        tokio::pin!(deletion);
        tokio::select! {
            biased;
            _ = &mut deletion => panic!("deletion ran before cleanup completed"),
            _ = tokio::task::yield_now() => {}
        }
        assert_eq!(std::fs::read(&source).unwrap(), b"retained recording bytes");
        complete.send(()).unwrap();
        deletion.await.unwrap();
        assert!(!source.exists());
    }

    /// Opens a real project in the editor engine the way an editor window does
    /// (instance, transport driver, a decoded frame), then deletes it the way
    /// the editor's delete button does. Windows refuses to delete a file a
    /// decoder still has open, so the delete must wait for the engine.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn deleting_from_the_editor_releases_the_recordings_media() {
        let root = tempfile::tempdir().unwrap();
        let library = root.path().join("recordings");
        std::fs::create_dir(&library).unwrap();
        let bundle = library.join("delete.cap");
        let spec = cap_verify::catalog::basic(cap_verify::report::Tier::Fast);
        cap_verify::fixture::write_fixture(&spec, &bundle).unwrap();

        let instance = match cap_editor::EditorInstance::new_with_audio_output(
            bundle.clone(),
            |_| {},
            Box::new(|_, _| {}),
            shared_wgpu_device().await,
            Arc::new(cap_editor::AudioOutput::new_headless(Box::new(|_, _| {}))),
        )
        .await
        {
            Ok(instance) => instance,
            Err(error) if error.contains("No GPU adapter found") => {
                eprintln!("skipping: the editor needs a GPU adapter ({error})");
                return;
            }
            Err(error) => panic!("the editor failed to open the project: {error}"),
        };
        let (transport, driver, _engine_stopped) = editor_window::transport();
        tokio::spawn(editor_window::run_transport(instance.clone(), driver));
        let decoded = instance.segment_medias[0]
            .decoders
            .get_frames(0.5, true, true, cap_project::ClipOffsets::default())
            .await;
        assert!(decoded.is_some(), "the editor decoded no frame");

        // The window's transport handle goes away a moment after deletion
        // starts, as it does when the window is torn down, and only then does
        // the driver let go of the engine and its open decoders.
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            drop(transport);
        });
        let engine = Arc::downgrade(&instance);
        let result = delete_after_editor_cleanup(
            async {
                release_editor_instance(instance).await;
                Ok(())
            },
            async {
                assert_eq!(
                    engine.strong_count(),
                    0,
                    "deletion started while the editor engine still had the media open"
                );
                crate::library::delete_recording_directory_in(&[library.clone()], &bundle)
            },
        )
        .await;
        assert_eq!(result, Ok(()));
        assert!(!bundle.exists());
    }

    #[tokio::test]
    async fn failed_editor_cleanup_leaves_original_recording_bytes_untouched() {
        let fixture = DeleteFixture::new();
        let source = fixture.0.join("source.mp4");
        let result = delete_after_editor_cleanup(async { Err("cleanup failed".into()) }, async {
            std::fs::remove_file(&source).map_err(|error| error.to_string())
        })
        .await;
        assert_eq!(result, Err("cleanup failed".into()));
        assert_eq!(std::fs::read(source).unwrap(), b"retained recording bytes");
    }
}
