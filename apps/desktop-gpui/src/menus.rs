//! The app menu bar and the window shortcuts behind it.
//!
//! The menu itself is [`build_menus`], the GPUI model for the native menu bar.
//! macOS standard menu items are upgraded in `platform` after GPUI installs it.
//! gpui builds the real `NSMenu` from it and takes each item's key equivalent
//! from the *keymap*, so an action with no `KeyBinding` renders without a
//! shortcut and an action with no live handler renders disabled. Every action
//! below is bound in [`init`] and given a global handler there, and the Edit
//! menu deliberately gets neither -- its items carry the *text field's*
//! actions, whose bindings are scoped to the `TextInput` key context, so ⌘Z is
//! a menu key equivalent only while a field is focused and falls through to
//! the editor's own project-undo otherwise.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, Global, KeyBinding, Menu, MenuItem, OsAction, Subscription, SystemMenuType, actions};

use crate::{
    i18n::tr,
    platform,
    session::{Phase, RecordingSession},
    ui::text_input,
};

/// `productName` in `tauri.conf.json`, which is what macOS renames the first
/// submenu to.
pub const APP_NAME: &str = crate::branding::PRODUCT_NAME;

pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

actions!(
    cap,
    [
        /// `orderFrontStandardAboutPanel`.
        About,
        /// ⌘H.
        HideSelf,
        /// ⌥⌘H.
        HideOthers,
        /// The Cap menu's explicit Quit item -- ⌘Q.
        Quit,
        OpenFile,
        NewBlankProject,
        ImportMedia,
        HelpDocs,
        HelpFaq,
        HelpSelfHosting,
        HelpCenter,
        HelpStatus,
        HelpDiscord,
        /// ⌘W, in both the File and Window menus.
        CloseWindow,
        /// ⌘M.
        Minimize,
        /// Titled "Zoom" on macOS, with no accelerator.
        Zoom,
        /// ⌃⌘F.
        ToggleFullscreen,
    ]
);

pub mod timeline {
    gpui::actions!(
        cap_timeline,
        [
            SplitAtPlayhead,
            TrimStartToPlayhead,
            TrimEndToPlayhead,
            MarkIn,
            MarkOut,
            ClearInAndOut,
            DeleteRange,
            SelectRangeTool,
            ZoomIn,
            ZoomOut,
            ZoomToFit,
        ]
    );
}

pub const EDITOR_KEY_CONTEXT: &str = "CapEditor";

/// Only modified shortcuts are bound here. A bare letter bound as a key
/// binding is matched before a text field ever sees it, so I, O, Q and W stay
/// in the editor's own key handler.
pub(crate) fn timeline_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new(
            "secondary-k",
            timeline::SplitAtPlayhead,
            Some(EDITOR_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "secondary-b",
            timeline::SplitAtPlayhead,
            Some(EDITOR_KEY_CONTEXT),
        ),
    ]
}

