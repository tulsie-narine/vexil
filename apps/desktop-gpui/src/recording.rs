//! Recordings on disk: the library root, the bundle name, recovery of an
//! interrupted Instant recording, and the presentation a preparing Studio
//! editor shows. No surface starts a recording.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context as _, anyhow};
use cap_recording::recovery::{PreparingStudioObserver, RecoveryManager};

#[derive(Clone, Copy, Debug)]
pub(crate) struct StudioCameraSnapshot {
    pub blur: crate::store::BlurMode,
    pub shape: crate::store::CameraShape,
    pub placement: Option<cap_recording::camera_placement::RecordingCameraPlacement>,
}

#[derive(Clone, Default)]
struct StudioFinalizationState {
    camera_snapshot: Option<StudioCameraSnapshot>,
    capture_stopped: bool,
    preparing_decided: bool,
    preparing: Option<PreparingStudioObserver>,
    result: Option<Result<(), String>>,
}

#[derive(Clone)]
pub(crate) struct StudioFinalization {
    state: tokio::sync::watch::Receiver<StudioFinalizationState>,
}

impl StudioFinalization {
    pub(crate) fn camera_snapshot(&self) -> Option<StudioCameraSnapshot> {
        self.state.borrow().camera_snapshot
    }

    pub(crate) fn matches_preparing_identity(
        &self,
        identity: &cap_recording::recovery::PreparingStudioIdentity,
    ) -> bool {
        let observer = self.state.borrow().preparing.clone();
        observer.is_some_and(|observer| {
            observer.identity().same_job(identity)
                && matches!(
                    observer.latest(),
                    cap_recording::recovery::PreparingStudioState::Available(_)
                )
        })
    }

    pub(crate) fn is_finalizing(&self) -> bool {
        let state = self.state.borrow();
        state.capture_stopped && state.result.is_none()
    }

    pub(crate) fn allows_preparing_continuation(
        &self,
        identity: &cap_recording::recovery::PreparingStudioIdentity,
    ) -> bool {
        let state = self.state.borrow();
        state.capture_stopped
            && state.result.as_ref().is_none_or(Result::is_ok)
            && identity.publication_succeeded()
            && state
                .preparing
                .as_ref()
                .is_some_and(|observer| observer.identity().same_job(identity))
    }

    pub(crate) async fn wait_for_preparing(&self) -> Option<PreparingStudioObserver> {
        let mut state = self.state.clone();
        loop {
            {
                let current = state.borrow_and_update();
                if current.preparing_decided || current.result.is_some() {
                    return current.preparing.clone();
                }
            }
            if state.changed().await.is_err() {
                return None;
            }
        }
    }

    pub(crate) async fn wait(&self) -> Result<(), String> {
        let mut state = self.state.clone();
        loop {
            if let Some(result) = state.borrow_and_update().result.clone() {
                return result;
            }
            state.changed().await.map_err(|_| {
                "Recording finalization ended without a result. Your files were retained."
                    .to_string()
            })?;
        }
    }
}
fn save_instant_metadata(meta: &cap_project::RecordingMeta) -> anyhow::Result<()> {
    let contents = serde_json::to_vec_pretty(meta)?;
    let complete = matches!(
        meta.inner,
        cap_project::RecordingMetaInner::Instant(
            cap_project::InstantRecordingMeta::Complete { .. }
        )
    );
    write_instant_metadata(
        &meta.project_path,
        |file| file.write_all(&contents),
        || {
            if complete {
                let prior = cap_project::RecordingMeta::load_for_project(&meta.project_path)
                    .map_err(|error| std::io::Error::other(error.to_string()))?;
                if let Some(loss) = crate::instant_integrity::Loss::from_meta(&prior) {
                    return Err(std::io::Error::other(loss.message()));
                }
                crate::instant_integrity::require_uploadable(&meta.project_path.join("content"))
                    .map_err(std::io::Error::other)?;
            }
            Ok(())
        },
    )
}

