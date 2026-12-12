//! Cap's standalone video editor, in gpui.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app_sounds;
mod app_windows;
mod assets;
mod audio_project;
mod branding;
mod camera_picture;
mod caption_export;
mod crash_capture;
mod diagnostics;
mod editor_audio;
mod editor_audio_only;
mod editor_canvas;
mod editor_clips;
mod editor_color;
mod editor_crop;
mod editor_edits;
mod editor_export;
mod editor_magic_wand;
#[cfg_attr(windows, allow(dead_code))]
mod editor_modal;
mod editor_panels;
mod editor_preparing;
mod editor_shapes;
mod editor_side_panel;
mod editor_sidebar;
mod editor_tabs;
mod editor_timeline;
mod editor_voice_eq;
mod editor_window;
mod encoder_recovery;
mod frame_image;
mod i18n;
mod import;
mod instant_integrity;
mod jpeg_thumbnail;
mod library;
#[cfg(target_os = "linux")]
mod linux_app_menu;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux_dialog;
#[cfg(target_os = "linux")]
mod linux_close_key;
#[cfg(target_os = "linux")]
mod linux_display;
#[cfg(target_os = "linux")]
mod linux_hand_off;
#[cfg(target_os = "linux")]
mod linux_portal_id;
#[cfg(target_os = "linux")]
mod linux_private_temp;
#[cfg(target_os = "linux")]
mod linux_session_end;
#[cfg(target_os = "linux")]
mod linux_wallpaper;
mod looks;
mod menus;
mod permissions;
mod platform;
mod presets;
mod project_save;
mod recording;
mod session;
mod single_instance;
mod startup;
mod store;
mod style_presets;
mod theme;
mod transcript;
#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
mod parakeet_split;
mod transcription;
mod ui;
mod unused_media;
mod updates;
#[cfg(target_os = "linux")]
mod wayland_clipboard;
#[cfg(target_os = "linux")]
mod wayland_drag;
#[cfg(target_os = "linux")]
mod x11_drag;
#[cfg(target_os = "linux")]
mod x11_query;

use gpui::App;

use crate::{assets::Assets, session::RecordingSession};

/// `CAP_GPUI_AUTO_EDITOR`: a `.cap` path, or `1` for the newest studio
/// recording the library scan finds.
fn resolve_auto_editor(target: &str) -> Option<std::path::PathBuf> {
    if target != "1" {
        let path = std::path::PathBuf::from(target);
        return path.is_dir().then_some(path);
    }
    library::recent_media()
        .into_iter()
        .find(|item| item.kind == library::MediaKind::Studio)
        .map(|item| item.bundle)
}

/// zbus warns whenever a portal request object is gone before its
/// properties are cached, which every finished portal request is; at `warn`
/// that filled each Linux log with lines that say nothing.
const DEFAULT_LOG_FILTER: &str =
    "warn,Vexil=info,wgpu_core=error,wgpu_hal=error,zbus::proxy=error";

/// stdout, plus a rolling daily file the Feedback page can upload.
///
/// `tracing_appender::rolling::daily` into [`diagnostics::logs_dir`] under
/// the `vexil.log` prefix. Returns the non-blocking writer's
/// guard, which has to outlive `main` or the last lines never reach the disk.
fn init_logging() -> Option<tracing_appender::non_blocking::WorkerGuard> {
    use tracing_subscriber::{Layer as _, layer::SubscriberExt as _, util::SubscriberInitExt as _};

    // The binary is `Vexil`, so the crate these spans are recorded under is
    // `Vexil` -- not `cap_desktop_gpui`, which is the package name and
    // matches nothing.
    let filter = || {
        tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| DEFAULT_LOG_FILTER.into())
    };

    let file = create_log_appender(&diagnostics::logs_dir(), diagnostics::LOG_FILE_PREFIX).map(
        |appender| {
            let (writer, guard) = tracing_appender::non_blocking(
                cap_utils::diagnostic_writer::DiagnosticWriter::new(
                    appender,
                    &diagnostics::logs_dir(),
                    diagnostics::LOG_FILE_PREFIX,
                ),
            );
            let queue_errors = writer.error_counter();
            cap_utils::operation_diagnostics::install_queue_loss_counter(move || {
                queue_errors.dropped_lines()
            });
            let diagnostic_writer = writer.clone();
            cap_utils::operation_diagnostics::install_sink(
                cap_utils::operation_diagnostics::AppInfo {
                    flavor: "gpui",
                    version: env!("CARGO_PKG_VERSION"),
                    source_revision: option_env!("CAP_BUILD_REVISION"),
                    debug_build: cfg!(debug_assertions),
                    source_dirty: option_env!("CAP_BUILD_DIRTY").map(|value| value == "true"),
                },
                move |bytes| {
                    use std::io::Write;
                    let _ = diagnostic_writer.clone().write_all(bytes);
                },
            );
            (
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(writer)
                    .with_filter(filter()),
                guard,
            )
        },
    );
    let (file_layer, guard) = match file {
        Some((layer, guard)) => (Some(layer), Some(guard)),
        None => (None, None),
    };

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter()))
        .with(file_layer)
        .init();
    guard
}

