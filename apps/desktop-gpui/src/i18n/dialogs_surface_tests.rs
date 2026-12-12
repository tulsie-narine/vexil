use super::*;

pub(super) fn is_dialogs_surface_key(key: &str) -> bool {
    ["dialog.", "import.", "permission.", "transcription."]
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

const FORMATTED: &[&str] = &[
    "dialog.open_recording_failed",
    "dialog.delete_recording.close_failed",
    "dialog.delete_recording.failed",
    "dialog.delete_recording.in_use",
    "dialog.clipboard.copy_file",
    "dialog.clipboard.copy_image",
    "dialog.clipboard.unavailable_error",
    "dialog.file.failed",
    "import.audio_failed",
    "import.blank_failed",
    "import.video_failed",
    "import.progress.converting",
    "import.progress.loading_percent",
    "transcription.download.failed",
    "transcription.download.file_progress",
    "transcription.download.no_space",
    "transcription.download.progress",
    "dialog.quit.canceled",
    "dialog.startup.failed",
];

#[test]
fn dialog_surfaces_match_the_literals_they_replaced() {
    let pairs: &[(&str, &str)] = &[
        (
            tr::dialog::delete_recording::already_deleting(),
            "This recording is already being deleted.",
        ),
        (
            tr::dialog::delete_recording::editor_changed(),
            "The editor changed while deletion was being confirmed. The recording was not deleted.",
        ),
        (
            tr::dialog::delete_recording::editor_closed(),
            "The editor has already closed. The recording was not deleted.",
        ),
        (
            tr::dialog::delete_recording::failed_title(),
            "Could not delete recording",
        ),
        (
            tr::dialog::delete_recording::finishing_body(),
            "Vexil is waiting for recording cleanup to finish before completing this deletion.",
        ),
        (
            tr::dialog::delete_recording::finishing_title(),
            "Deletion is still finishing",
        ),
        (
            tr::dialog::delete_recording::open_in_editor(),
            "This recording is open in the editor. Close the editor and try again.",
        ),
        (
            tr::dialog::delete_recording::outside_library(),
            "This recording is outside the recordings library. Its files were not changed.",
        ),
        (
            tr::dialog::delete_recording::recording_active(),
            "Finish or cancel the recording before deleting this project.",
        ),
        (
            tr::dialog::delete_recording::retained_title(),
            "Recording retained",
        ),
        (
            tr::dialog::clipboard::copy_file_failed(),
            "Failed to copy file to clipboard",
        ),
        (
            tr::dialog::clipboard::copy_image_failed(),
            "Failed to copy image to clipboard",
        ),
        (
            tr::dialog::clipboard::not_a_file(),
            "Only files can be copied to the clipboard",
        ),
        (
            tr::dialog::clipboard::unavailable(),
            "Clipboard unavailable",
        ),
        (tr::dialog::file::audio_filter(), "Audio"),
        (
            tr::dialog::file::busy(),
            "A file dialog is already open. Finish or cancel it before trying again.",
        ),
        (tr::dialog::file::export_filter(), "Export"),
        (tr::dialog::file::images_filter(), "Images"),
        (
            tr::dialog::file::unavailable_title(),
            "File dialog unavailable",
        ),
        (
            tr::dialog::file::unconfirmed(),
            "Vexil could not confirm that the file dialog closed. Close any remaining file dialog and restart Vexil before trying again.",
        ),
        (
            tr::dialog::saving::in_background(),
            "Your recording is still saving and will appear in your library when it is done. You can start a new recording now.",
        ),
        (tr::import::error_title(), "Import error"),
        (tr::import::blank_name(), "Untitled"),
        (tr::import::unsupported(), "Unsupported media file."),
        (tr::import::filter::media(), "Media files"),
        (tr::import::filter::video(), "Video files"),
        (tr::import::filter::audio(), "Audio files"),
        (tr::import::progress::analyzing(), "Analyzing video file..."),
        (tr::import::progress::complete(), "Import complete!"),
        (
            tr::import::progress::metadata(),
            "Creating project metadata...",
        ),
        (tr::import::progress::starting(), "Starting conversion..."),
        (tr::permission::name::accessibility(), "Accessibility"),
        (tr::permission::name::camera(), "Camera"),
        (tr::permission::name::microphone(), "Microphone"),
        (tr::permission::name::screen_recording(), "Screen Recording"),
        (tr::permission::name::input_monitoring(), "Input Monitoring"),
        (tr::transcription::download::complete(), "Download complete"),
        (
            tr::transcription::download::try_other(),
            "Try another model",
        ),
        (
            tr::transcription::download::preparing(),
            "Preparing model download",
        ),
        (
            tr::transcription::error::intel_mac(),
            "Parakeet models are not available on Intel Macs. Use a Whisper model instead",
        ),
        (
            tr::transcription::error::model_load(),
            "Failed to load the caption model. Try downloading it again",
        ),
        (
            tr::transcription::error::model_missing(),
            "Caption model not found. Please download it first",
        ),
        (
            tr::transcription::error::no_audio(),
            "No audio found in the video file",
        ),
        (
            tr::transcription::error::unsupported_language(),
            "This model doesn't support the selected language. Choose another model or change the language.",
        ),
        (tr::dialog::quit::still_open(), "Vexil is still open"),
        (tr::dialog::startup::failed_title(), "Vexil couldn't start"),
        (tr::dialog::startup::quit_and_reopen(), "Quit and reopen"),
        (
            tr::dialog::startup::unresponsive(),
            "Vexil is already running but isn't responding. Quit that copy and open Vexil again?",
        ),
        (
            tr::dialog::startup::unresponsive_title(),
            "Vexil isn't responding",
        ),
        (
            tr::dialog::quit::files_kept(),
            "Everything recorded so far stays in the recording's folder.",
        ),
        (tr::dialog::quit::keep_open(), "Keep Vexil open"),
        (tr::import::progress::loading(), "Loading…"),
        (tr::dialog::quit::quit_anyway(), "Quit anyway"),
        (
            tr::dialog::quit::pending(),
            "Quit canceled because recording shutdown is still pending. Vexil will stay open. Use Stop once available, then try Quit again.",
        ),
        (
            tr::dialog::quit::unconfirmed(),
            "Quit canceled because recording shutdown could not be confirmed. Vexil will stay open. Use Stop, then try Quit again.",
        ),
    ];
    for (translated, literal) in pairs {
        assert_eq!(translated, literal);
    }

    let plain_keys = KEYS
        .iter()
        .filter(|key| is_dialogs_surface_key(key))
        .count()
        - FORMATTED.len();
    assert_eq!(
        pairs.len(),
        plain_keys,
        "every plain key has a literal above"
    );
    for key in FORMATTED {
        assert!(KEYS.contains(key), "{key}");
    }
}

#[test]
fn assembled_dialog_messages_match_the_code_they_replaced() {
    let message = "Invalid data found when processing input";
    for (media, formatted) in [
        ("video", tr::import::video_failed(message)),
        ("audio", tr::import::audio_failed(message)),
    ] {
        assert_eq!(formatted, format!("Failed to import {media}: {message}"));
    }
    assert_eq!(
        tr::import::blank_failed(message),
        format!("Failed to create a project: {message}")
    );
    for permission in crate::permissions::OSPermission::ALL {
        assert_eq!(permission.display_name(), permission.label());
    }
}

#[test]
fn dialog_messages_format_like_the_code_they_replaced() {
    let error = "permission denied (os error 13)";
    let pairs: Vec<(String, String)> = vec![
        (
            tr::dialog::open_recording_failed(error),
            format!("Opening this recording failed: {error}"),
        ),
        (
            tr::dialog::delete_recording::close_failed(error),
            format!("Could not close the editor: {error}"),
        ),
        (
            tr::dialog::delete_recording::failed(error),
            format!("Recording deletion failed: {error}"),
        ),
        (
            tr::dialog::delete_recording::in_use(error),
            format!(
                "This recording is still in use. Finish or cancel its upload and try again: {error}"
            ),
        ),
        (
            tr::dialog::clipboard::copy_file(error),
            format!("Could not copy the file to the clipboard: {error}"),
        ),
        (
            tr::dialog::clipboard::copy_image(error),
            format!("Could not copy the image to the clipboard: {error}"),
        ),
        (
            tr::dialog::clipboard::unavailable_error(error),
            format!("Clipboard unavailable: {error}"),
        ),
        (
            tr::dialog::file::failed(error),
            format!("The file dialog could not complete: {error}"),
        ),
        (
            tr::transcription::download::failed(error),
            format!("Download failed: {error}"),
        ),
    ];
    for (translated, literal) in &pairs {
        assert_eq!(translated, literal);
    }

    for progress in [0.0_f64, 0.426, 99.6, 100.0] {
        assert_eq!(
            tr::transcription::download::progress(format!("{progress:.0}")),
            format!("Downloading model: {progress:.0}%")
        );
        let filename = "ggml-small.bin";
        assert_eq!(
            tr::transcription::download::file_progress(filename, format!("{progress:.0}")),
            format!("Downloading {filename}: {progress:.0}%")
        );
    }
    for size in ["420 MB", "1.3 GB"] {
        assert_eq!(
            tr::transcription::download::no_space(size),
            format!("Not enough free space. Free up {size} and try again")
        );
    }
    for progress in [0.0_f64, 0.5, 0.999, 1.0] {
        assert_eq!(
            tr::import::progress::converting((progress * 100.0) as u32),
            format!("Converting video... {}%", (progress * 100.0) as u32)
        );
    }
}

#[test]
fn update_and_quit_messages_format_like_the_code_they_replaced() {
    let error = "connection reset by peer";
    let pairs: Vec<(String, String)> = vec![
        (
            tr::dialog::quit::canceled(error),
            format!(
                "Quit canceled: {error}. Vexil will stay open so you can finish or recover the recording."
            ),
        ),
        (
            tr::dialog::startup::failed(error, "C:\\logs"),
            format!("{error}\n\nDetails were saved in C:\\logs."),
        ),
    ];
    for (translated, literal) in pairs {
        assert_eq!(translated, literal);
    }
}