fn write_instant_metadata(
    project_path: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    before_rename: impl FnOnce() -> std::io::Result<()>,
) -> anyhow::Result<()> {
    let temporary = project_path.join(format!(
        ".recording-meta-{}.tmp",
        crate::store::new_uuid_v4()
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        before_rename()?;
        std::fs::rename(&temporary, project_path.join("recording-meta.json"))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result.context("saving instant recording metadata")
}
pub(crate) fn ensure_finalization_storage(
    project_path: &std::path::Path,
    kind: cap_utils::disk_space::FinalizationKind,
) -> anyhow::Result<()> {
    finalization_storage_verdict(
        project_path,
        cap_utils::disk_space::recording_storage(project_path, kind),
    )
}

fn finalization_storage_verdict(
    project_path: &std::path::Path,
    storage: std::io::Result<cap_utils::disk_space::RecordingStorage>,
) -> anyhow::Result<()> {
    let storage = match storage {
        Ok(storage) => storage,
        // A check that could not run says nothing about the drive. Refusing
        // here left a captured recording unsaved and blocked its recovery the
        // same way, while the save stages its output beside the capture and
        // reports a full drive itself, so only a measured shortage refuses.
        Err(error) => {
            tracing::warn!(
                path = %project_path.display(),
                %error,
                "Could not check storage before saving the recording; saving without the check"
            );
            return Ok(());
        }
    };
    if !storage.can_finalize() {
        tracing::warn!(
            available_bytes = storage.available_bytes,
            recording_bytes = storage.recording_bytes,
            finalization_bytes = storage.finalization_bytes(),
            "Not enough storage to save the recording; keeping its files"
        );
        return Err(anyhow!(
            "Low storage. Your recording files are preserved at {}. Free up space, then recover the recording in Vexil.",
            project_path.display()
        ));
    }
    Ok(())
}

pub fn recover_instant_recording(project_path: &std::path::Path) -> anyhow::Result<PathBuf> {
    use cap_project::{InstantRecordingMeta, RecordingMeta, RecordingMetaInner};

    let mut meta = RecordingMeta::load_for_project(project_path)
        .map_err(|error| anyhow!("loading recording metadata: {error}"))?;
    let failure = crate::instant_integrity::Loss::salvage_reason(&meta);
    if failure.is_none()
        && !matches!(
            meta.inner,
            RecordingMetaInner::Instant(InstantRecordingMeta::InProgress { .. })
        )
    {
        return Err(anyhow!(
            "This instant recording is not waiting to be saved."
        ));
    }
    ensure_finalization_storage(
        project_path,
        cap_utils::disk_space::FinalizationKind::Instant,
    )?;
    let output = project_path.join("content/output.mp4");
    cap_recording::instant_video::ensure_finished(&project_path.join("content"))
        .map_err(anyhow::Error::msg)?;
    if let Some(reason) = failure {
        RecoveryManager::salvage_instant_output(
            &project_path.join("content/display"),
            &project_path.join("content/audio"),
            &output,
            reason,
        )?;
        return Ok(project_path.to_path_buf());
    }
    cap_recording::recovery::RecoveryManager::finalize_instant_output(
        &project_path.join("content/display"),
        &project_path.join("content/audio"),
        &output,
    )?;
    let input = ffmpeg::format::input(&output)?;
    let video = input
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or_else(|| anyhow!("The recovered recording has no video track."))?;
    let fps = f64::from(video.avg_frame_rate());
    if !fps.is_finite() || fps <= 0.0 {
        return Err(anyhow!(
            "The recovered recording has an invalid frame rate."
        ));
    }
    let sample_rate = input
        .streams()
        .best(ffmpeg::media::Type::Audio)
        .map(|audio| {
            ffmpeg::codec::context::Context::from_parameters(audio.parameters())
                .and_then(|context| context.decoder().audio())
                .map(|decoder| decoder.rate())
        })
        .transpose()?;
    cap_recording::instant_video::ensure_finished(&project_path.join("content"))
        .map_err(anyhow::Error::msg)?;
    let recovered = match crate::instant_integrity::Loss::for_recovery(project_path, &meta) {
        Some(loss) => InstantRecordingMeta::Failed {
            error: loss.message().into(),
        },
        None => InstantRecordingMeta::Complete {
            fps: fps.round() as u32,
            sample_rate,
        },
    };
    meta.inner = RecordingMetaInner::Instant(recovered);
    save_instant_metadata(&meta)?;
    write_bundle_thumbnail(project_path, &output);
    Ok(project_path.to_path_buf())
}

static STUDIO_THUMBNAIL_WRITES: Mutex<()> = Mutex::new(());

/// Deleting a recording waits for a Studio stop thumbnail being written, which
/// checks its bundle still exists under the same lock, so the two can neither
/// race nor leave a deleted bundle half recreated.
pub(crate) fn hold_studio_thumbnail_writes() -> Option<std::sync::MutexGuard<'static, ()>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match STUDIO_THUMBNAIL_WRITES.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(std::sync::TryLockError::WouldBlock) => return None,
        }
    }
}
pub(crate) fn studio_thumbnails_pending() -> bool {
    false
}