fn create_log_appender(
    directory: &std::path::Path,
    prefix: &str,
) -> Option<tracing_appender::rolling::RollingFileAppender> {
    use std::io::Write;

    match tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix(prefix)
        .build(directory)
    {
        Ok(appender) => Some(appender),
        Err(error) => {
            let _ = writeln!(
                std::io::stderr(),
                "Could not open {prefix} in {}: {error}; console logging remains enabled",
                directory.display()
            );
            None
        }
    }
}

/// Stack for every thread that renders, decodes, encodes or runs camera
/// effects. Render and export futures are generic over this crate's closures,
/// so they compile at this crate's dev opt-level and need far more stack than
/// Rust's 2 MiB default: the export estimate overflowed a 2 MiB tokio worker
/// on macOS (2026-10-10). Only address space is reserved; pages are committed
/// as the thread actually uses them.
pub(crate) const MEDIA_THREAD_STACK_SIZE: usize = 16 * 1024 * 1024;

/// gpui_tokio's own runtime keeps tokio's 2 MiB worker stacks; this one
/// matches the Tauri app's runtime on every platform.
fn app_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(MEDIA_THREAD_STACK_SIZE)
        .enable_all()
        .build()
        .expect("Failed to initialize Tokio")
}

fn main() {
    branding::adopt_environment();
    // A copy of Cap started to self-test a hardware H264 encoder runs only
    // that test and exits, before logging, crash capture or single-instance.
    cap_enc_ffmpeg::isolated_self_test::run_child_or_register_host();

    #[cfg(target_os = "linux")]
    if let Some(threads) = cap_utils::linux_runtime::llvmpipe_thread_count() {
        // Mesa counts host CPUs inside containers; apply the process limit before logging starts threads.
        unsafe {
            std::env::set_var("LP_NUM_THREADS", threads.to_string());
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(config) = cap_utils::linux_package::bundled_alsa_config_path() {
        // Logging starts a worker thread, so configure the process environment first.
        unsafe {
            std::env::set_var("ALSA_CONFIG_PATH", config);
        }
    }

    #[cfg(target_os = "linux")]
    let stale_wayland_display = linux_display::stale_wayland_display();
    #[cfg(target_os = "linux")]
    if stale_wayland_display.is_some() {
        // gpui chooses Wayland from this variable; drop it before logging
        // starts threads.
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
        }
    }

    // The AppImage CLI launcher re-enters the AppImage with `--cap-cli`; hand
    // it to the bundled CLI before logging, single-instance or the GUI start.
    #[cfg(target_os = "linux")]
    if let Err(error) = cap_cli_install::appimage::dispatch_cli() {
        eprintln!("{error}");
        std::process::exit(1);
    }

    // A confirmation or alert shown for the running app on a desktop without
    // zenity (`linux_dialog`): not a second Cap, so before logging and the
    // single-instance check.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    if let Some(status) = linux_dialog::run_from_args() {
        std::process::exit(status);
    }

    let migration_notes = branding::migrate_legacy_data();
    startup::begin(init_logging());
    for note in migration_notes {
        tracing::info!("{note}");
    }
    crash_capture::install(&diagnostics::logs_dir());
    #[cfg(target_os = "linux")]
    if let Some(wayland_display) = stale_wayland_display {
        tracing::warn!(
            wayland_display = %wayland_display.to_string_lossy(),
            "WAYLAND_DISPLAY names no running compositor; using the X display"
        );
    }

    single_instance::acquire();
    #[cfg(target_os = "linux")]
    {
        app_sounds::prepare_output();
        cap_editor::set_linux_output(cap_recording::sources::screen_capture::sound_server_output);
    }
    let previous_session = crash_capture::begin_session(&diagnostics::logs_dir());
    encoder_recovery::configure(previous_session.as_ref());

    #[cfg(target_os = "macos")]
    platform::install_appkit_exception_guards();

    let runtime = app_runtime();
    // Before gpui exists: its appearance read is a portal call, and the
    // portals only take an app id before the first one.
    #[cfg(target_os = "linux")]
    runtime.block_on(linux_portal_id::register());
    #[cfg(target_os = "linux")]
    runtime.spawn(linux_hand_off::probe());

    platform::use_antialiased_text();
    let app = gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(gpui::QuitMode::Explicit);
    let runtime_handle = runtime.handle().clone();

    app.run(move |cx: &mut App| {
        gpui_tokio::init_from_handle(cx, runtime_handle);
        gpui_tokio::Tokio::spawn(cx, cap_utils::operation_diagnostics::run_checkpoints()).detach();

        if let Err(error) = Assets.load_fonts(cx) {
            tracing::error!("failed to load embedded fonts: {error:#}");
        }

        // The text-input key map. Every editing chord in the app -- Backspace,
        // the arrows, Cmd-A/C/X/V/Z -- is an action scoped to the `TextInput`
        // key context, which is what stops a focused field's Backspace from
        // reaching the editor's delete-the-selection handler.
        ui::bind_text_input_keys(cx);
        let general_settings = crate::store::GeneralSettings::load();
        crate::i18n::init(general_settings.ui_language.as_deref());
        crate::theme::init(general_settings.theme, cx);
        platform::follow_system_reduce_motion(cx);

        RecordingSession::init(cx);
        crate::updates::start(cx);
        startup::finished();

        cx.on_app_quit(|_| async {
            crash_capture::mark_clean_exit();
        })
        .detach();

        app_windows::init(cx);
        #[cfg(target_os = "linux")]
        linux_session_end::install(cx);
        #[cfg(target_os = "macos")]
        match platform::install_native_quit_handler() {
            Ok(requests) => {
                cx.spawn(async move |cx| {
                    while requests.recv_async().await.is_ok() {
                        cx.update(|cx| menus::quit(menus::QuitSource::NativeTermination, cx));
                    }
                })
                .detach();
            }
            Err(error) => {
                tracing::error!(%error, "Could not install safe native Quit handling");
                menus::quit(menus::QuitSource::NativeQuitHandlerUnavailable, cx);
                return;
            }
        }
        #[cfg(target_os = "linux")]
        cx.background_executor()
            .spawn(async { linux_private_temp::sweep() })
            .detach();
        app_windows::schedule_launch_render_warmup(cx);

        if !std::env::var("CAP_GPUI_NO_MENUS").is_ok_and(|v| v == "1") {
            menus::init(cx);
        }
        #[cfg(target_os = "linux")]
        linux_close_key::init(cx);

        // `CAP_GPUI_AUTO_EDITOR=<path-to-.cap>`: open the editor on that
        // bundle instead of a blank project. `=1` picks the newest studio
        // recording in the library.
        // `CAP_GPUI_AUTO_IMPORT_AUDIO=<file>`: import a sound file as an
        // audio-only project and open it, as the Import picker does.
        if let Ok(target) = std::env::var("CAP_GPUI_AUTO_EDITOR")
            && !target.is_empty()
        {
            match resolve_auto_editor(&target) {
                Some(path) => app_windows::open_editor(path, cx),
                None => tracing::error!(target, "CAP_GPUI_AUTO_EDITOR: no studio .cap to open"),
            }
        } else if let Some(path) = std::env::var_os("CAP_GPUI_AUTO_IMPORT_AUDIO") {
            import::import_audio_from_path(std::path::PathBuf::from(path), cx);
        } else {
            audio_project::open_blank_in_editor(cx);
        }

        cx.activate(true);
    });
    runtime.shutdown_background();
    startup::flush_log();
    // Mesa and EGL exit handlers tear down GL state that renderer worker threads
    // can still be using after a quit, which crashed the process on the way out.
    // Every quit step has already run, so end the process without them.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::fflush(std::ptr::null_mut());
        libc::_exit(0);
    }
}

