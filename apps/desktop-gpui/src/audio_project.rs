use cap_export::audio_project::{
    AudioProjectError, AudioProjectSources, create_audio_only_project, create_blank_project,
};
use gpui::App;

use crate::{app_windows, i18n::tr, platform};

/// A failure to show as it is: both lines are already in the person's
/// language, and whatever explains it went to the log.
pub struct Shown {
    pub title: &'static str,
    pub message: &'static str,
}

impl Shown {
    fn show(&self) {
        platform::alert_dialog(self.title, self.message);
    }
}

enum OpenFailure {
    Shown(Shown),
    Other(String),
}

impl From<String> for OpenFailure {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

/// Builds an audio-only project from `sources` in the recordings folder and
/// opens it in the editor. The work runs off the UI thread; a failure is
/// reported in a dialog.
pub fn open_audio_in_editor(sources: AudioProjectSources, pretty_name: String, cx: &mut App) {
    open_prepared_audio_in_editor(move || Ok((sources, ())), pretty_name, cx);
}

/// [`open_audio_in_editor`] for sources that take work to produce, such as a
/// note recorded in several pieces. `prepare` runs off the UI thread, and
/// what it returns beside the sources (a scratch folder, say) is dropped once
/// the project has its own copies.
pub fn open_prepared_audio_in_editor<Keep: Send + 'static>(
    prepare: impl FnOnce() -> Result<(AudioProjectSources, Keep), Shown> + Send + 'static,
    pretty_name: String,
    cx: &mut App,
) {
    let created = cx.background_executor().spawn(async move {
        let (sources, _keep) = prepare().map_err(OpenFailure::Shown)?;
        let recordings_dir = crate::recording::recordings_dir();
        std::fs::create_dir_all(&recordings_dir).map_err(|error| error.to_string())?;
        let folder = sanitize_filename::sanitize(&pretty_name);
        // A free name is only a hint: another import can claim it first, and
        // creation then refuses it, so pick again.
        let mut attempts = 0;
        loop {
            let name = cap_utils::ensure_unique_filename(
                &crate::branding::project_file_name(&folder),
                &recordings_dir,
            )?;
            let project_path = recordings_dir.join(name);
            match create_audio_only_project(&project_path, &pretty_name, &sources) {
                Ok(_) => break Ok(project_path),
                Err(AudioProjectError::Exists(_)) if attempts < 8 => attempts += 1,
                Err(error) => break Err(OpenFailure::Other(error.to_string())),
            }
        }
    });
    cx.spawn(async move |cx| match created.await {
        Ok(project_path) => {
            tracing::info!(path = %project_path.display(), "created audio-only project");
            cx.update(|cx| {
                app_windows::open_editor(project_path, cx);
            });
        }
        Err(OpenFailure::Shown(shown)) => shown.show(),
        Err(OpenFailure::Other(error)) => {
            tracing::error!(error, "could not create an audio-only project");
            crate::import::show_error_dialog(tr::import::audio_failed(&error));
        }
    })
    .detach();
}

pub fn open_blank_in_editor(cx: &mut App) {
    let pretty_name = tr::import::blank_name().to_string();
    let created = cx.background_executor().spawn(async move {
        let recordings_dir = crate::recording::recordings_dir();
        std::fs::create_dir_all(&recordings_dir).map_err(|error| error.to_string())?;
        let folder = sanitize_filename::sanitize(&pretty_name);
        let mut attempts = 0;
        loop {
            let name = cap_utils::ensure_unique_filename(
                &crate::branding::project_file_name(&folder),
                &recordings_dir,
            )?;
            let project_path = recordings_dir.join(name);
            match create_blank_project(&project_path, &pretty_name) {
                Ok(_) => {
                    crate::library::mark_fresh_blank(&project_path);
                    break Ok(project_path);
                }
                Err(AudioProjectError::Exists(_)) if attempts < 8 => attempts += 1,
                Err(error) => break Err(error.to_string()),
            }
        }
    });
    cx.spawn(async move |cx| match created.await {
        Ok(project_path) => {
            tracing::info!(path = %project_path.display(), "created a blank project");
            cx.update(|cx| {
                app_windows::open_editor(project_path, cx);
            });
        }
        Err(error) => {
            tracing::error!(error, "could not create a blank project");
            crate::import::show_error_dialog(tr::import::blank_failed(&error));
        }
    })
    .detach();
}