/// Bind the keys, register the handlers, install the menu bar. Called once from
/// `main`, after [`crate::app_windows::init`] -- every handler reaches into the
/// window registry.
pub fn init(cx: &mut App) {
    // No key context: these are window/application commands, not field
    // commands. Deliberately *not* including cmd-z/x/c/v/a -- those stay the
    // text field's own `TextInput`-scoped bindings (and, for the editor, its
    // `on_key_down` project-undo). A global binding here would shadow both.
    cx.bind_keys(bindings());
    cx.bind_keys(timeline_bindings());

    cx.on_action(|_: &About, cx: &mut App| {
        cx.spawn(async move |_| platform::show_about_panel(APP_NAME, app_version()))
            .detach();
    });
    cx.on_action(|_: &HideSelf, cx: &mut App| cx.hide());
    cx.on_action(|_: &HideOthers, cx: &mut App| cx.hide_other_apps());
    cx.on_action(|_: &Quit, cx: &mut App| quit(QuitSource::AppMenu, cx));
    cx.on_action(|_: &OpenFile, cx: &mut App| {
        let (files, directories) = if cfg!(target_os = "macos") {
            (true, false)
        } else {
            (false, true)
        };
        let paths = cx.prompt_for_paths(gpui::PathPromptOptions {
            files,
            directories,
            multiple: false,
            prompt: Some(tr::menu::file::open_prompt().into()),
        });
        cx.spawn(async move |cx| {
            if let Ok(Ok(Some(paths))) = paths.await
                && let Some(path) = paths.into_iter().next()
            {
                cx.update(|cx| {
                    if crate::import::is_supported_video_import_path(&path) {
                        crate::import::import_video_from_path(path, cx);
                    } else if crate::import::is_supported_audio_import_path(&path) {
                        crate::import::import_audio_from_path(path, cx);
                    } else {
                        crate::app_windows::open_editor(path, cx);
                    }
                    cx.activate(true);
                });
            }
        })
        .detach();
    });
    cx.on_action(|_: &NewBlankProject, cx: &mut App| {
        crate::audio_project::open_blank_in_editor(cx);
    });
    cx.on_action(|_: &ImportMedia, cx: &mut App| {
        crate::import::pick_and_import_media(cx);
    });
    cx.on_action(|_: &HelpDocs, cx: &mut App| cx.open_url("https://cap.so/docs"));
    cx.on_action(|_: &HelpFaq, cx: &mut App| cx.open_url("https://cap.so/faq"));
    cx.on_action(|_: &HelpSelfHosting, cx: &mut App| cx.open_url("https://cap.so/self-hosting"));
    cx.on_action(|_: &HelpCenter, cx: &mut App| cx.open_url("https://help.cap.so/"));
    cx.on_action(|_: &HelpStatus, cx: &mut App| cx.open_url("https://cap.openstatus.dev/"));
    cx.on_action(|_: &HelpDiscord, cx: &mut App| cx.open_url("https://cap.link/discord"));
    cx.on_action(|_: &CloseWindow, cx: &mut App| close_key_window(cx));
    cx.on_action(|_: &Minimize, cx: &mut App| with_key_native(cx, platform::minimize_native));
    cx.on_action(|_: &Zoom, cx: &mut App| with_key_native(cx, platform::zoom_native));
    cx.on_action(|_: &ToggleFullscreen, cx: &mut App| {
        #[cfg(target_os = "windows")]
        if let Some(handle) = cx.active_window() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.toggle_fullscreen());
            });
        }
        #[cfg(not(target_os = "windows"))]
        with_key_native(cx, platform::toggle_fullscreen_native)
    });

    install_menus(cx);
    MENUS_INSTALLED.store(true, Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    if crate::i18n::current() != crate::i18n::Locale::En {
        register_system_menus();
    }
}

static MENUS_INSTALLED: AtomicBool = AtomicBool::new(false);

/// gpui only registers a Window menu titled "Window" and never registers Help.
/// English keeps exactly what gpui sets up; a translated bar gets both.
#[cfg(target_os = "macos")]
fn register_system_menus() {
    let translated = crate::i18n::current() != crate::i18n::Locale::En;
    platform::register_system_menus(
        tr::menu::window::title(),
        translated.then(tr::menu::help::title),
    );
}

fn install_menus(cx: &mut App) {
    cx.set_menus(build_menus());
    #[cfg(target_os = "macos")]
    platform::patch_standard_application_menu();
}

pub(crate) fn bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", HideSelf, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
    ]
}