#[cfg(all(
    test,
    any(target_os = "windows", target_os = "macos", target_os = "linux")
))]
mod runtime_tests {
    #[cfg(target_os = "windows")]
    fn current_stack_size() -> usize {
        let (mut low, mut high) = (0, 0);
        unsafe {
            windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut low, &mut high);
        }
        high.saturating_sub(low)
    }

    #[cfg(target_os = "macos")]
    fn current_stack_size() -> usize {
        unsafe { libc::pthread_get_stacksize_np(libc::pthread_self()) }
    }

    #[cfg(target_os = "linux")]
    fn current_stack_size() -> usize {
        unsafe {
            let mut attr = std::mem::zeroed::<libc::pthread_attr_t>();
            assert_eq!(libc::pthread_getattr_np(libc::pthread_self(), &mut attr), 0);
            let mut address = std::ptr::null_mut();
            let mut size = 0;
            assert_eq!(
                libc::pthread_attr_getstack(&attr, &mut address, &mut size),
                0
            );
            libc::pthread_attr_destroy(&mut attr);
            size
        }
    }

    #[test]
    fn media_workers_and_blocking_tasks_have_large_stacks() {
        let runtime = super::app_runtime();
        runtime.block_on(async {
            let worker_size = tokio::spawn(async { current_stack_size() }).await.unwrap();
            let blocking_size = tokio::task::spawn_blocking(current_stack_size)
                .await
                .unwrap();
            assert!(
                worker_size >= super::MEDIA_THREAD_STACK_SIZE,
                "worker stack: {worker_size}"
            );
            assert!(
                blocking_size >= super::MEDIA_THREAD_STACK_SIZE,
                "blocking stack: {blocking_size}"
            );
        });
        runtime.shutdown_background();
    }
}