/// Write `<bundle>/screenshots/display.jpg` -- the file both apps' Recents
/// cards draw. `cap-recording` does not produce it, so without this a project
/// recorded here would show the icon fallback forever, including in the
/// shipping app.
fn write_bundle_thumbnail(project_dir: &std::path::Path, source_video: &std::path::Path) {
    let audio_only = cap_project::RecordingMeta::load_for_project(project_dir)
        .ok()
        .and_then(|meta| {
            meta.studio_meta()
                .map(cap_project::StudioRecordingMeta::is_audio_only)
        })
        .unwrap_or(false);
    if audio_only {
        return;
    }
    let output = crate::library::bundle_thumbnail_path(project_dir);
    match crate::library::create_screenshot(source_video, &output, None) {
        Ok(()) => tracing::info!(path = %output.display(), "wrote recording thumbnail"),
        Err(error) => tracing::warn!(
            source = %source_video.display(),
            "could not write the recording thumbnail: {error}"
        ),
    }
}

pub(crate) fn preparing_presentation(
    project: &cap_project::ProjectConfiguration,
    camera_snapshot: Option<StudioCameraSnapshot>,
    camera_recorded: bool,
    camera_picture: Option<String>,
) -> Result<cap_project::ProjectConfiguration, String> {
    let camera_recorded = camera_recorded || camera_picture.is_some();
    let library = serde_json::from_value(serde_json::Value::Object(crate::store::store_section(
        "animated_gradients",
    )))
    .map_err(|error| format!("Preparing appearance preferences did not parse: {error}"))?;
    let mut config = preparing_presentation_for(
        project,
        if camera_picture.is_some() {
            crate::store::BlurMode::Off
        } else {
            camera_snapshot.map_or_else(current_camera_blur, |snapshot| snapshot.blur)
        },
        &library,
        &crate::presets::PresetsStore::load(),
    )?;
    if crate::store::studio_sound_by_default() {
        config.audio.improve = true;
        config.audio.isolation = crate::store::studio_sound_isolation();
    }
    if let Some(shape) = recorded_camera_shape(camera_recorded, camera_snapshot) {
        apply_preview_shape(&mut config.camera, shape);
    }
    if let Some(placement) = camera_snapshot.and_then(|snapshot| snapshot.placement) {
        placement.apply(&mut config.camera);
    }
    if camera_picture.is_some() {
        config.camera_picture = camera_picture;
    }
    Ok(config)
}

/// Where a Studio recording keeps the picture it was made with, relative to
/// the project. Copied in as the recording starts, so the preparing editor
/// and finalize both find it.
pub(crate) const STUDIO_CAMERA_PICTURE: &str = "content/images/camera-picture.jpg";

pub(crate) fn studio_camera_picture(
    project: &std::path::Path,
    camera_recorded: bool,
) -> Option<String> {
    (!camera_recorded && project.join(STUDIO_CAMERA_PICTURE).is_file())
        .then(|| STUDIO_CAMERA_PICTURE.to_string())
}
fn preparing_presentation_for(
    project: &cap_project::ProjectConfiguration,
    blur: crate::store::BlurMode,
    library: &cap_project::AnimatedGradientLibrary,
    presets: &crate::presets::PresetsStore,
) -> Result<cap_project::ProjectConfiguration, String> {
    if blur != crate::store::BlurMode::Off {
        return Err("Camera blur requires ordinary editor loading".into());
    }
    let preset = presets.apply_default(project);
    if preset.is_none() && library.selected && library.last_used.is_some() {
        return Err("Animated-gradient preferences require ordinary editor loading".into());
    }
    let mut project = preset.unwrap_or_else(|| project.clone());
    // Finalization replaces any saved blur with the live toggle, which is off here.
    project.camera.background_blur = cap_project::BackgroundBlurConfig::default();
    Ok(project)
}
/// The camera preview bubble's current blur mode.
///
/// `handle_recording_finish` reads the *live* preview state
/// (`camera_preview_manager.get_state()`), not a value captured at start, so a
/// toggle made mid-recording is the one that lands in the project. The bubble
/// here persists every cycle to `gpui-state.json`, so reading it back is the
/// same "whatever the toggle says now" semantics.
fn current_camera_blur() -> crate::store::BlurMode {
    crate::store::load()
        .camera_window
        .map(|state| state.background_blur)
        .unwrap_or_default()
}

