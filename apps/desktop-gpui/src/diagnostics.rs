use std::path::PathBuf;

/// The rolling log file's prefix. Deliberately *not* the Tauri app's
/// `cap-desktop.log`: both apps write into the same directory on macOS, and a
/// shared prefix would interleave two processes' lines into one file and make
/// either app's "newest log" lookup pick up the other's.
pub const LOG_FILE_PREFIX: &str = "vexil.log";

/// Where the rolling file log lives.
///
/// macOS uses `~/Library/Logs/<identifier>` and every other platform uses
/// `<local data>/<identifier>/logs`.
pub fn logs_dir() -> PathBuf {
    if let Ok(directory) = std::env::var("CAP_GPUI_LOG_DIR")
        && !directory.trim().is_empty()
    {
        return PathBuf::from(directory);
    }
    if let Some(profile) = cap_cli_install::app_data_override() {
        return profile.join("logs");
    }
    #[cfg(target_os = "macos")]
    {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Library/Logs")
            .join(crate::branding::IDENTIFIER)
    }
    #[cfg(not(target_os = "macos"))]
    {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::branding::IDENTIFIER)
            .join("logs")
    }
}