#[cfg(test)]
mod logging_tests {
    use super::create_log_appender;
    use std::{io::Write, path::PathBuf};
    use tracing_subscriber::{Layer as _, layer::SubscriberExt as _};

    struct LogDirectory(PathBuf);

    impl LogDirectory {
        fn new() -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let directory = std::env::temp_dir()
                .join(format!("cap-gpui-logging-{}-{nonce}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            Self(directory)
        }
    }

    impl Drop for LogDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_default_filter_drops_zbus_property_cache_warnings_only() {
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct Lines(Arc<Mutex<Vec<u8>>>);
        impl Write for Lines {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let lines = Lines::default();
        let writer = lines.clone();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .with_filter(tracing_subscriber::EnvFilter::new(
                    super::DEFAULT_LOG_FILTER,
                )),
        );
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "zbus::proxy", "Failed to populate properties cache");
            tracing::error!(target: "zbus::proxy", "a zbus error still shows");
            tracing::warn!(target: "zbus::connection", "other zbus warnings still show");
            tracing::info!(target: "Vexil::session", "recording started");
        });
        let logged = String::from_utf8(lines.0.lock().unwrap().clone()).unwrap();
        assert!(
            !logged.contains("Failed to populate properties cache"),
            "{logged}"
        );
        assert!(logged.contains("a zbus error still shows"), "{logged}");
        assert!(
            logged.contains("other zbus warnings still show"),
            "{logged}"
        );
        assert!(logged.contains("recording started"), "{logged}");
    }

    #[test]
    fn healthy_log_destination_preserves_existing_records() {
        let directory = LogDirectory::new();
        let destination = directory.0.join("nested");
        for record in ["first\n", "second\n"] {
            let mut appender = create_log_appender(&destination, "cap.log").unwrap();
            appender.write_all(record.as_bytes()).unwrap();
            appender.flush().unwrap();
        }
        let records: String = std::fs::read_dir(destination)
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(records.contains("first\n"));
        assert!(records.contains("second\n"));
    }

    #[test]
    fn unavailable_log_directory_disables_only_file_logging() {
        let directory = LogDirectory::new();
        let destination = directory.0.join("blocked");
        std::fs::write(&destination, "existing file").unwrap();
        assert!(create_log_appender(&destination, "cap.log").is_none());
        assert_eq!(
            std::fs::read_to_string(destination).unwrap(),
            "existing file"
        );
    }

    #[test]
    fn unavailable_daily_log_file_disables_only_file_logging() {
        let directory = LogDirectory::new();
        let today = chrono::Utc::now().date_naive();
        for days in [-1, 0, 1] {
            let date = today + chrono::Duration::days(days);
            std::fs::create_dir(directory.0.join(format!("cap.log.{date}"))).unwrap();
        }
        assert!(create_log_appender(&directory.0, "cap.log").is_none());
        assert!(create_log_appender(&directory.0, "other.log").is_some());
    }
}