fn current_camera_shape() -> crate::store::CameraShape {
    crate::store::load()
        .camera_window
        .map(|state| state.shape)
        .unwrap_or_default()
}

/// The bubble's shape for a recording with a camera track. Without a snapshot
/// (the bubble was closed while the camera kept recording) the saved shape is
/// used, the same fallback blur takes.
fn recorded_camera_shape(
    camera_recorded: bool,
    camera_snapshot: Option<StudioCameraSnapshot>,
) -> Option<crate::store::CameraShape> {
    recorded_camera_shape_with(camera_recorded, camera_snapshot, current_camera_shape)
}

fn recorded_camera_shape_with(
    camera_recorded: bool,
    camera_snapshot: Option<StudioCameraSnapshot>,
    saved: impl FnOnce() -> crate::store::CameraShape,
) -> Option<crate::store::CameraShape> {
    camera_recorded.then(|| camera_snapshot.map_or_else(saved, |snapshot| snapshot.shape))
}

/// The Tauri app's `apply_recording_camera_preview_state`: the bubble's shape
/// becomes the recorded camera's shape, so a round preview records round.
fn preview_shape_settings(
    shape: crate::store::CameraShape,
) -> (
    cap_project::CameraShape,
    f32,
    Option<cap_project::CornerStyle>,
) {
    match shape {
        crate::store::CameraShape::Round => (
            cap_project::CameraShape::Square,
            100.0,
            Some(cap_project::CornerStyle::Rounded),
        ),
        crate::store::CameraShape::Square => (cap_project::CameraShape::Square, 25.0, None),
        crate::store::CameraShape::Full => (cap_project::CameraShape::Source, 25.0, None),
    }
}

fn apply_preview_shape(camera: &mut cap_project::Camera, shape: crate::store::CameraShape) {
    let (shape, rounding, rounding_type) = preview_shape_settings(shape);
    camera.shape = shape;
    camera.rounding = rounding;
    if let Some(rounding_type) = rounding_type {
        camera.rounding_type = rounding_type;
    }
}

/// The recordings library root, resolved the way `GeneralSettingsStore::
/// recordings_dir` resolves it so both apps share one library: the custom
/// `recordingsPath` from the Tauri store if it is absolute and creatable,
/// otherwise `<app data>/recordings`. `CAP_GPUI_RECORDINGS_DIR` overrides both
/// (used by the automated end-to-end check so test recordings stay out of the
/// user's library).
pub fn recordings_dir() -> PathBuf {
    if let Some(dir) = cap_cli_install::recordings_override() {
        return dir;
    }

    let custom = crate::store::GeneralSettings::load()
        .recordings_path
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());

    if let Some(path) = custom
        && std::fs::create_dir_all(&path).is_ok()
    {
        return path;
    }

    crate::store::app_data_dir().join("recordings")
}

#[cfg(test)]
mod finalization_storage_tests {
    use super::*;

    #[test]
    fn finalization_storage_check_that_cannot_run_does_not_block_the_save() {
        let directory = tempfile::tempdir().unwrap();
        for kind in [
            cap_utils::disk_space::FinalizationKind::Studio,
            cap_utils::disk_space::FinalizationKind::Instant,
        ] {
            ensure_finalization_storage(&directory.path().join("missing.cap"), kind).unwrap();
        }
        finalization_storage_verdict(
            directory.path(),
            Err(std::io::Error::other(
                "The system cannot find the path specified. (0x80070003)",
            )),
        )
        .unwrap();
    }