/// The menu bar model.
pub fn build_menus() -> Vec<Menu> {
    vec![
        Menu {
            name: APP_NAME.into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr::menu::app::about(), About),
                MenuItem::separator(),
                MenuItem::os_submenu(tr::menu::app::services(), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(tr::menu::app::hide(), HideSelf),
                MenuItem::action(tr::menu::app::hide_others(), HideOthers),
                MenuItem::separator(),
                MenuItem::action(tr::menu::app::quit(), Quit),
            ],
        },
        Menu {
            name: tr::menu::file::title().into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr::menu::file::new_blank_project(), NewBlankProject),
                MenuItem::action(tr::menu::file::open_file(), OpenFile),
                MenuItem::action(tr::menu::file::import_media(), ImportMedia),
                MenuItem::separator(),
                MenuItem::action(tr::menu::file::close_window(), CloseWindow),
            ],
        },
        Menu {
            name: tr::menu::edit::title().into(),
            disabled: false,
            // The text field's own actions, tagged with the AppKit selector
            // that belongs to each. gpui routes `cut:`/`copy:`/`paste:`/
            // `selectAll:` through the app delegate back into
            // `cx.dispatch_action`, so all six land in whatever element holds
            // focus -- there is no separate "menu implementation" of copy.
            items: vec![
                MenuItem::os_action(tr::menu::edit::undo(), text_input::Undo, OsAction::Undo),
                MenuItem::os_action(tr::menu::edit::redo(), text_input::Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action(tr::menu::edit::cut(), text_input::Cut, OsAction::Cut),
                MenuItem::os_action(tr::menu::edit::copy(), text_input::Copy, OsAction::Copy),
                MenuItem::os_action(tr::menu::edit::paste(), text_input::Paste, OsAction::Paste),
                MenuItem::os_action(
                    tr::menu::edit::select_all(),
                    text_input::SelectAll,
                    OsAction::SelectAll,
                ),
            ],
        },
        Menu {
            name: tr::menu::timeline::title().into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr::menu::timeline::split(), timeline::SplitAtPlayhead),
                MenuItem::action(
                    tr::menu::timeline::trim_start(),
                    timeline::TrimStartToPlayhead,
                ),
                MenuItem::action(tr::menu::timeline::trim_end(), timeline::TrimEndToPlayhead),
                MenuItem::separator(),
                MenuItem::action(tr::menu::timeline::mark_in(), timeline::MarkIn),
                MenuItem::action(tr::menu::timeline::mark_out(), timeline::MarkOut),
                MenuItem::action(tr::menu::timeline::clear_range(), timeline::ClearInAndOut),
                MenuItem::action(tr::menu::timeline::delete_range(), timeline::DeleteRange),
                MenuItem::action(tr::menu::timeline::select_tool(), timeline::SelectRangeTool),
                MenuItem::separator(),
                MenuItem::action(tr::menu::timeline::zoom_in(), timeline::ZoomIn),
                MenuItem::action(tr::menu::timeline::zoom_out(), timeline::ZoomOut),
                MenuItem::action(tr::menu::timeline::zoom_to_fit(), timeline::ZoomToFit),
            ],
        },
        Menu {
            name: tr::menu::view::title().into(),
            disabled: false,
            // muda's own string for this item is "Toggle Full Screen"; AppKit
            // relabels any item wired to `toggleFullScreen:` to "Enter Full
            // Screen", which is what the shipping menu shows. Our item carries
            // a gpui action rather than that selector, so the title is written
            // out -- and, unlike the shipping one, does not flip to "Exit Full
            // Screen" while fullscreen (noted deviation).
            items: vec![MenuItem::action(
                tr::menu::view::enter_full_screen(),
                ToggleFullscreen,
            )],
        },
        Menu {
            // gpui_macos hands this menu to `setWindowsMenu:` only when its
            // title is exactly "Window" (platform.rs:274); [`refresh`]
            // registers a translated one.
            name: tr::menu::window::title().into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr::menu::window::minimize(), Minimize),
                MenuItem::action(tr::menu::window::zoom(), Zoom),
                MenuItem::separator(),
                MenuItem::action(tr::menu::window::close_window(), CloseWindow),
            ],
        },
        Menu {
            name: tr::menu::help::title().into(),
            disabled: false,
            items: vec![
                MenuItem::action(tr::menu::help::documentation(), HelpDocs),
                MenuItem::action(tr::menu::help::faq(), HelpFaq),
                MenuItem::action(tr::menu::help::self_hosting(), HelpSelfHosting),
                MenuItem::action(tr::menu::help::help_center(), HelpCenter),
                MenuItem::action(tr::menu::help::system_status(), HelpStatus),
                MenuItem::action(tr::menu::help::discord(), HelpDiscord),
            ],
        },
    ]
}

