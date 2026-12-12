//! Recording and upload errors stay English where they are made: they are
//! logged, matched to classify failures and saved with the upload state.
//! `localize` translates the ones Cap writes itself where they are shown.
//! Text it does not know, such as an engine error, passes through unchanged.

use super::tr;
use crate::permissions::OSPermission;

#[cfg(test)]
pub(super) const KEY_PREFIX: &str = "message.";

const EXACT: &[(&str, fn() -> &'static str)] = &[
    (
        "Stop task failed.",
        tr::message::recording::stop_task_failed_plain,
    ),
    (
        "Recording finalization ended without a result. Your files were retained.",
        tr::message::recording::finalization_no_result,
    ),
    ("offline", tr::message::upload::offline),
    // Linux only: the Wayland area check and the package updater.
    (
        "Select the same display in the screen-sharing dialog as the recording area",
        tr::message::linux::area_display_mismatch,
    ),
    (
        "Linux system audio could not reach the output monitor",
        tr::message::linux::system_audio_unreachable,
    ),
    (
        "Update Vexil through your Arch package manager or install the latest Arch package from github.com/tulsie-narine/vexil/releases.",
        tr::message::linux::update_arch,
    ),
    (
        "Launch the original Vexil AppImage to use automatic updates. An extracted AppImage cannot update itself.",
        tr::message::linux::update_extracted_appimage,
    ),
    (
        "Update Vexil through your RPM package manager or install the latest RPM from github.com/tulsie-narine/vexil/releases.",
        tr::message::linux::update_rpm,
    ),
    (
        "Automatic updates are unavailable for this Vexil installation. Update it through your package manager or github.com/tulsie-narine/vexil/releases.",
        tr::message::linux::update_unknown_install,
    ),
];

/// `prefix{inner}suffix`. `nested` translates the inner part too, for an
/// inner part that is itself one of these messages.
struct Wrapped {
    prefix: &'static str,
    suffix: &'static str,
    nested: bool,
    translate: fn(String) -> String,
}

const WRAPPED: &[Wrapped] = &[
    Wrapped {
        prefix: "",
        suffix: ". Use Stop if recording cannot continue safely.",
        nested: true,
        translate: |error| tr::message::recording::then_use_stop_if_unsafe(error),
    },
    Wrapped {
        prefix: "Low storage. Your recording files are preserved at ",
        suffix: ". Free up space, then recover the recording in Vexil.",
        nested: false,
        translate: |path| tr::message::recording::low_storage_preserved(path),
    },
    Wrapped {
        prefix: "Bundled CLI binary not found at ",
        suffix: "",
        nested: false,
        translate: |path| tr::message::cli::binary_missing(path),
    },
    Wrapped {
        prefix: "Linux system audio capture needs `pactl` to discover monitor sources, but it was not found on PATH. Install it with `apt install pulseaudio-utils`, `dnf install pulseaudio-utils`, or `pacman -S libpulse`, then try again. Available input devices: ",
        suffix: ".",
        nested: false,
        translate: |devices| tr::message::linux::pactl_missing(devices),
    },
];

/// Wrappers nest only a few deep; the bound keeps hostile text cheap.
const MAX_DEPTH: u8 = 4;

/// Linux capture errors that reach the person as the last link of an engine
/// error chain (`studio recording actor: ...: <cause>`). Only these causes
/// make the links before them translatable; the rest of a chain passes
/// through as before.
const LINUX_CAUSES: &[&str] = &[
    "Select the same display in the screen-sharing dialog as the recording area",
    "Linux system audio capture needs `pactl` to discover monitor sources, ",
];

/// Linux capture errors whose engine text is written for the CLI (it names
/// `--mic`). In the app the whole chain gives way to a message for a desktop
/// user, in every language; the session log keeps the engine text.
const LINUX_REPLACED: &[(&str, fn() -> &'static str)] = &[(
    "No PulseAudio/PipeWire monitor input was found for Linux system audio. ",
    tr::message::linux::no_system_audio_source,
)];

fn replaced_linux_cause(message: &str) -> Option<String> {
    std::iter::once(message)
        .chain(
            message
                .match_indices(": ")
                .map(|(at, _)| &message[at + 2..]),
        )
        .find_map(|cause| {
            let (cause, cleanup) = split_instant_cleanup(cause);
            LINUX_REPLACED
                .iter()
                .find(|(english, _)| cause.starts_with(english))
                .map(|(_, shown)| format!("{}{cleanup}", shown()))
        })
}

/// Instant startup appends how its capture cleanup ended
/// (`instant_recording.rs`). A cleanup that joined tells the person nothing;
/// any other outcome stays as the engine wrote it.
const INSTANT_CLEANUP: &str = "; capture cleanup: ";

fn split_instant_cleanup(text: &str) -> (&str, &str) {
    match text.rfind(INSTANT_CLEANUP) {
        Some(at) if &text[at + INSTANT_CLEANUP.len()..] == "Joined" => (&text[..at], ""),
        Some(at) => text.split_at(at),
        None => (text, ""),
    }
}

fn localize_linux_chain(message: &str, depth: u8) -> Option<String> {
    let start = std::iter::once(0)
        .chain(message.match_indices(": ").map(|(at, _)| at + 2))
        .find(|&start| {
            LINUX_CAUSES
                .iter()
                .any(|known| message[start..].starts_with(known))
        })?;
    let (cause, cleanup) = split_instant_cleanup(&message[start..]);
    let shown_cause = localize_at(cause, depth + 1);
    if shown_cause == cause {
        return None;
    }
    if start == 0 {
        return Some(format!("{shown_cause}{cleanup}"));
    }
    let links: Vec<String> = message[..start - 2]
        .split(": ")
        .map(|link| localize_at(link, depth + 1))
        .collect();
    Some(format!("{}: {shown_cause}{cleanup}", links.join(": ")))
}

/// A translated cause that already ends its sentence, placed before a wrapper
/// that adds the same full stop ("{error}. Use ..."), keeps only one of the
/// two. Untranslated (English) text passes through exactly as written.
fn without_doubled_stop(inner: &str, shown: String) -> String {
    let Some(stop) = inner
        .chars()
        .last()
        .filter(|c| matches!(c, '.' | '。' | '।'))
    else {
        return shown;
    };
    let Some(end) = shown.find(inner).map(|at| at + inner.len()) else {
        return shown;
    };
    if shown[end..].starts_with(stop) {
        format!("{}{}", &shown[..end], &shown[end + stop.len_utf8()..])
    } else {
        shown
    }
}

pub fn localize(message: &str) -> String {
    localize_at(message, 0)
}

fn localize_at(message: &str, depth: u8) -> String {
    if let Some((_, translate)) = EXACT.iter().find(|(english, _)| *english == message) {
        return translate().to_string();
    }
    if let Some(permission) = OSPermission::ALL
        .iter()
        .find(|permission| permission.unavailable_message() == message)
    {
        return tr::message::permission::unavailable(permission.display_name());
    }
    if depth < MAX_DEPTH {
        for wrapped in WRAPPED {
            let Some(inner) = message
                .strip_prefix(wrapped.prefix)
                .and_then(|rest| rest.strip_suffix(wrapped.suffix))
            else {
                continue;
            };
            if inner.is_empty() {
                continue;
            }
            if !wrapped.nested {
                return (wrapped.translate)(inner.to_string());
            }
            let shown = localize_at(inner, depth + 1);
            if shown == inner {
                return (wrapped.translate)(shown);
            }
            return without_doubled_stop(&shown, (wrapped.translate)(shown.clone()));
        }
        if let Some(shown) = localize_linux_chain(message, depth) {
            return shown;
        }
    }
    // After the wrappers, so a warning Cap adds around the engine error
    // (such as retrying Stop) is kept and translated.
    if let Some(shown) = replaced_linux_cause(message) {
        return shown;
    }
    message.to_string()
}

#[cfg(test)]
mod tests;