    #[test]
    fn finalization_storage_check_still_refuses_a_measured_shortage() {
        use cap_utils::disk_space::{RECORDING_DISK_RESERVE_BYTES, RecordingStorage};
        let directory = tempfile::tempdir().unwrap();
        let recording_bytes = 1024 * 1024 * 1024;
        for finalization_copies in [2, 3] {
            let needed = recording_bytes * finalization_copies + RECORDING_DISK_RESERVE_BYTES / 2;
            let error = finalization_storage_verdict(
                directory.path(),
                Ok(RecordingStorage {
                    available_bytes: needed,
                    recording_bytes,
                    finalization_copies,
                }),
            )
            .unwrap_err();
            assert!(error.to_string().starts_with("Low storage."), "{error}");
            finalization_storage_verdict(
                directory.path(),
                Ok(RecordingStorage {
                    available_bytes: needed + 1,
                    recording_bytes,
                    finalization_copies,
                }),
            )
            .unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn finalization_storage_check_accepts_a_project_past_max_path() {
        let directory = tempfile::tempdir().unwrap();
        let mut project = directory.path().to_path_buf();
        while project.as_os_str().len() < 286 {
            project.push("p".repeat(40));
        }
        project.push("content");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("segment_000.m4s"), [0; 128]).unwrap();
        ensure_finalization_storage(
            project.parent().unwrap(),
            cap_utils::disk_space::FinalizationKind::Studio,
        )
        .unwrap();
    }
}

#[cfg(test)]
mod preparing_presentation_tests {
    use super::*;

    #[test]
    fn supported_preparing_presentation_preserves_every_config_value() {
        let project = cap_project::ProjectConfiguration::default();
        let shown = preparing_presentation_for(
            &project,
            crate::store::BlurMode::Off,
            &cap_project::AnimatedGradientLibrary::default(),
            &crate::presets::PresetsStore::default(),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(shown).unwrap(),
            serde_json::to_value(project).unwrap()
        );
    }

    #[test]
    fn live_blur_and_selected_gradient_decline_without_mutating_stopped_config() {
        let project = cap_project::ProjectConfiguration::default();
        let original = serde_json::to_value(&project).unwrap();
        for blur in [crate::store::BlurMode::Light, crate::store::BlurMode::Heavy] {
            assert!(
                preparing_presentation_for(
                    &project,
                    blur,
                    &cap_project::AnimatedGradientLibrary::default(),
                    &crate::presets::PresetsStore::default(),
                )
                .is_err()
            );
        }
        let library = cap_project::AnimatedGradientLibrary {
            selected: true,
            last_used: Some(cap_project::AnimatedGradientConfig::default()),
            ..Default::default()
        };
        assert!(
            preparing_presentation_for(
                &project,
                crate::store::BlurMode::Off,
                &library,
                &crate::presets::PresetsStore::default(),
            )
            .is_err()
        );
        assert_eq!(serde_json::to_value(project).unwrap(), original);
    }

    #[test]
    fn a_default_preset_saved_with_blur_follows_the_live_blur_toggle() {
        let mut blurred = cap_project::ProjectConfiguration::default();
        blurred.camera.background_blur.mode = cap_project::BackgroundBlurMode::Heavy;
        let presets = crate::presets::PresetsStore {
            presets: vec![crate::presets::PresetEntry {
                name: "Blurred".into(),
                config: crate::presets::preset_config(&blurred),
            }],
            default: Some(0),
        };
        let shown = preparing_presentation_for(
            &cap_project::ProjectConfiguration::default(),
            crate::store::BlurMode::Off,
            &cap_project::AnimatedGradientLibrary::default(),
            &presets,
        )
        .unwrap();
        assert!(!shown.camera.background_blur.is_active());
    }

    #[test]
    fn the_preparing_preview_shows_the_default_preset_instead_of_the_gradient() {
        let project: cap_project::ProjectConfiguration = serde_json::from_value(serde_json::json!({
            "timeline": {
                "segments": [{ "recordingSegment": 1, "start": 0.5, "end": 3.0, "timescale": 1.0 }],
                "zoomSegments": []
            }
        }))
        .unwrap();
        let mut styled = cap_project::ProjectConfiguration::default();
        styled.background.padding = 24.0;
        let presets = crate::presets::PresetsStore {
            presets: vec![crate::presets::PresetEntry {
                name: "Mine".into(),
                config: crate::presets::preset_config(&styled),
            }],
            default: Some(0),
        };
        let library = cap_project::AnimatedGradientLibrary {
            selected: true,
            last_used: Some(cap_project::AnimatedGradientConfig::default()),
            ..Default::default()
        };
        let shown =
            preparing_presentation_for(&project, crate::store::BlurMode::Off, &library, &presets)
                .unwrap();
        assert_eq!(shown.background.padding, 24.0);
        assert_eq!(
            serde_json::to_value(&shown.timeline).unwrap(),
            serde_json::to_value(&project.timeline).unwrap()
        );
    }
}