// -- Window commands ---------------------------------------------------------

/// Run an AppKit window command on the key window, from a task.
///
/// `miniaturize:`, `zoom:` and `toggleFullScreen:` all synchronously re-enter
/// gpui's own move/resize/occlusion callbacks, so they may not run inside the
/// update that read the handle -- the `place_overlay_panel` rule, which is also
/// why gpui's own `Window::minimize_window` is not called here.
fn with_key_native(cx: &mut App, action: fn(&platform::NativeWindow)) {
    let active = cx.active_window();
    // A ⌘-keystroke action arrives *inside* the key window's own dispatch,
    // which holds that window's lease -- `handle.update` on the same window
    // returns Err there (observed: ⌘W resolved no native handle and silently
    // did nothing). Deferred, so the lease is back first. The menu-click path
    // has no lease and rides the same defer unharmed.
    cx.defer(move |cx| {
        let Some(handle) = active.or_else(|| key_window(cx)) else {
            tracing::info!("window command: no key window");
            return;
        };
        let native = handle
            .update(cx, |_, window, _| platform::native_window(window))
            .ok()
            .flatten();
        cx.spawn(async move |_| {
            if let Some(native) = &native {
                action(native);
            }
        })
        .detach();
    });
}

/// ⌘W, the File > Close Window item, and the Window > Close Window item.
///
/// Every window closes through its own close path -- `performClose:`, i.e.
/// what clicking its red traffic light sends -- so `on_window_should_close`
/// runs and the registry bookkeeping (`editor_closed`) happens exactly once,
/// on one code path.
pub fn close_key_window(cx: &mut App) {
    if let Some(handle) = cx.active_window() {
        close_window_by_handle(handle, cx);
        return;
    }
    // The keystroke can arrive while gpui tracks no key window; the key
    // window's lease is held during its own dispatch, so look it up deferred.
    cx.defer(|cx| match key_window(cx) {
        Some(handle) => close_window_by_handle(handle, cx),
        None => tracing::info!("close window: no key window"),
    });
}

/// The key window, if it has a close button. Call it deferred: the key
/// window's lease is held during its own dispatch.
fn key_window(cx: &mut App) -> Option<gpui::AnyWindowHandle> {
    cx.windows().into_iter().find(|handle| {
        handle
            .update(cx, |_, window, _| {
                window.is_window_active() && platform::window_is_closable(window)
            })
            .unwrap_or(false)
    })
}

/// The ⌘W body, keyed by handle.
pub fn close_window_by_handle(handle: gpui::AnyWindowHandle, cx: &mut App) {
    tracing::info!("close window");
    // Deferred for the `with_key_native` reason: the ⌘W keystroke's dispatch
    // holds the key window's lease.
    cx.defer(move |cx| {
        #[cfg(target_os = "linux")]
        if handle
            .update(cx, |_, window, _| request_x11_close(window))
            .unwrap_or(false)
        {
            return;
        }
        let native = handle
            .update(cx, |_, window, _| platform::native_window(window))
            .ok()
            .flatten();
        cx.spawn(async move |_| {
            if let Some(native) = &native {
                platform::close_native(native);
            }
        })
        .detach();
    });
}

/// X11's form of `performClose:`: the window manager's close request
/// (`WM_DELETE_WINDOW`), sent to the window itself, so it closes exactly as
/// its title bar's close button closes it. Windows the window manager does
/// not manage (override-redirect panels such as the controls bar and the
/// camera bubble) have no close button and are left alone, as `⌘W` leaves
/// them on macOS. False when nothing was sent.
#[cfg(target_os = "linux")]
fn request_x11_close(window: &gpui::Window) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ClientMessageEvent, ConnectionExt as _, EventMask};

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return false;
    };
    let id = match handle.as_raw() {
        RawWindowHandle::Xlib(handle) => match u32::try_from(handle.window) {
            Ok(id) => id,
            Err(_) => return false,
        },
        RawWindowHandle::Xcb(handle) => handle.window.get(),
        _ => return false,
    };
    let send = || -> anyhow::Result<bool> {
        let (connection, _) = x11rb::connect(None)?;
        if connection
            .get_window_attributes(id)?
            .reply()?
            .override_redirect
        {
            return Ok(false);
        }
        let atom = |name: &[u8]| -> anyhow::Result<u32> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        let protocols = atom(b"WM_PROTOCOLS")?;
        let delete = atom(b"WM_DELETE_WINDOW")?;
        let event =
            ClientMessageEvent::new(32, id, protocols, [delete, x11rb::CURRENT_TIME, 0, 0, 0]);
        connection
            .send_event(false, id, EventMask::NO_EVENT, event)?
            .check()?;
        connection.flush()?;
        Ok(true)
    };
    match send() {
        Ok(sent) => {
            if sent {
                tracing::info!("close window: sent the X11 close request");
            }
            sent
        }
        Err(error) => {
            tracing::warn!(%error, "close window: X11 close request failed");
            false
        }
    }
}

const QUIT_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Copy, Debug)]
pub enum QuitSource {
    AppMenu,
    #[cfg(target_os = "macos")]
    NativeTermination,
    #[cfg(target_os = "macos")]
    NativeQuitHandlerUnavailable,
    /// SIGTERM or logind's PrepareForShutdown: logout, shutdown or `kill`.
    #[cfg(target_os = "linux")]
    SessionEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitAction {
    Wait,
    Exit,
    Failed,
    TimedOut,
}

#[derive(Default)]
struct QuitGate {
    generation: u64,
    pending: Option<u64>,
    exit_committed: bool,
}

impl QuitGate {
    fn cancel_exit(&mut self) {
        self.exit_committed = false;
    }

    fn request(&mut self, phase: Phase) -> Option<(u64, QuitAction)> {
        if self.exit_committed || self.pending.is_some() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let action = match phase {
            Phase::Idle => QuitAction::Exit,
            Phase::Stopping => QuitAction::Wait,
        };
        if action != QuitAction::Exit {
            self.pending = Some(self.generation);
        } else {
            self.exit_committed = true;
        }
        Some((self.generation, action))
    }

    fn advance(
        &mut self,
        generation: u64,
        phase: Phase,
        failed: bool,
        timed_out: bool,
    ) -> QuitAction {
        if self.pending != Some(generation) {
            return QuitAction::Wait;
        }
        let action = if failed {
            QuitAction::Failed
        } else if phase == Phase::Idle {
            QuitAction::Exit
        } else if timed_out {
            QuitAction::TimedOut
        } else {
            QuitAction::Wait
        };
        if matches!(
            action,
            QuitAction::Exit | QuitAction::Failed | QuitAction::TimedOut
        ) {
            self.pending = None;
        }
        if action == QuitAction::Exit {
            self.exit_committed = true;
        }
        action
    }
}

#[derive(Default)]
struct QuitCoordinator {
    gate: QuitGate,
    observer: Option<Subscription>,
    /// The session error showing when Quit was chosen. A pause or resume
    /// failure stays in `error` while the recording carries on; only an error
    /// raised after the request means the stop itself failed.
    error_at_request: Option<String>,
    /// A logout, shutdown or SIGTERM is waiting: nobody can answer a dialog,
    /// so a stop that fails or runs out of time quits with its files kept.
    #[cfg(target_os = "linux")]
    session_end: bool,
}

fn quit_stop_failed(error: Option<&str>, error_at_request: Option<&str>) -> bool {
    error.is_some() && error != error_at_request
}

impl Global for QuitCoordinator {}

fn quit_phase(phase: Phase, ui_cleanup_pending: bool) -> Phase {
    if phase == Phase::Idle && ui_cleanup_pending {
        Phase::Stopping
    } else {
        phase
    }
}

pub fn quit(source: QuitSource, cx: &mut App) {
    tracing::info!(?source, "quit requested");
    let session = RecordingSession::global(cx);
    if !cx.has_global::<QuitCoordinator>() {
        cx.set_global(QuitCoordinator::default());
    }
    let phase = session.read(cx).phase;
    let finishing = crate::recording::studio_thumbnails_pending();
    let Some((generation, action)) = cx
        .global_mut::<QuitCoordinator>()
        .gate
        .request(quit_phase(phase, finishing))
    else {
        // A quit already under way becomes a session end too, so it cannot
        // stop at a dialog nobody will answer.
        #[cfg(target_os = "linux")]
        if matches!(source, QuitSource::SessionEnd) {
            cx.global_mut::<QuitCoordinator>().session_end = true;
        }
        return;
    };
    #[cfg(target_os = "linux")]
    let session_end = matches!(source, QuitSource::SessionEnd);
    #[cfg(target_os = "linux")]
    {
        cx.global_mut::<QuitCoordinator>().session_end = session_end;
    }
    if action == QuitAction::Exit {
        apply_quit_action(action, cx);
        return;
    }
    cx.global_mut::<QuitCoordinator>().error_at_request = session.read(cx).error.clone();
    #[cfg(target_os = "linux")]
    let stop_timeout = if session_end {
        crate::linux_session_end::SESSION_END_STOP_TIMEOUT
    } else {
        QUIT_STOP_TIMEOUT
    };
    #[cfg(not(target_os = "linux"))]
    let stop_timeout = QUIT_STOP_TIMEOUT;

    tracing::info!("quit requested during a recording; stopping it first");
    let observer = cx.observe(&session, move |_, cx| {
        advance_pending_quit(generation, false, cx)
    });
    cx.global_mut::<QuitCoordinator>().observer = Some(observer);
    cx.spawn(async move |cx| {
        cx.background_executor().timer(stop_timeout).await;
        cx.update(|cx| advance_pending_quit(generation, true, cx));
    })
    .detach();
    apply_quit_action(action, cx);
}

fn advance_pending_quit(generation: u64, timed_out: bool, cx: &mut App) {
    let session = RecordingSession::global(cx);
    let phase = quit_phase(
        session.read(cx).phase,
        crate::recording::studio_thumbnails_pending(),
    );
    let failed = quit_stop_failed(
        session.read(cx).error.as_deref(),
        cx.global::<QuitCoordinator>().error_at_request.as_deref(),
    );
    let action = cx
        .global_mut::<QuitCoordinator>()
        .gate
        .advance(generation, phase, failed, timed_out);
    apply_quit_action(action, cx);
}

fn apply_quit_action(action: QuitAction, cx: &mut App) {
    match action {
        QuitAction::Wait => {}
        QuitAction::Exit => {
            cx.global_mut::<QuitCoordinator>().observer = None;
            cx.defer(|cx| {
                if let Err(error) = crate::app_windows::flush_pending_editor_saves(cx) {
                    #[cfg(target_os = "linux")]
                    if cx.global::<QuitCoordinator>().session_end {
                        tracing::error!(
                            %error,
                            "the session is ending; quitting although editor changes could not be saved"
                        );
                        cx.quit();
                        return;
                    }
                    cx.global_mut::<QuitCoordinator>().gate.cancel_exit();
                    tracing::error!(%error, "quit canceled because editor changes could not be saved");
                    cx.spawn(async move |_| {
                        platform::alert_dialog(tr::dialog::quit::still_open(), &error);
                    })
                    .detach();
                    return;
                }
                #[cfg(target_os = "macos")]
                platform::permit_native_quit();
                cx.quit();
            });
        }
        QuitAction::Failed | QuitAction::TimedOut => {
            cx.global_mut::<QuitCoordinator>().observer = None;
            #[cfg(target_os = "linux")]
            if cx.global::<QuitCoordinator>().session_end {
                tracing::warn!(
                    ?action,
                    "the session is ending; quitting with the recording files kept for recovery"
                );
                quit_with_unconfirmed_recording(cx);
                return;
            }
            let message = RecordingSession::global(cx).update(cx, |session, cx| {
                let message = match session.error.as_deref() {
                    Some(error) => {
                        tr::dialog::quit::canceled(crate::i18n::messages::localize(error))
                    }
                    None if action == QuitAction::TimedOut => tr::dialog::quit::pending().into(),
                    None => tr::dialog::quit::unconfirmed().into(),
                };
                session.error = Some(message.clone());
                cx.notify();
                message
            });
            tracing::warn!(%message);
            let detail = format!("{message}\n\n{}", tr::dialog::quit::files_kept());
            cx.spawn(async move |cx| {
                let quit_anyway = platform::confirm_dialog(
                    tr::dialog::quit::still_open(),
                    &detail,
                    tr::dialog::quit::quit_anyway(),
                    tr::dialog::quit::keep_open(),
                    true,
                );
                if quit_anyway {
                    cx.update(quit_with_unconfirmed_recording);
                }
            })
            .detach();
        }
    }
}

/// The user chose to quit although the recording could not be confirmed
/// stopped. Every fragment written so far is already on disk, so this is
/// never worse than the force quit it replaces.
fn quit_with_unconfirmed_recording(cx: &mut App) {
    tracing::warn!("quitting with an unconfirmed recording stop; its files are kept for recovery");
    let coordinator = cx.global_mut::<QuitCoordinator>();
    coordinator.gate.pending = None;
    coordinator.gate.exit_committed = true;
    apply_quit_action(QuitAction::Exit, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quit_waits_for_recording_ui_restoration() {
        let mut gate = QuitGate::default();
        let (generation, action) = gate.request(quit_phase(Phase::Idle, true)).unwrap();
        assert_ne!(action, QuitAction::Exit);
        assert_eq!(
            gate.advance(generation, quit_phase(Phase::Idle, true), false, false),
            QuitAction::Wait
        );
        assert_eq!(
            gate.advance(generation, quit_phase(Phase::Idle, false), false, false),
            QuitAction::Exit
        );
    }

    #[test]
    fn restoration_failure_or_timeout_keeps_cap_open() {
        for failed in [false, true] {
            let mut gate = QuitGate::default();
            let (generation, _) = gate.request(quit_phase(Phase::Idle, true)).unwrap();
            assert_eq!(
                gate.advance(generation, quit_phase(Phase::Idle, true), failed, !failed),
                if failed {
                    QuitAction::Failed
                } else {
                    QuitAction::TimedOut
                }
            );
            assert_eq!(
                gate.advance(generation, quit_phase(Phase::Idle, false), false, false),
                QuitAction::Wait
            );
        }
    }

    #[test]
    fn quit_deadline_does_not_authorize_exit_after_a_delayed_stop() {
        let mut gate = QuitGate::default();
        let (generation, action) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(action, QuitAction::Wait);
        assert_eq!(
            gate.advance(generation, Phase::Stopping, false, false),
            QuitAction::Wait
        );
        assert_eq!(
            gate.advance(generation, Phase::Stopping, false, true),
            QuitAction::TimedOut
        );
        assert_eq!(
            gate.advance(generation, Phase::Idle, false, false),
            QuitAction::Wait
        );
        assert!(gate.pending.is_none());
    }

    #[test]
    fn failed_stop_cancels_quit_instead_of_exiting_or_retrying_stop() {
        let mut gate = QuitGate::default();
        let (generation, _) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(
            gate.advance(generation, Phase::Stopping, false, false),
            QuitAction::Wait
        );
        assert_eq!(
            gate.advance(generation, Phase::Stopping, true, false),
            QuitAction::Failed
        );
        assert_eq!(
            gate.advance(generation, Phase::Idle, false, true),
            QuitAction::Wait
        );
    }

    /// A failed pause leaves its message in the session error while the
    /// recording carries on. Quitting then has to stop and exit, not report
    /// that message as a failed stop and leave Cap open.
    #[test]
    fn an_error_from_before_quit_does_not_fail_the_stop() {
        let pause_error = "Pause failed. Use Stop if recording cannot continue safely.";
        assert!(!quit_stop_failed(None, None));
        assert!(!quit_stop_failed(Some(pause_error), Some(pause_error)));
        assert!(quit_stop_failed(Some("Stop task failed."), None));
        assert!(quit_stop_failed(
            Some("Stop task failed."),
            Some(pause_error)
        ));

        let mut gate = QuitGate::default();
        let (generation, action) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(action, QuitAction::Wait);
        let failed = quit_stop_failed(Some(pause_error), Some(pause_error));
        assert_eq!(
            gate.advance(generation, Phase::Stopping, failed, false),
            QuitAction::Wait
        );
        let failed = quit_stop_failed(Some(pause_error), Some(pause_error));
        assert_eq!(
            gate.advance(generation, Phase::Idle, failed, false),
            QuitAction::Exit
        );
    }

    #[test]
    fn repeated_quit_does_not_replace_the_pending_request() {
        let mut gate = QuitGate::default();
        let (generation, _) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(gate.request(Phase::Stopping), None);
        assert_eq!(gate.request(Phase::Idle), None);
        assert_eq!(
            gate.advance(generation, Phase::Idle, false, false),
            QuitAction::Exit
        );
    }

    #[test]
    fn idle_quit_has_no_stop_or_deadline_wait() {
        let mut gate = QuitGate::default();
        let (_, action) = gate.request(Phase::Idle).unwrap();
        assert_eq!(action, QuitAction::Exit);
        assert!(gate.pending.is_none());
        assert!(gate.exit_committed);
    }

    #[test]
    fn failed_editor_save_allows_recording_and_a_later_quit() {
        for phase in [Phase::Idle, Phase::Stopping] {
            let mut gate = QuitGate::default();
            let (previous, action) = gate.request(phase).unwrap();
            if action == QuitAction::Wait {
                assert_eq!(
                    gate.advance(previous, Phase::Idle, false, false),
                    QuitAction::Exit
                );
            }
            gate.cancel_exit();
            let (current, action) = gate.request(Phase::Idle).unwrap();
            assert_ne!(previous, current);
            assert_eq!(action, QuitAction::Exit);
            assert_eq!(
                gate.advance(previous, Phase::Idle, false, true),
                QuitAction::Wait
            );
            assert!(gate.exit_committed);
        }
    }

    #[test]
    fn committed_exit_closes_recording_admission_before_the_native_callback() {
        let mut gate = QuitGate::default();
        let (generation, _) = gate.request(Phase::Stopping).unwrap();
        assert!(!gate.exit_committed);
        assert_eq!(
            gate.advance(generation, Phase::Idle, false, false),
            QuitAction::Exit
        );
        assert!(gate.exit_committed);
        assert_eq!(gate.request(Phase::Idle), None);
        assert_eq!(
            gate.advance(generation, Phase::Idle, false, true),
            QuitAction::Wait
        );
        assert!(gate.exit_committed);
    }

    #[test]
    fn expired_quit_cannot_affect_a_new_recording_or_quit_request() {
        let mut gate = QuitGate::default();
        let (old, _) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(
            gate.advance(old, Phase::Stopping, false, true),
            QuitAction::TimedOut
        );
        assert!(!gate.exit_committed);
        let (current, _) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(
            gate.advance(old, Phase::Idle, false, true),
            QuitAction::Wait
        );
        assert_eq!(
            gate.advance(current, Phase::Stopping, false, false),
            QuitAction::Wait
        );
        assert_eq!(
            gate.advance(current, Phase::Idle, false, false),
            QuitAction::Exit
        );
    }

    #[test]
    fn completed_capture_with_finalization_error_does_not_exit() {
        let mut gate = QuitGate::default();
        let (generation, _) = gate.request(Phase::Stopping).unwrap();
        assert_eq!(
            gate.advance(generation, Phase::Idle, true, false),
            QuitAction::Failed
        );
        assert!(gate.pending.is_none());
    }
}

