//! The recordings library: the folders recordings live in, the newest
//! recordings, recovery, deletion and bundle thumbnails.
//!
//! A recording's sort key is not stored data but the bundle directory's own
//! `created()` (falling back to `modified()`), recomputed on every call
//! (`media_sort_time_millis`, `lib.rs:3955-3972`).
//!
//! Everything in this module runs on the background executor --
//! [`spawn_decode_pool_limited`] is the one function called from the
//! foreground, and all it does is fan jobs out to that executor. Nothing here
//! touches gpui state.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};

use cap_project::{RecordingMeta, RecordingMetaInner, StudioRecordingMeta, StudioRecordingStatus};
use cap_recording::{ProjectEditLock, recovery::RecoveryManager, upload_resume::UploadLock};
use gpui::{App, RenderImage};

use crate::i18n::tr;

/// `RECENT_MEDIA_LIMIT` in `new-main/index.tsx:129`.
pub const RECENT_MEDIA_LIMIT: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Studio,
    Instant,
}

/// One of the newest recordings: its mode and its `.cap` bundle.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentItem {
    pub kind: MediaKind,
    pub bundle: PathBuf,
}

/// `media_sort_time_millis` (`lib.rs:3966-3972`): the filesystem `created()`
/// time of the path, falling back to `modified()`, then to the epoch.
fn media_sort_time_millis(path: &Path) -> f64 {
    path.metadata()
        .map_or(0.0, |metadata| metadata_sort_time_millis(&metadata))
}

fn metadata_sort_time_millis(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .created()
        .or_else(|_| metadata.modified())
        .unwrap_or(UNIX_EPOCH)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.0
}

/// `recordings_locations::known_recordings_dirs`: the active recordings
/// directory first, then the default location, then any previously used custom
/// folders -- so switching the storage folder never hides existing recordings.
/// Deduplicated by canonical path; directories that do not exist are skipped.
///
/// `CAP_GPUI_RECORDINGS_DIR` collapses the whole list to that one directory.
/// The override exists so a verification run stays out of the user's library,
/// and a scan that still walked the real one would defeat it.
pub fn known_recordings_dirs() -> Vec<PathBuf> {
    if let Some(dir) = cap_cli_install::recordings_override() {
        return dedupe_existing_dirs(vec![dir]);
    }

    let mut dirs = vec![
        crate::recording::recordings_dir(),
        crate::store::app_data_dir().join("recordings"),
    ];
    dirs.extend(
        crate::store::GeneralSettings::load()
            .previous_recordings_paths
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute()),
    );
    dedupe_existing_dirs(dirs)
}

fn dedupe_existing_dirs(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }
        // Canonicalize so one folder reached by two spellings is scanned once;
        // otherwise every recording in it would be listed twice.
        let key = dir.canonicalize().unwrap_or_else(|_| dir.clone());
        if seen.insert(key) {
            out.push(dir);
        }
    }
    out
}

/// Every subdirectory of every recordings folder whose `recording-meta.json`
/// parses, newest first; a directory whose meta is missing or corrupt is
/// skipped without a word.
fn scanned_recordings_in(dirs: &[PathBuf]) -> impl Iterator<Item = (PathBuf, RecordingMeta)> {
    let mut paths = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() || is_fresh_blank(&path) {
                continue;
            }
            let sort_time_millis = media_sort_time_millis(&path);
            paths.push((path, sort_time_millis));
        }
    }
    paths.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    paths.into_iter().filter_map(|(path, _)| {
        let meta = RecordingMeta::load_for_project(&path).ok()?;
        Some((path, meta))
    })
}

/// The newest recordings, newest first, capped at [`RECENT_MEDIA_LIMIT`].
pub fn recent_media_in(dirs: &[PathBuf]) -> Vec<RecentItem> {
    scanned_recordings_in(dirs)
        .take(RECENT_MEDIA_LIMIT)
        .map(|(bundle, meta)| RecentItem {
            kind: match meta.inner {
                RecordingMetaInner::Studio(_) => MediaKind::Studio,
                RecordingMetaInner::Instant(_) => MediaKind::Instant,
            },
            bundle,
        })
        .collect()
}

pub fn recent_media() -> Vec<RecentItem> {
    recent_media_in(&known_recordings_dirs())
}

fn recover_incomplete_recording_in(
    dirs: &[PathBuf],
    project_path: &Path,
) -> Result<PathBuf, String> {
    if project_path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
        || !dirs.iter().any(|dir| project_path.starts_with(dir))
    {
        return Err("Path is not inside a recordings directory".to_string());
    }

    let canonical_path = project_path
        .canonicalize()
        .map_err(|error| format!("Failed to resolve recording path: {error}"))?;
    if !dirs.iter().any(|dir| {
        dir.canonicalize()
            .is_ok_and(|canonical_dir| canonical_path.starts_with(canonical_dir))
    }) {
        return Err("Path is not inside a recordings directory".to_string());
    }

    if cap_recording::recovery::is_recording_elsewhere(&canonical_path) {
        return Err(tr::main::recovery::error::still_recording().to_string());
    }
    let meta = RecordingMeta::load_for_project(&canonical_path)
        .map_err(|error| format!("Failed to load recording metadata: {error}"))?;
    if matches!(meta.inner, RecordingMetaInner::Instant(_)) {
        cap_recording::recovery::validate_recovery_paths(project_path)
            .map_err(|error| recovery_failure_message(&error, project_path))?;
        let _upload_lock = UploadLock::acquire(&canonical_path).map_err(|error| {
            format!("Could not lock the instant recording for recovery: {error}")
        })?;
        return crate::recording::recover_instant_recording(&canonical_path)
            .map_err(|error| format!("Could not save the instant recording: {error:#}"));
    }
    let Some(studio) = meta.studio_meta() else {
        return Err("Only incomplete studio recordings can be recovered".to_string());
    };
    if matches!(studio.status(), StudioRecordingStatus::Complete) {
        return Ok(canonical_path);
    }

    let incomplete = RecoveryManager::inspect_recording(project_path).ok_or_else(|| {
        tr::main::recovery::error::nothing_saved(canonical_path.display()).to_string()
    })?;
    crate::recording::ensure_finalization_storage(
        &canonical_path,
        cap_utils::disk_space::FinalizationKind::Studio,
    )
    .map_err(|error| {
        tr::main::recovery::error::storage(format!("{error:#}"), canonical_path.display())
            .to_string()
    })?;
    let recovered = RecoveryManager::salvage(&incomplete)
        .map_err(|error| recovery_failure_message(&error, &canonical_path))?;
    let display = match &recovered.meta {
        StudioRecordingMeta::SingleSegment { segment } => {
            segment.display.path.to_path(&recovered.project_path)
        }
        StudioRecordingMeta::MultipleSegments { inner } => inner
            .segments
            .first()
            .map(|segment| segment.display.path.to_path(&recovered.project_path))
            .ok_or_else(|| "Recovered recording has no display segments".to_string())?,
    };
    if let Err(error) = create_screenshot(
        &display,
        &bundle_thumbnail_path(&recovered.project_path),
        None,
    ) {
        tracing::warn!(path = %recovered.project_path.display(), %error, "failed to create recovered recording thumbnail");
    }

    Ok(recovered.project_path)
}

fn recovery_failure_message(
    error: &cap_recording::recovery::RecoveryError,
    project_path: &Path,
) -> String {
    use cap_recording::recovery::RecoveryError;
    let path = project_path.display();
    match error {
        RecoveryError::NoRecoverableSegments => {
            tr::main::recovery::error::nothing_saved(path).to_string()
        }
        error if is_storage_full(error) => {
            tr::main::recovery::error::storage(error.to_string(), path).to_string()
        }
        error => tr::main::recovery::error::rebuild_failed(error.to_string(), path).to_string(),
    }
}

/// A full disk can surface as the recovery's own IO error or inside the FFmpeg
/// remux that rebuilds a track, so the remux error's chain is checked too.
fn is_storage_full(error: &cap_recording::recovery::RecoveryError) -> bool {
    use cap_recording::recovery::RecoveryError;
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(match error {
        RecoveryError::VideoConcat(remux)
        | RecoveryError::AudioConcat(remux)
        | RecoveryError::MediaMerge(remux) => remux,
        error => error,
    });
    while let Some(error) = current {
        if error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
            || error.to_string().contains("No space left on device")
        {
            return true;
        }
        current = error.source();
    }
    false
}

/// Recovers a studio recording that a crash, a force quit or a failed stop left
/// unfinished, so the editor can open it. Returns whether it recovered
/// anything. Complete recordings, the recording being captured right now and
/// bundles outside the library are left alone, and so is a recording that
/// still needs its remux but `opens_as_is` (the editor reads its fragments
/// directly, as it always has) and holds no footage that direct read skips.
pub fn recover_interrupted_for_editing(
    project_path: &Path,
    active_recording: Option<&Path>,
    opens_as_is: impl FnOnce(&Path) -> bool,
) -> Result<bool, String> {
    recover_interrupted_for_editing_in(
        &known_recordings_dirs(),
        project_path,
        active_recording,
        opens_as_is,
    )
}

fn recover_interrupted_for_editing_in(
    dirs: &[PathBuf],
    project_path: &Path,
    active_recording: Option<&Path>,
    opens_as_is: impl FnOnce(&Path) -> bool,
) -> Result<bool, String> {
    let active = active_recording.is_some_and(|active| {
        active == project_path || active.canonicalize().ok() == project_path.canonicalize().ok()
    });
    let library_path = project_path.canonicalize().ok().and_then(|canonical| {
        dirs.iter().find_map(|dir| {
            let relative = canonical.strip_prefix(dir.canonicalize().ok()?).ok()?;
            Some(dir.join(relative))
        })
    });
    let Some(library_path) = library_path.filter(|_| !active) else {
        return Ok(false);
    };
    // A recovery an earlier run left part way (or an older build stranded)
    // is put back first, so everything below sees the original layout.
    RecoveryManager::restore_interrupted_recovery(project_path)
        .map_err(|error| recovery_failure_message(&error, project_path))?;
    let Ok(meta) = RecordingMeta::load_for_project(project_path) else {
        return Ok(false);
    };
    let Some(studio) = meta.studio_meta() else {
        return Ok(false);
    };
    if !matches!(studio.status(), StudioRecordingStatus::Complete)
        && cap_recording::recovery::is_recording_elsewhere(project_path)
    {
        return Err(tr::main::recovery::error::still_recording().to_string());
    }
    let interrupted = match studio.status() {
        StudioRecordingStatus::Complete => false,
        // The editor reads only the top-level fragments, so footage from a
        // restarted muxer or a pending fragment needs recovery to join it.
        StudioRecordingStatus::NeedsRemux => {
            (studio.is_audio_only()
                && RecoveryManager::audio_only_needs_recovery(project_path, &meta))
                || RecoveryManager::has_media_beyond_direct_read(project_path, studio)
                || !opens_as_is(project_path)
        }
        StudioRecordingStatus::Failed { .. } | StudioRecordingStatus::InProgress => true,
    };
    if !interrupted {
        return Ok(false);
    }
    #[cfg(windows)]
    if cap_recording::recovery::finishing::contains(project_path) {
        return Err(tr::dialog::saving::in_background().to_string());
    }
    if RecoveryManager::inspect_recording(project_path).is_none() {
        let has_segments = match studio {
            StudioRecordingMeta::MultipleSegments { inner } => !inner.segments.is_empty(),
            StudioRecordingMeta::SingleSegment { .. } => true,
        };
        return match studio.status() {
            StudioRecordingStatus::Failed { .. } if has_segments && !studio.is_audio_only() => {
                Ok(false)
            }
            _ => Err(tr::main::recovery::error::nothing_saved(project_path.display()).to_string()),
        };
    }
    tracing::info!(path = %project_path.display(), "recovering an interrupted recording before editing");
    recover_incomplete_recording_in(dirs, &library_path).map(|_| true)
}

struct HeldProject {
    id: u64,
    path: PathBuf,
    resolved: Option<PathBuf>,
}

/// A project folder's real location: its parent resolved through symlinks,
/// plus its own name. A recording registers its folder before creating it, so
/// this cannot canonicalize the folder itself.
fn resolved_project_path(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?.canonicalize().ok()?;
    Some(parent.join(path.file_name()?))
}

/// Project folders that something in the app owns for a while.
struct HeldProjects(std::sync::Mutex<Vec<HeldProject>>);

impl HeldProjects {
    const fn new() -> Self {
        Self(std::sync::Mutex::new(Vec::new()))
    }

    fn projects(&self) -> std::sync::MutexGuard<'_, Vec<HeldProject>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hold(&self, project_dir: &Path) -> u64 {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let resolved = resolved_project_path(project_dir);
        self.projects().push(HeldProject {
            id,
            path: project_dir.to_path_buf(),
            resolved,
        });
        id
    }

    fn release(&self, id: u64) {
        self.projects().retain(|project| project.id != id);
    }

    /// Compares `path` with the spelling the folder was held under and with
    /// its resolved location, without touching the filesystem.
    fn holds(&self, path: &Path) -> bool {
        self.projects()
            .iter()
            .any(|project| project.path == path || project.resolved.as_deref() == Some(path))
    }

    /// Whether the folder is held under any path that leads to it.
    fn holds_resolved(&self, path: &Path) -> bool {
        self.holds(path)
            || [path.canonicalize().ok(), resolved_project_path(path)]
                .iter()
                .flatten()
                .any(|resolved| self.holds(resolved))
    }
}

static IN_PROGRESS_PROJECTS: HeldProjects = HeldProjects::new();
static EDITOR_PROJECTS: HeldProjects = HeldProjects::new();
static DELETING_PROJECTS: HeldProjects = HeldProjects::new();

fn fresh_blank_key(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| resolved_project_path(path).ok_or(()))
        .unwrap_or_else(|_| path.to_path_buf())
}

struct FreshBlankProjects(std::sync::Mutex<HashSet<PathBuf>>);

impl FreshBlankProjects {
    fn new() -> Self {
        Self(std::sync::Mutex::new(HashSet::new()))
    }

    fn projects(&self) -> std::sync::MutexGuard<'_, HashSet<PathBuf>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn mark(&self, path: &Path) {
        let key = fresh_blank_key(path);
        self.projects().insert(key);
    }

    fn contains(&self, path: &Path) -> bool {
        {
            let projects = self.projects();
            if projects.is_empty() {
                return false;
            }
            if projects.contains(path) {
                return true;
            }
        }
        let key = fresh_blank_key(path);
        self.projects().contains(&key)
    }

    fn take(&self, path: &Path) -> bool {
        {
            let mut projects = self.projects();
            if projects.is_empty() {
                return false;
            }
            if projects.remove(path) {
                return true;
            }
        }
        let key = fresh_blank_key(path);
        let mut projects = self.projects();
        projects.remove(&key) || projects.remove(path)
    }

    fn take_key(&self, key: &Path, raw: &Path) -> bool {
        let mut projects = self.projects();
        if projects.is_empty() {
            return false;
        }
        projects.remove(key) || projects.remove(raw)
    }
}

static FRESH_BLANK_PROJECTS: std::sync::LazyLock<FreshBlankProjects> =
    std::sync::LazyLock::new(FreshBlankProjects::new);

/// Held while an editor or a delete looks for the other and registers itself,
/// so one of the two always sees the other.
static EDITOR_OR_DELETE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn editor_or_delete() -> std::sync::MutexGuard<'static, ()> {
    EDITOR_OR_DELETE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether a live recording (or its stop) still owns `path`. Compares `path`
/// with the spelling the recording started under and with its resolved
/// location, without touching the filesystem, so it is cheap enough for a
/// render. [`ensure_not_recording_in_progress`] resolves `path` as well.
pub fn is_recording_in_progress(path: &Path) -> bool {
    IN_PROGRESS_PROJECTS.holds(path)
}

/// Refuses a project folder a live recording still owns, under any path that
/// leads to it.
pub fn ensure_not_recording_in_progress(path: &Path) -> Result<(), String> {
    if IN_PROGRESS_PROJECTS.holds_resolved(path)
        || cap_recording::recovery::is_recording_elsewhere(path)
    {
        return Err(tr::dialog::delete_recording::recording_active().to_string());
    }
    Ok(())
}

/// Marks a project folder as open in an editor window until dropped. The
/// editor keeps the project's media open and writes its edits back into the
/// folder, so the library refuses to delete it from under the window. The
/// editor's own Delete and a delete from the Settings recordings row or a
/// library card close the window, which lets go, before they delete.
pub struct ProjectOpenInEditor {
    id: u64,
    _edit_lock: Option<ProjectEditLock>,
}

impl ProjectOpenInEditor {
    pub fn begin(project_dir: &Path) -> Option<Self> {
        let _claim = editor_or_delete();
        if DELETING_PROJECTS.holds_resolved(project_dir) {
            return None;
        }
        let edit_lock = match ProjectEditLock::try_acquire(project_dir) {
            Ok(guard) => Some(guard),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return None,
            Err(error) => {
                tracing::warn!(path = %project_dir.display(), %error, "Opening editor without a project edit lock");
                None
            }
        };
        Some(Self {
            id: EDITOR_PROJECTS.hold(project_dir),
            _edit_lock: edit_lock,
        })
    }
}

impl Drop for ProjectOpenInEditor {
    fn drop(&mut self) {
        EDITOR_PROJECTS.release(self.id);
    }
}

/// Refuses a project folder an editor window has open, under any path that
/// leads to it.
pub fn ensure_not_open_in_editor(path: &Path) -> Result<(), String> {
    if EDITOR_PROJECTS.holds_resolved(path) {
        return Err(tr::dialog::delete_recording::open_in_editor().to_string());
    }
    Ok(())
}

/// Reserves a project folder for a delete until dropped. It is refused while
/// an editor window has the folder open, and no editor can open the folder
/// while it is held, so a delete that waits (on an upload to cancel, on a
/// thumbnail still being written) cannot pull the folder from under an editor
/// that opened in the meantime.
pub struct ProjectBeingDeleted(u64);

impl ProjectBeingDeleted {
    pub fn begin(path: &Path) -> Result<Self, String> {
        let _claim = editor_or_delete();
        ensure_not_open_in_editor(path)?;
        let resolved = path.canonicalize();
        Ok(Self(
            DELETING_PROJECTS.hold(resolved.as_deref().unwrap_or(path)),
        ))
    }
}

impl Drop for ProjectBeingDeleted {
    fn drop(&mut self) {
        DELETING_PROJECTS.release(self.0);
    }
}

pub fn is_being_deleted(path: &Path) -> bool {
    DELETING_PROJECTS.holds_resolved(path)
}

pub fn mark_fresh_blank(path: &Path) {
    FRESH_BLANK_PROJECTS.mark(path);
}

pub fn is_fresh_blank(path: &Path) -> bool {
    FRESH_BLANK_PROJECTS.contains(path)
}

pub fn take_fresh_blank(path: &Path) -> bool {
    FRESH_BLANK_PROJECTS.take(path)
}

pub fn release_fresh_blank(path: &Path, cx: &mut App) -> bool {
    if !take_fresh_blank(path) {
        return false;
    }
    let path = path.to_path_buf();
    cx.defer(move |cx| cx.add_recent_document(dunce::simplified(&path)));
    true
}

fn delete_fresh_blank_with(
    path: &Path,
    delete: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<bool, String> {
    if !is_fresh_blank(path) {
        return Ok(false);
    }
    let key = fresh_blank_key(path);
    let result = delete(path);
    FRESH_BLANK_PROJECTS.take_key(&key, path);
    result.map(|()| true)
}

pub fn delete_fresh_blank_directory(path: &Path) -> Result<bool, String> {
    delete_fresh_blank_with(path, delete_recording_directory)
}

/// Existing targets and roots are canonicalized before containment is checked.
/// This keeps symlink escapes outside the allow-list while accepting Windows
/// editor paths whose canonical form has a `\\?\` prefix. A missing strict child
/// of an allowed root remains a no-op success.
pub fn delete_recording_directory_in(dirs: &[PathBuf], path: &Path) -> Result<(), String> {
    delete_recording_after_check(dirs, path, |_| Ok(()))
}

fn delete_recording_after_check(
    dirs: &[PathBuf],
    path: &Path,
    before_removal: impl Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err("Invalid path".to_string());
    }
    ensure_not_recording_in_progress(path)?;
    let _deleting = ProjectBeingDeleted::begin(path)?;

    let canonical_dirs: Vec<_> = dirs
        .iter()
        .filter_map(|dir| dir.canonicalize().ok())
        .collect();
    if dirs.iter().chain(&canonical_dirs).any(|dir| path == dir) {
        return Err("Path is not inside a recordings directory".to_string());
    }

    let canonical_path = if path
        .try_exists()
        .map_err(|error| format!("Failed to inspect recording path: {error}"))?
    {
        let canonical_path = path
            .canonicalize()
            .map_err(|error| format!("Failed to resolve recording path: {error}"))?;
        if canonical_dirs.iter().any(|dir| &canonical_path == dir)
            || !canonical_dirs
                .iter()
                .any(|dir| canonical_path.starts_with(dir))
        {
            return Err("Path is not inside a recordings directory".to_string());
        }
        Some(canonical_path)
    } else if dirs
        .iter()
        .chain(&canonical_dirs)
        .any(|dir| path.starts_with(dir))
    {
        None
    } else {
        return Err("Path is not inside a recordings directory".to_string());
    };

    let key = canonical_path
        .as_deref()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| fresh_blank_key(path));

    if let Some(canonical_path) = canonical_path {
        let _thumbnails = crate::recording::hold_studio_thumbnail_writes().ok_or_else(|| {
            "Timed out waiting for the recording's thumbnail to finish writing".to_string()
        })?;
        before_removal(&canonical_path)?;
        remove_recording_directory(&canonical_path, &before_removal)
            .map_err(|error| format!("Failed to delete recording: {error}"))?;
    }

    FRESH_BLANK_PROJECTS.take_key(&key, path);
    Ok(())
}

const DELETING_DIR: &str = ".cap-deleting";

/// Removes a recording folder as a unit: it is first moved into a holding
/// folder beside it, which either moves every file or none, and only then
/// removed. Removing it in place stops at the first file something still has
/// open, which on Windows left a recording with half its files (the cursor
/// data gone, the video and metadata still there).
fn remove_recording_directory(
    path: &Path,
    before_removal: &impl Fn(&Path) -> Result<(), String>,
) -> std::io::Result<()> {
    match move_recording_aside(path, before_removal) {
        Ok(aside) => {
            discard_moved_recording(&aside);
            Ok(())
        }
        Err(error) => remove_unmoved_recording(path, error, before_removal),
    }
}

fn move_recording_aside(
    path: &Path,
    before_removal: &impl Fn(&Path) -> Result<(), String>,
) -> std::io::Result<PathBuf> {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let holding = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Recording has no parent directory"))?
        .join(DELETING_DIR);
    if let Err(error) = std::fs::create_dir(&holding)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    if !std::fs::symlink_metadata(&holding)?.file_type().is_dir() {
        return Err(std::io::Error::other(
            "The recordings directory's deleting folder is not a directory",
        ));
    }
    let aside = holding.join(format!(
        "{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos()),
        NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    debug_assert!(aside.file_name().is_some_and(is_staged_recording));
    match before_removal(path)
        .map_err(std::io::Error::other)
        .and_then(|()| std::fs::rename(path, &aside))
    {
        Ok(()) => Ok(aside),
        Err(error) => {
            let _ = std::fs::remove_dir(&holding);
            Err(error)
        }
    }
}

/// Whether a holding folder entry has the name [`move_recording_aside`] gives
/// (`<process id>-<nanoseconds>-<counter>`). Nothing else in a holding folder
/// is this code's to remove.
fn is_staged_recording(name: &std::ffi::OsStr) -> bool {
    name.to_str().is_some_and(|name| {
        let parts: Vec<&str> = name.split('-').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

/// The recording has left the library by now, so files that cannot be removed
/// are reported in the log instead of failing this delete. A later delete
/// removes what an earlier one staged and left, and the holding folder goes
/// once it is empty.
fn discard_moved_recording(aside: &Path) {
    if let Err(error) = retry_while_in_use(|| std::fs::remove_dir_all(aside)) {
        tracing::warn!(path = %aside.display(), %error, "a deleted recording's files could not all be removed");
    }
    let Some(holding) = aside.parent() else {
        return;
    };
    if let Ok(entries) = std::fs::read_dir(holding) {
        for entry in entries.flatten() {
            if is_staged_recording(&entry.file_name())
                && entry.file_type().is_ok_and(|file_type| file_type.is_dir())
            {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }
    let _ = std::fs::remove_dir(holding);
}

#[cfg(windows)]
fn is_in_use(error: &std::io::Error) -> bool {
    const ERROR_ACCESS_DENIED: i32 = 5;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    matches!(
        error.raw_os_error(),
        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
    )
}

/// Shorter under test: a delete holds the thumbnail lock while it waits, the
/// tests share that lock, and its other waiters give up after ten seconds.
#[cfg(windows)]
const IN_USE_RETRY: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 2 } else { 5 });

/// Antivirus or the search indexer can briefly open a file, so on Windows an
/// in-use error is retried for a few seconds before it is reported.
fn retry_while_in_use<T>(mut attempt: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(windows)]
    {
        let deadline = std::time::Instant::now() + IN_USE_RETRY;
        loop {
            match attempt() {
                Err(error) if is_in_use(&error) && std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }
    #[cfg(not(windows))]
    attempt()
}

/// Windows refuses to move a folder while any handle inside it is open, even
/// one that allows deletion. Those were deletable in place before, so the
/// folder is still removed in place, but only once every file and folder in
/// it is known to be deletable. One that is not (a decoder closes its file a
/// moment after its last handle is dropped) is waited on for a few seconds,
/// and if it stays open nothing has been removed.
#[cfg(windows)]
fn remove_unmoved_recording(
    path: &Path,
    mut error: std::io::Error,
    before_removal: &impl Fn(&Path) -> Result<(), String>,
) -> std::io::Result<()> {
    let deadline = std::time::Instant::now() + IN_USE_RETRY;
    loop {
        if !is_in_use(&error) {
            return Err(error);
        }
        match ensure_deletable(path) {
            Ok(()) => {
                return retry_while_in_use(|| {
                    before_removal(path).map_err(std::io::Error::other)?;
                    std::fs::remove_dir_all(path)
                });
            }
            Err(busy) if !is_in_use(&busy) || std::time::Instant::now() >= deadline => {
                return Err(busy);
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
        match move_recording_aside(path, before_removal) {
            Ok(aside) => {
                discard_moved_recording(&aside);
                return Ok(());
            }
            Err(next) => error = next,
        }
    }
}

/// Opens the folder at `path` and everything in it for deletion, which
/// Windows refuses for a file or folder another handle holds without sharing
/// deletion (a decoder's file, a terminal's current directory).
#[cfg(windows)]
fn ensure_deletable(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_READ_WRITE_DELETE: u32 = 0x7;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let open_for_delete = |path: &Path| {
        std::fs::OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ_WRITE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    };
    open_for_delete(path)?;
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            ensure_deletable(&entry.path())?;
        } else if file_type.is_file() {
            open_for_delete(&entry.path())?;
        }
    }
    Ok(())
}

/// A folder cannot be moved off a mount point of its own. Open files do not
/// block removal here, so it is removed in place as before.
#[cfg(not(windows))]
fn remove_unmoved_recording(
    path: &Path,
    error: std::io::Error,
    before_removal: &impl Fn(&Path) -> Result<(), String>,
) -> std::io::Result<()> {
    if error.kind() == std::io::ErrorKind::CrossesDevices {
        before_removal(path).map_err(std::io::Error::other)?;
        std::fs::remove_dir_all(path)
    } else {
        Err(error)
    }
}

/// `delete_recording_directory` against the real library.
///
/// The Tauri command also emits `RecordingDeleted`, which the page listens for
/// to refetch; here the caller refreshes its own list instead.
pub fn delete_recording_directory(path: &Path) -> Result<(), String> {
    crate::transcription::cancel_refinement(path);
    delete_recording_directory_in(&known_recordings_dirs(), path)
}

// `std::fs::canonicalize` yields `\\?\` verbatim paths on Windows, which the
// shell APIs behind GPUI's reveal and open reject with E_INVALIDARG.
pub fn reveal_path(path: &Path, cx: &App) {
    cx.reveal_path(dunce::simplified(path));
}

pub fn open_with_system(path: &Path, cx: &App) {
    cx.open_with_system(dunce::simplified(path));
}

// ---------------------------------------------------------------------------
// Thumbnails
// ---------------------------------------------------------------------------

/// Cached thumbnails re-encode at 80: `display.jpg` is itself a quality-75
/// JPEG, and at a few hundred pixels wide the double re-encode stays clean
/// while the biggest cache file lands around 25KB.
const THUMBNAIL_JPEG_QUALITY: u8 = 80;

/// Fan `jobs` out to the background executor through at most `max_workers`
/// workers; results come back over the receiver in completion order. The
/// macOS dispatcher hands every spawn to a GCD global queue and a decode never
/// yields, so each worker occupies a pool thread until the queue drains.
///
/// Callers keep the returned tasks alive while draining the receiver --
/// dropping them cancels whatever has not started, and dropping the receiver
/// stops each running worker after its current decode, the same
/// cancel-on-reassign contract the sequential await-per-item loops this
/// replaced had.
pub fn spawn_decode_pool_limited<J, R>(
    executor: &gpui::BackgroundExecutor,
    jobs: Vec<J>,
    max_workers: usize,
    decode: impl Fn(J) -> Option<R> + Send + Sync + Clone + 'static,
) -> (Vec<gpui::Task<()>>, flume::Receiver<R>)
where
    J: Send + 'static,
    R: Send + 'static,
{
    let (job_tx, job_rx) = flume::unbounded();
    for job in jobs {
        let _ = job_tx.send(job);
    }
    drop(job_tx);

    let (result_tx, result_rx) = flume::unbounded();
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZeroUsize::get)
        .min(max_workers.max(1))
        .min(job_rx.len().max(1));
    let tasks = (0..workers)
        .map(|_| {
            let job_rx = job_rx.clone();
            let result_tx = result_tx.clone();
            let decode = decode.clone();
            executor.spawn(async move { drain_decode_jobs(&job_rx, &result_tx, decode) })
        })
        .collect();
    (tasks, result_rx)
}

fn drain_decode_jobs<J, R>(
    jobs: &flume::Receiver<J>,
    results: &flume::Sender<R>,
    decode: impl Fn(J) -> Option<R>,
) {
    while !results.is_disconnected()
        && let Ok(job) = jobs.try_recv()
    {
        if let Some(result) = decode(job) {
            let _ = results.send(result);
        }
    }
}

/// Where the shared downscaled-thumbnail cache lives: the OS cache dir under
/// this app's own identifier (cache data is regenerable, so it belongs where
/// backups and migration skip it), not the `so.cap.desktop` app-data dir both
/// apps share.
pub(crate) fn thumbnail_cache_dir() -> PathBuf {
    // Verification runs point CAP_GPUI_APP_DATA_DIR at a sandbox; a cache that
    // still wrote to the user's real one would leak state across runs.
    if let Some(dir) = cap_cli_install::app_data_override() {
        return dir.join("thumbnail-cache");
    }
    dirs::cache_dir().map_or_else(
        || crate::store::app_data_dir().join("thumbnail-cache"),
        |base| base.join(format!("{}.gpui", crate::branding::IDENTIFIER)).join("thumbnails"),
    )
}

/// A source file's version: its mtime plus its length, so a rewrite that
/// preserves the timestamp but changes the length (`cp -p` of a re-encoded
/// file, `touch -r` after an edit) still invalidates the image a screenshot
/// library row is holding and misses the decode cache. A rewrite that
/// preserves both is undetectable without reading the file. The high and low
/// halves cannot overlap (mtime is well under 2^64 nanos, length is shifted
/// above it), so this is a lossless encoding rather than a hash.
pub(crate) fn source_version(path: &Path) -> Option<u128> {
    let metadata = path.metadata().ok()?;
    let mtime = metadata
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(mtime ^ ((metadata.len() as u128) << 64))
}

/// A recording bundle's pre-baked `screenshots/display.jpg`. Its cache can
/// live next to it: the Tauri app only ever touches that directory by exact
/// filename (`screenshots/display.jpg` at write and upload), never by listing
/// it -- the extension scans in both apps are over the *screenshot* bundle
/// root and the app-data screenshots dir, neither of which is this.
fn is_bundle_display(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "display.jpg" || name == "preview.jpg")
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "screenshots")
}

/// One cache entry for a downscaled thumbnail: `<dir>/<prefix>-<version>.jpg`.
///
/// The source's version (mtime plus length) is baked into the file name, so
/// freshness is exact-name existence -- no comparison logic, and a source
/// whose version changes simply misses. [`Self::store`] sweeps the stale
/// version variants after writing.
pub struct CacheSlot {
    dir: PathBuf,
    prefix: String,
    version: u128,
}

impl CacheSlot {
    /// A shared-dir slot under an explicit key -- the wallpaper tiles use
    /// this, keyed by wallpaper id, because the id is stabler (and more
    /// debuggable in the cache dir) than a hash of whichever install's asset
    /// path resolved this run.
    pub fn keyed(source: &Path, prefix: String) -> Option<Self> {
        Some(Self {
            dir: thumbnail_cache_dir(),
            prefix,
            version: source_version(source)?,
        })
    }

    fn file(&self) -> PathBuf {
        self.dir
            .join(format!("{}-{:x}.jpg", self.prefix, self.version))
    }

    pub fn load(&self) -> Option<Arc<RenderImage>> {
        self.load_rgba().map(rgba_to_render_image)
    }

    fn load_rgba(&self) -> Option<image::RgbaImage> {
        let bytes = std::fs::read(self.file()).ok()?;
        let decoded = image::load_from_memory_with_format(&bytes, image::ImageFormat::Jpeg).ok()?;
        Some(decoded.into_rgba8())
    }

    /// Best effort throughout: a cache that cannot be written (read-only
    /// bundle, full disk) just means the next run decodes again, and a
    /// half-written file a parallel reader sees fails its JPEG decode and
    /// falls through to a fresh decode-and-store.
    pub fn store(&self, rgba: &image::RgbaImage) {
        if std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let Ok(encoded) =
            cap_gpui_kernels::codec::encode_jpeg_rgba_as_rgb(rgba, THUMBNAIL_JPEG_QUALITY)
        else {
            return;
        };
        let file = self.file();
        // The prefix keeps two same-version slots (wallpapers installed in one
        // copy) from interleaving writes into one tmp file.
        let tmp = self.dir.join(format!(
            "{}-{:x}.{}.tmp",
            self.prefix,
            self.version,
            std::process::id()
        ));
        if std::fs::write(&tmp, &encoded).is_err() || std::fs::rename(&tmp, &file).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        self.remove_stale_variants(&file);
    }

    /// Sweep the other `<prefix>-<hex>.jpg` version variants. The remainder must
    /// parse as bare hex so that one key can never delete another key's files
    /// when it happens to be a string prefix of it (`wallpaper-a-128` vs a
    /// hypothetical `wallpaper-a-128-128`), and so `display.jpg` next to a
    /// bundle-local slot is untouchable by construction.
    fn remove_stale_variants(&self, keep: &Path) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let prefix = format!("{}-", self.prefix);
        for entry in entries.flatten() {
            let path = entry.path();
            if path.as_path() == keep {
                continue;
            }
            let is_stale_variant = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|rest| rest.strip_suffix(".jpg"))
                .is_some_and(|hex| u128::from_str_radix(hex, 16).is_ok());
            if is_stale_variant {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

/// gpui's atlas takes BGRA; `image`'s RgbaImage is just the container (the
/// same swap gpui's own asset loader does after decoding).
pub fn rgba_to_render_image(mut rgba: image::RgbaImage) -> Arc<RenderImage> {
    cap_gpui_kernels::frame::swap_red_blue(&mut rgba);
    Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
        rgba
    )]))
}

// ---------------------------------------------------------------------------
// Generating the thumbnail a recording made here would otherwise never have
// ---------------------------------------------------------------------------

/// `create_screenshot` (`apps/desktop/src-tauri/src/lib.rs:2582-2655`), ported.
///
/// The Tauri app writes `<bundle>/screenshots/display.jpg` from
/// `handle_recording_finish`; `cap-recording` itself never does, so a recording
/// made by *this* app would show the icon fallback in both apps' Recents
/// forever. The function has no Tauri dependency beyond living in that binary
/// -- it is `ffmpeg-next` (already built here, for the recorder) plus the
/// `image` crate (already here, for camera frames) -- so it is transcribed
/// rather than deferred.
///
/// Faithful in the parts that matter to the output: decode packets until the
/// *first* video frame comes out and save it as a JPEG at the source's own
/// size (`size: None` at every call site, so a native-resolution JPEG, not a
/// thumbnail). Blocking; callers hand it to `spawn_blocking`.
pub fn create_screenshot(
    input: &Path,
    output: &Path,
    size: Option<(u32, u32)>,
) -> Result<(), String> {
    let frame = first_video_frame(input)?;
    let size = size.unwrap_or((frame.width(), frame.height()));
    let jpeg = match encode_mjpeg(&frame, size) {
        Some(jpeg) => jpeg,
        None => encode_rgb_jpeg(&frame, size)?,
    };
    let parent = output.parent().ok_or("Missing screenshot directory")?;
    if is_bundle_display(output) {
        let project = parent.parent().ok_or("Missing recording directory")?;
        cap_recording::recovery::validate_recording_thumbnail(project)
            .map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut staged = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    std::io::Write::write_all(&mut staged, &jpeg).map_err(|e| e.to_string())?;
    staged.persist(output).map_err(|e| e.to_string())?;
    Ok(())
}

fn first_video_frame(input: &Path) -> Result<ffmpeg::frame::Video, String> {
    let mut ictx = ffmpeg::format::input(input).map_err(|e| e.to_string())?;
    let input_stream = ictx
        .streams()
        .best(ffmpeg::media::Type::Video)
        .ok_or("No video stream found")?;
    let video_stream_index = input_stream.index();

    let mut decoder = ffmpeg::codec::context::Context::from_parameters(input_stream.parameters())
        .map_err(|e| e.to_string())?
        .decoder()
        .video()
        .map_err(|e| e.to_string())?;

    let mut frame = ffmpeg::frame::Video::empty();
    for (stream, packet) in ictx.packets() {
        if stream.index() != video_stream_index {
            continue;
        }
        decoder.send_packet(&packet).map_err(|e| e.to_string())?;
        if decoder.receive_frame(&mut frame).is_ok() {
            return Ok(frame);
        }
    }

    Err("Failed to create screenshot".to_string())
}

/// FFmpeg's MJPEG encoder takes the decoded YUV frame directly, so a 4K
/// thumbnail skips the RGB round trip and `image`'s much slower JPEG encoder.
/// 4:4:4 at qscale 4 keeps the unsubsampled layout of the quality-75 JPEG
/// `image` wrote, with at least its quality.
fn encode_mjpeg(frame: &ffmpeg::frame::Video, (width, height): (u32, u32)) -> Option<Vec<u8>> {
    const QSCALE: i32 = 4;
    let format = ffmpeg::format::Pixel::YUV444P;
    let codec = ffmpeg::codec::encoder::find(ffmpeg::codec::Id::MJPEG)?;
    let mut scaler = ffmpeg::software::scaling::context::Context::get(
        frame.format(),
        frame.width(),
        frame.height(),
        format,
        width,
        height,
        ffmpeg::software::scaling::flag::Flags::BILINEAR,
    )
    .ok()?;
    write_full_range(&mut scaler)?;
    let mut yuv = ffmpeg::frame::Video::empty();
    scaler.run(frame, &mut yuv).ok()?;

    let mut encoder = ffmpeg::codec::context::Context::new_with_codec(codec)
        .encoder()
        .video()
        .ok()?;
    encoder.set_width(width);
    encoder.set_height(height);
    encoder.set_format(format);
    encoder.set_color_range(ffmpeg::color::Range::JPEG);
    encoder.set_time_base((1, 1));
    encoder.set_flags(ffmpeg::codec::Flags::QSCALE);
    encoder.set_global_quality(QSCALE * ffmpeg::ffi::FF_QP2LAMBDA);
    encoder.set_qmin(QSCALE);
    encoder.set_qmax(QSCALE);
    let mut encoder = encoder.open().ok()?;

    yuv.set_pts(Some(0));
    encoder.send_frame(&yuv).ok()?;
    encoder.send_eof().ok()?;
    let mut packet = ffmpeg::Packet::empty();
    encoder.receive_packet(&mut packet).ok()?;
    packet.data().map(<[u8]>::to_vec)
}

/// JPEG stores full-range YUV, while swscale writes limited range unless told
/// otherwise; the source keeps whatever range swscale detected for it.
fn write_full_range(scaler: &mut ffmpeg::software::scaling::context::Context) -> Option<()> {
    let mut inv_table = std::ptr::null_mut();
    let mut table = std::ptr::null_mut();
    let (mut src_range, mut dst_range) = (0, 0);
    let (mut brightness, mut contrast, mut saturation) = (0, 0, 0);
    unsafe {
        let context = scaler.as_mut_ptr();
        let read = ffmpeg::ffi::sws_getColorspaceDetails(
            context,
            &mut inv_table,
            &mut src_range,
            &mut table,
            &mut dst_range,
            &mut brightness,
            &mut contrast,
            &mut saturation,
        );
        (read >= 0
            && ffmpeg::ffi::sws_setColorspaceDetails(
                context, inv_table, src_range, table, 1, brightness, contrast, saturation,
            ) >= 0)
            .then_some(())
    }
}

/// The original path, for an FFmpeg build without the MJPEG encoder.
fn encode_rgb_jpeg(
    frame: &ffmpeg::frame::Video,
    (width, height): (u32, u32),
) -> Result<Vec<u8>, String> {
    let mut rgb_frame = ffmpeg::frame::Video::empty();
    ffmpeg::software::scaling::context::Context::get(
        frame.format(),
        frame.width(),
        frame.height(),
        ffmpeg::format::Pixel::RGB24,
        width,
        height,
        ffmpeg::software::scaling::flag::Flags::BILINEAR,
    )
    .map_err(|e| e.to_string())?
    .run(frame, &mut rgb_frame)
    .map_err(|e| e.to_string())?;

    // The scaler's rows are padded to its own stride; the image buffer is
    // tight, so the copy is row by row.
    let row_bytes = width as usize * 3;
    let buffer = cap_gpui_kernels::frame::copy_rows(
        rgb_frame.data(0),
        row_bytes,
        rgb_frame.stride(0),
        height as usize,
        false,
    )
    .ok_or("Failed to create image from frame data")?;
    cap_gpui_kernels::codec::encode_jpeg_rgb(&buffer, width, height, 75).map_err(|e| e.to_string())
}

pub fn bundle_thumbnail_path(project_dir: &Path) -> PathBuf {
    project_dir.join("screenshots").join("display.jpg")
}

#[cfg(test)]
mod tests {
    use cap_project::InstantRecordingMeta;

    use super::*;

    /// Wait long enough that the next file gets a later timestamp. Kernels
    /// stamp files from a coarse clock (one 4 to 10 ms tick), so a shorter
    /// sleep can leave two bundles tied and sorted in directory order.
    fn next_timestamp() {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    #[test]
    fn decode_jobs_stop_once_nobody_takes_the_results() {
        let (job_tx, job_rx) = flume::unbounded();
        for job in 0..6_u32 {
            job_tx.send(job).unwrap();
        }
        let (result_tx, result_rx) = flume::unbounded();
        let receiver = std::cell::RefCell::new(Some(result_rx));
        let decoded = std::cell::RefCell::new(Vec::new());

        drain_decode_jobs(&job_rx, &result_tx, |job| {
            decoded.borrow_mut().push(job);
            if job == 2 {
                receiver.borrow_mut().take();
            }
            (job != 1).then_some(job)
        });

        assert_eq!(*decoded.borrow(), [0, 1, 2]);
        assert_eq!(job_rx.len(), 3);
    }

    /// A `.cap` bundle with a `recording-meta.json` the real parser accepts.
    /// `filetime` is not a dependency here, so the sort key -- the directory's
    /// own creation time -- is separated by creating the fixtures in order
    /// with a gap between them.
    fn write_studio_bundle(dir: &Path, name: &str, segments: usize) -> PathBuf {
        let bundle = dir.join(format!("{name}.cap"));
        std::fs::create_dir_all(&bundle).unwrap();
        let segments: Vec<String> = (0..segments)
            .map(|i| {
                format!(
                    r#"{{"display":{{"path":"content/segments/segment-{i}/display.mp4","fps":30}}}}"#
                )
            })
            .collect();
        std::fs::write(
            bundle.join("recording-meta.json"),
            format!(
                r#"{{"pretty_name":"{name}","sharing":null,"segments":[{}]}}"#,
                segments.join(",")
            ),
        )
        .unwrap();
        bundle
    }

    fn psnr(jpeg: &[u8], screen: &image::RgbImage) -> f64 {
        let decoded = image::load_from_memory(jpeg).unwrap().into_rgb8();
        assert_eq!(decoded.dimensions(), screen.dimensions());
        let squared: f64 = decoded
            .as_raw()
            .iter()
            .zip(screen.as_raw())
            .map(|(&a, &b)| (f64::from(a) - f64::from(b)).powi(2))
            .sum();
        10.0 * (255.0_f64.powi(2) * screen.as_raw().len() as f64 / squared).log10()
    }

    /// `screen` as a recording would hand it over: limited-range BT.709 4:2:0.
    fn recorded_frame(screen: &image::RgbImage) -> ffmpeg::frame::Video {
        let (width, height) = screen.dimensions();
        let mut rgb = ffmpeg::frame::Video::new(ffmpeg::format::Pixel::RGB24, width, height);
        let stride = rgb.stride(0);
        for (row, pixels) in rgb
            .data_mut(0)
            .chunks_mut(stride)
            .zip(screen.as_raw().chunks(width as usize * 3))
        {
            row[..pixels.len()].copy_from_slice(pixels);
        }
        let mut scaler = ffmpeg::software::scaling::context::Context::get(
            ffmpeg::format::Pixel::RGB24,
            width,
            height,
            ffmpeg::format::Pixel::YUV420P,
            width,
            height,
            ffmpeg::software::scaling::flag::Flags::BILINEAR,
        )
        .unwrap();
        unsafe {
            let bt709 = ffmpeg::ffi::sws_getCoefficients(ffmpeg::ffi::SWS_CS_ITU709);
            let set = ffmpeg::ffi::sws_setColorspaceDetails(
                scaler.as_mut_ptr(),
                bt709,
                1,
                bt709,
                0,
                0,
                1 << 16,
                1 << 16,
            );
            assert!(set >= 0);
        }
        let mut frame = ffmpeg::frame::Video::empty();
        scaler.run(&rgb, &mut frame).unwrap();
        frame.set_color_space(ffmpeg::color::Space::BT709);
        frame.set_color_range(ffmpeg::color::Range::MPEG);
        frame
    }

    #[test]
    fn screenshot_is_written_with_the_mjpeg_encoder() {
        ffmpeg::init().unwrap();
        let root = temp_dir("mjpeg-screenshot");
        let source = root.join("display.mp4");
        std::fs::write(
            &source,
            include_bytes!("../tests/fixtures/test-with-audio.mp4"),
        )
        .unwrap();
        let output = bundle_thumbnail_path(&root);

        create_screenshot(&source, &output, None).unwrap();

        let frame = first_video_frame(&source).unwrap();
        let written = std::fs::read(&output).unwrap();
        let size = (frame.width(), frame.height());
        assert_eq!(written, encode_mjpeg(&frame, size).unwrap());
        let decoded = image::load_from_memory_with_format(&written, image::ImageFormat::Jpeg);
        assert_eq!(decoded.unwrap().to_rgb8().dimensions(), size);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mjpeg_screenshot_is_at_least_as_close_to_the_screen() {
        ffmpeg::init().unwrap();
        let screen = image::RgbImage::from_fn(640, 360, |x, y| {
            let text = (x / 2 + y / 3) % 7 == 0 && y % 24 < 14;
            match (x / 160, text) {
                (0, _) => image::Rgb([61, 106, 242]),
                (_, true) => image::Rgb([212, 212, 212]),
                (3, false) => image::Rgb([(x - 480) as u8, 53, (y / 2) as u8 + 60]),
                _ => image::Rgb([30, 31, 34]),
            }
        });
        let frame = recorded_frame(&screen);
        let size = screen.dimensions();

        let mjpeg = psnr(&encode_mjpeg(&frame, size).unwrap(), &screen);
        let rgb = psnr(&encode_rgb_jpeg(&frame, size).unwrap(), &screen);

        assert!(mjpeg >= rgb, "mjpeg {mjpeg:.2} dB, rgb {rgb:.2} dB");
    }

    /// Each source is a video; a `.png` beside it with the same name is the
    /// screen it recorded, which both JPEGs are scored against.
    #[test]
    #[ignore = "needs CAP_SCREENSHOT_BENCH_SOURCES"]
    fn benchmark_create_screenshot() {
        ffmpeg::init().unwrap();
        let sources = std::env::var("CAP_SCREENSHOT_BENCH_SOURCES").unwrap();
        let median = |mut runs: Vec<f64>| {
            runs.sort_by(f64::total_cmp);
            runs[runs.len() / 2]
        };
        println!(
            "source,width,height,decode_ms,rgb_ms,mjpeg_ms,rgb_bytes,mjpeg_bytes,rgb_psnr,mjpeg_psnr"
        );
        for source in sources.split(',').map(Path::new) {
            let started = std::time::Instant::now();
            let frame = first_video_frame(source).unwrap();
            let decode = started.elapsed().as_secs_f64() * 1e3;
            let size = (frame.width(), frame.height());
            let rgb = || encode_rgb_jpeg(&frame, size).unwrap();
            let mjpeg = || encode_mjpeg(&frame, size).unwrap();
            let time = |encode: &dyn Fn() -> Vec<u8>| {
                let started = std::time::Instant::now();
                std::hint::black_box(encode());
                started.elapsed().as_secs_f64() * 1e3
            };
            let (mut rgb_runs, mut mjpeg_runs) = (Vec::new(), Vec::new());
            for run in 0..15 {
                if run % 2 == 0 {
                    rgb_runs.push(time(&rgb));
                    mjpeg_runs.push(time(&mjpeg));
                } else {
                    mjpeg_runs.push(time(&mjpeg));
                    rgb_runs.push(time(&rgb));
                }
            }
            let (rgb, mjpeg) = (rgb(), mjpeg());
            let screen = image::open(source.with_extension("png")).map(|png| png.into_rgb8());
            let score = |jpeg: &[u8]| {
                screen
                    .as_ref()
                    .map_or(String::new(), |screen| format!("{:.2}", psnr(jpeg, screen)))
            };
            println!(
                "{},{},{},{decode:.1},{:.1},{:.1},{},{},{},{}",
                source.display(),
                size.0,
                size.1,
                median(rgb_runs),
                median(mjpeg_runs),
                rgb.len(),
                mjpeg.len(),
                score(&rgb),
                score(&mjpeg),
            );
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cap-gpui-library-{tag}-{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn complete_m4s_fragment() -> Vec<u8> {
        let mut fragment = Vec::new();
        for name in [b"moof", b"mdat"] {
            fragment.extend_from_slice(&72u32.to_be_bytes());
            fragment.extend_from_slice(name);
            fragment.extend_from_slice(&[0; 64]);
        }
        fragment
    }

    #[test]
    fn recents_are_newest_first_and_capped_at_nine() {
        let root = temp_dir("cap");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();

        // Twelve recordings, oldest first, so the newest nine are 3..=11.
        for i in 0..12 {
            write_studio_bundle(&recordings, &format!("rec-{i:02}"), 1);
            next_timestamp();
        }

        let items = recent_media_in(std::slice::from_ref(&recordings));
        assert_eq!(items.len(), RECENT_MEDIA_LIMIT, "capped at the limit");
        assert!(items.iter().all(|item| item.kind == MediaKind::Studio));
        assert_eq!(items[0].bundle, recordings.join("rec-11.cap"), "newest first");
        assert_eq!(
            items[8].bundle,
            recordings.join("rec-03.cap"),
            "oldest kept is the 9th newest"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn directories_without_a_meta_are_skipped() {
        let root = temp_dir("thumb");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();

        let bundle = write_studio_bundle(&recordings, "with-meta", 1);

        // Neither of these has a parseable meta, and neither may appear.
        std::fs::create_dir_all(recordings.join("not-a-recording")).unwrap();
        std::fs::write(recordings.join("loose-file.mp4"), b"").unwrap();

        let items = recent_media_in(std::slice::from_ref(&recordings));
        assert_eq!(items.len(), 1, "only the bundle with a meta is listed");
        assert_eq!(items[0].bundle, bundle);

        std::fs::remove_dir_all(&root).ok();
    }

    /// A bundle with a hand-written meta, so a test can spell out exactly the
    /// JSON `RecordingMeta` has to survive.
    fn write_bundle(dir: &Path, name: &str, meta: &str) -> PathBuf {
        let bundle = dir.join(format!("{name}.cap"));
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(bundle.join("recording-meta.json"), meta).unwrap();
        bundle
    }

    fn write_incomplete_bundle(
        recordings: &Path,
        name: &str,
        pretty_name: &str,
        status: &str,
        fragments: bool,
    ) -> PathBuf {
        let bundle = write_bundle(
            recordings,
            name,
            &format!(
                r#"{{"pretty_name":"{pretty_name}","sharing":null,"segments":[],"status":{{"status":"{status}"}}}}"#
            ),
        );
        if fragments {
            let display = bundle.join("content/segments/segment-0/display");
            let fragment = complete_m4s_fragment();
            std::fs::create_dir_all(&display).unwrap();
            std::fs::write(display.join("init.mp4"), vec![0u8; 128]).unwrap();
            std::fs::write(display.join("segment_001.m4s"), &fragment).unwrap();
            std::fs::write(
                display.join("manifest.json"),
                serde_json::to_vec(&serde_json::json!({
                    "version": 5,
                    "type": "m4s_segments",
                    "init_segment": "init.mp4",
                    "segments": [{
                        "path": "segment_001.m4s",
                        "is_complete": true,
                        "file_size": fragment.len()
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
        }
        bundle
    }

    #[test]
    fn a_full_disk_inside_a_track_rebuild_gets_the_free_space_advice() {
        use cap_enc_ffmpeg::remux::RemuxError;
        use cap_recording::recovery::RecoveryError;
        let path = Path::new("/recordings/Cap.cap");
        let full = || std::io::Error::from(std::io::ErrorKind::StorageFull);
        for error in [
            RecoveryError::Io(full()),
            RecoveryError::VideoConcat(RemuxError::Io(full())),
            RecoveryError::AudioConcat(RemuxError::Io(full())),
            RecoveryError::MediaMerge(RemuxError::Io(full())),
        ] {
            let message = recovery_failure_message(&error, path);
            assert!(
                message.starts_with("There is not enough free space"),
                "{message}"
            );
        }
        let message =
            recovery_failure_message(&RecoveryError::VideoConcat(RemuxError::NoFragments), path);
        assert!(message.starts_with("Vexil could not rebuild"), "{message}");
    }

    #[test]
    fn opening_an_interrupted_recording_recovers_it_or_explains_what_is_kept() {
        let _ = ffmpeg::init();
        let root = temp_dir("recovery-for-editing");
        let recordings = root.join("recordings");
        let outside = root.join("elsewhere");
        std::fs::create_dir_all(&recordings).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let dirs = std::slice::from_ref(&recordings);

        let complete = write_incomplete_bundle(
            &recordings,
            "complete",
            "Vexil 2026-11-03 at 10.00.00",
            "Complete",
            true,
        );
        assert_eq!(
            recover_interrupted_for_editing_in(dirs, &complete, None, |_| false),
            Ok(false)
        );

        let live = write_incomplete_bundle(
            &recordings,
            "live",
            "Vexil 2026-11-03 at 10.01.00",
            "InProgress",
            true,
        );
        let live_before = std::fs::read(live.join("recording-meta.json")).unwrap();
        assert_eq!(
            recover_interrupted_for_editing_in(dirs, &live, Some(&live), |_| false),
            Ok(false)
        );
        assert_eq!(
            std::fs::read(live.join("recording-meta.json")).unwrap(),
            live_before
        );

        let foreign = write_incomplete_bundle(
            &outside,
            "foreign",
            "Vexil 2026-11-03 at 10.02.00",
            "InProgress",
            true,
        );
        assert_eq!(
            recover_interrupted_for_editing_in(dirs, &foreign, None, |_| false),
            Ok(false)
        );

        let empty = write_incomplete_bundle(
            &recordings,
            "empty",
            "Vexil 2026-11-03 at 10.03.00",
            "InProgress",
            false,
        );
        let error = recover_interrupted_for_editing_in(dirs, &empty, None, |_| false).unwrap_err();
        assert!(error.starts_with("No video was saved"), "{error}");
        assert!(error.contains(&empty.display().to_string()), "{error}");

        let damaged = write_incomplete_bundle(
            &recordings,
            "damaged",
            "Vexil 2026-11-03 at 10.04.00",
            "InProgress",
            true,
        );
        let fragment = damaged.join("content/segments/segment-0/display/segment_001.m4s");
        let fragment_before = std::fs::read(&fragment).unwrap();
        let error =
            recover_interrupted_for_editing_in(dirs, &damaged, None, |_| false).unwrap_err();
        assert!(error.contains("Nothing was deleted"), "{error}");
        assert_eq!(std::fs::read(&fragment).unwrap(), fragment_before);

        #[cfg(unix)]
        {
            let linked = root.join("linked-recordings");
            std::os::unix::fs::symlink(&recordings, &linked).unwrap();
            let error = recover_interrupted_for_editing_in(
                std::slice::from_ref(&linked),
                &damaged.canonicalize().unwrap(),
                None,
                |_| false,
            )
            .unwrap_err();
            assert!(
                error.contains("Nothing was deleted"),
                "an editor path in canonical form still reaches recovery: {error}"
            );
        }

        std::fs::remove_dir_all(root).unwrap();
    }

    fn bundle_files(bundle: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut files = std::collections::BTreeMap::new();
        let mut pending = vec![bundle.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    pending.push(path);
                } else if path
                    .file_name()
                    .is_some_and(|name| name != ".recovery.lock")
                {
                    let bytes = std::fs::read(&path).unwrap();
                    files.insert(path.strip_prefix(bundle).unwrap().to_path_buf(), bytes);
                }
            }
        }
        files
    }

    fn needs_remux_bundle(recordings: &Path, name: &str) -> PathBuf {
        let bundle = write_bundle(
            recordings,
            name,
            r#"{"pretty_name":"Cap 2026-11-10 at 09.00.00","sharing":null,"segments":[{"display":{"path":"content/segments/segment-0/display","fps":30}}],"status":{"status":"NeedsRemux"}}"#,
        );
        let display = bundle.join("content/segments/segment-0/display");
        std::fs::create_dir_all(&display).unwrap();
        std::fs::write(display.join("init.mp4"), vec![0u8; 128]).unwrap();
        for index in 1..=3 {
            std::fs::write(
                display.join(format!("segment_{index:03}.m4s")),
                complete_m4s_fragment(),
            )
            .unwrap();
        }
        bundle
    }

    #[test]
    fn a_recording_that_still_needs_its_remux_opens_as_it_did_before_0_6_3() {
        let root = temp_dir("needs-remux-open");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = std::slice::from_ref(&recordings);
        let bundle = needs_remux_bundle(&recordings, "Google Flow - Copy (2)");
        let before = bundle_files(&bundle);

        let mut asked = None;
        let opened = recover_interrupted_for_editing_in(dirs, &bundle, None, |path| {
            asked = Some(path.to_path_buf());
            true
        });
        assert_eq!(opened, Ok(false));
        assert_eq!(asked.as_deref(), Some(bundle.as_path()));
        assert_eq!(bundle_files(&bundle), before, "nothing was rewritten");

        // One the editor cannot read goes through recovery, and a recovery
        // that fails leaves every file where it was.
        let error = recover_interrupted_for_editing_in(dirs, &bundle, None, |_| false).unwrap_err();
        assert!(error.contains("Nothing was deleted"), "{error}");
        assert_eq!(bundle_files(&bundle), before);
        assert!(
            std::fs::read_dir(&bundle)
                .unwrap()
                .flatten()
                .all(|entry| !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".recovery-")),
            "a failed recovery leaves no copy behind"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recording_whose_muxer_restarted_goes_through_recovery_instead_of_opening_part_of_it() {
        let root = temp_dir("needs-remux-restarted");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = std::slice::from_ref(&recordings);
        let bundle = needs_remux_bundle(&recordings, "restarted");
        let respawn = bundle.join("content/segments/segment-0/display/respawn-1");
        std::fs::create_dir_all(&respawn).unwrap();
        std::fs::write(respawn.join("init.mp4"), vec![0u8; 128]).unwrap();
        std::fs::write(respawn.join("segment_001.m4s"), complete_m4s_fragment()).unwrap();
        let before = bundle_files(&bundle);

        // The editor would read only the footage before the restart, so it is
        // not even asked; recovery runs, and failing, changes nothing.
        let error = recover_interrupted_for_editing_in(dirs, &bundle, None, |_| {
            panic!("a restarted recording must not open from its first muxer alone")
        })
        .unwrap_err();
        assert!(error.contains("Nothing was deleted"), "{error}");
        assert_eq!(bundle_files(&bundle), before);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_recording_an_older_build_left_without_its_media_is_restored_when_opened() {
        let root = temp_dir("stranded-open");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = std::slice::from_ref(&recordings);
        let bundle = needs_remux_bundle(&recordings, "stranded");
        let before = bundle_files(&bundle);

        // The 0.6.3 layout: the original fragments in the recovery backup, the
        // rebuilt output (and an emptied fragment folder) in the project, and
        // the original metadata, since the publication never replaced it.
        let workspace = bundle.join(".recovery-5f0b7c1e-2d4a-4c8e-9a61-3b7d2e9f4c10");
        std::fs::create_dir_all(workspace.join("staged/content")).unwrap();
        std::fs::rename(
            bundle.join("content/segments"),
            workspace.join("original-segments"),
        )
        .unwrap();
        std::fs::copy(
            bundle.join("recording-meta.json"),
            workspace.join("original-recording-meta.json"),
        )
        .unwrap();
        let rebuilt = bundle.join("content/segments/segment-0");
        std::fs::create_dir_all(rebuilt.join("display")).unwrap();
        std::fs::write(rebuilt.join("display.mp4"), b"rebuilt output").unwrap();

        let opened = recover_interrupted_for_editing_in(dirs, &bundle, None, |path| {
            path.join("content/segments/segment-0/display/segment_003.m4s")
                .is_file()
        });
        assert_eq!(opened, Ok(false), "the editor opens the restored fragments");
        let after = bundle_files(&bundle);
        for (path, bytes) in &before {
            assert_eq!(after.get(path), Some(bytes), "{path:?}");
        }
        assert_eq!(
            std::fs::read(workspace.join("displaced-segments/segment-0/display.mp4")).unwrap(),
            b"rebuilt output",
            "nothing is deleted"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_rejects_paths_outside_the_recording_library() {
        let root = temp_dir("recovery-path");
        let recordings = root.join("recordings");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&recordings).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();

        let result = recover_incomplete_recording_in(std::slice::from_ref(&recordings), &elsewhere);

        assert_eq!(
            result,
            Err("Path is not inside a recordings directory".to_string())
        );
        assert!(elsewhere.is_dir());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn instant_recovery_preserves_live_recording_while_its_upload_lock_is_held() {
        fn snapshot(directory: &Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
            let mut entries = std::collections::BTreeMap::new();
            let mut pending = vec![directory.to_path_buf()];
            while let Some(parent) = pending.pop() {
                for entry in std::fs::read_dir(parent).unwrap() {
                    let entry = entry.unwrap();
                    let path = entry.path();
                    let relative = path.strip_prefix(directory).unwrap().to_path_buf();
                    if entry.file_type().unwrap().is_dir() {
                        assert!(entries.insert(relative, None).is_none());
                        pending.push(path);
                    } else {
                        assert!(
                            entries
                                .insert(relative, Some(std::fs::read(path).unwrap()))
                                .is_none()
                        );
                    }
                }
            }
            entries
        }

        let root = temp_dir("instant-recovery-owned");
        let recordings = root.join("recordings");
        let metadata = serde_json::json!({
            "pretty_name": "Live instant recording",
            "sharing": null,
            "recording": true,
        })
        .to_string();
        let bundle = write_bundle(&recordings, "live-instant", &metadata);
        for (relative, contents) in [
            (
                "content/display/init.mp4",
                b"unfinished video init".as_slice(),
            ),
            (
                "content/display/segment_001.m4s",
                b"unfinished video fragment",
            ),
            (
                "content/audio/segment_001.m4s",
                b"unfinished audio fragment",
            ),
            ("content/output.mp4", b"existing partial output"),
        ] {
            let path = bundle.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, contents).unwrap();
        }
        let before = snapshot(&bundle);
        let owner = UploadLock::acquire(&bundle).unwrap();

        let result = recover_incomplete_recording_in(std::slice::from_ref(&recordings), &bundle);

        assert_eq!(
            result,
            Err("Could not lock the instant recording for recovery: Another upload owns this recording".to_string())
        );
        assert_eq!(snapshot(&bundle), before);
        assert!(matches!(
            RecordingMeta::load_for_project(&bundle).unwrap().inner,
            RecordingMetaInner::Instant(InstantRecordingMeta::InProgress { recording: true })
        ));

        drop(owner);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_restores_interrupted_real_recording_when_fixture_is_provided() {
        let Ok(source) = std::env::var("CAP_GPUI_RECOVERY_FIXTURE") else {
            return;
        };
        let _ = ffmpeg::init();
        let source = PathBuf::from(source);
        let root = temp_dir("recovery-real");
        let recordings = root.join("recordings");
        let copy = recordings.join("interrupted.cap");
        std::fs::create_dir_all(&copy).unwrap();

        let mut pending = vec![(source, copy.clone())];
        while let Some((from, to)) = pending.pop() {
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let destination = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    std::fs::create_dir_all(&destination).unwrap();
                    pending.push((entry.path(), destination));
                } else {
                    std::fs::copy(entry.path(), destination).unwrap();
                }
            }
        }

        let mut interrupted = RecordingMeta::load_for_project(&copy).unwrap();
        if matches!(interrupted.inner, RecordingMetaInner::Instant(_)) {
            interrupted.inner =
                RecordingMetaInner::Instant(InstantRecordingMeta::InProgress { recording: true });
            interrupted.save_for_project().unwrap();
        }

        let dirs = std::slice::from_ref(&recordings);
        let recovered = recover_incomplete_recording_in(dirs, &copy).unwrap();
        let meta = RecordingMeta::load_for_project(&recovered).unwrap();

        match &meta.inner {
            RecordingMetaInner::Studio(studio) => {
                assert!(matches!(studio.status(), StudioRecordingStatus::Complete));
                assert!(
                    recovered
                        .join("content/segments/segment-0/display.mp4")
                        .is_file()
                );
                assert!(recovered.join("project-config.json").is_file());
            }
            RecordingMetaInner::Instant(InstantRecordingMeta::Complete { fps, sample_rate }) => {
                assert_eq!(*fps, 30);
                assert_eq!(*sample_rate, Some(48_000));
                let output = recovered.join("content/output.mp4");
                assert!(output.is_file());
                assert!(ffmpeg::format::input(&output).unwrap().duration() >= 2_900_000);
                assert!(recovered.join("content/display/segment_001.m4s").is_file());
                assert!(recovered.join("content/audio/segment_001.m4s").is_file());
                let status = std::process::Command::new("ffmpeg")
                    .args(["-v", "error", "-xerror", "-i"])
                    .arg(output)
                    .args(["-f", "null", "-"])
                    .status()
                    .unwrap();
                assert!(status.success());
            }
            _ => panic!("Recovery left incomplete metadata"),
        }
        assert!(bundle_thumbnail_path(&recovered).is_file());

        std::fs::remove_dir_all(root).unwrap();
    }

    /// A studio bundle with the files a finished recording has around its
    /// video, and their paths relative to the bundle.
    fn write_recorded_bundle(dir: &Path, name: &str) -> (PathBuf, Vec<PathBuf>) {
        let bundle = write_studio_bundle(dir, name, 1);
        for file in [
            "content/cursors/cursor_0.png",
            "content/segments/segment-0/cursor.json",
            "content/segments/segment-0/display.mp4",
            "content/segments/segment-0/keyboard.bin",
            "project-config.json",
            "screenshots/display.jpg",
        ] {
            let path = bundle.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"recorded").unwrap();
        }
        let files = files_under(&bundle);
        assert_eq!(files.len(), 7);
        (bundle, files)
    }

    fn files_under(dir: &Path) -> Vec<PathBuf> {
        fn collect(dir: &Path, root: &Path, files: &mut Vec<PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    collect(&path, root, files);
                } else {
                    files.push(path.strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        let mut files = Vec::new();
        collect(dir, dir, &mut files);
        files.sort();
        files
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    struct FreshBlankGuard(PathBuf);

    impl FreshBlankGuard {
        fn mark(path: &Path) -> Self {
            mark_fresh_blank(path);
            Self(path.to_path_buf())
        }
    }

    impl Drop for FreshBlankGuard {
        fn drop(&mut self) {
            take_fresh_blank(&self.0);
        }
    }

    fn write_blank_bundle(dir: &Path, name: &str) -> PathBuf {
        let bundle = dir.join(format!("{name}.cap"));
        std::fs::create_dir_all(&bundle).unwrap();
        std::fs::write(
            bundle.join("recording-meta.json"),
            format!(
                r#"{{"pretty_name":"{name}","sharing":null,"segments":[{{"display":{{"path":"content/segments/segment-0/display.mp4","fps":30}}}}],"blank":true}}"#
            ),
        )
        .unwrap();
        cap_export::audio_project::blank_project_config()
            .write(&bundle)
            .unwrap();
        bundle
    }

    #[test]
    fn fresh_blank_mark_hides_only_marked_blank_in_library_scan() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let fresh = write_blank_bundle(&dir, "fresh-blank");
        let reopened = write_blank_bundle(&dir, "reopened-blank");
        let fresh_meta = RecordingMeta::load_for_project(&fresh).unwrap();
        let reopened_meta = RecordingMeta::load_for_project(&reopened).unwrap();
        assert!(fresh_meta.studio_meta().unwrap().is_blank());
        assert!(reopened_meta.studio_meta().unwrap().is_blank());
        let config = cap_export::audio_project::blank_project_config();
        let untouched = crate::editor_window::blank_canvas_untouched;
        assert!(untouched(&config, true, false, 1, false));

        let _fresh_guard = FreshBlankGuard::mark(&fresh);
        assert!(is_fresh_blank(&fresh));
        assert!(is_fresh_blank(&fresh.canonicalize().unwrap()));
        assert!(!is_fresh_blank(&reopened));

        let dirs = std::slice::from_ref(&dir);
        let scanned: Vec<String> = scanned_recordings_in(dirs)
            .map(|(_, meta)| meta.pretty_name)
            .collect();
        assert_eq!(scanned, ["reopened-blank"]);

        assert!(take_fresh_blank(&fresh));
        assert!(!take_fresh_blank(&fresh));
        assert!(!is_fresh_blank(&fresh));

        let mut after: Vec<String> = scanned_recordings_in(dirs)
            .map(|(_, meta)| meta.pretty_name)
            .collect();
        after.sort();
        assert_eq!(after, ["fresh-blank", "reopened-blank"]);
    }

    #[test]
    fn fresh_blank_take_is_idempotent_and_matches_canonical_paths() {
        let root = tempfile::tempdir().unwrap();
        let bundle = write_blank_bundle(root.path(), "canonical-blank");
        let canonical = bundle.canonicalize().unwrap();

        let _guard = FreshBlankGuard::mark(&bundle);
        assert!(is_fresh_blank(&bundle));
        assert!(is_fresh_blank(&canonical));
        assert!(take_fresh_blank(&canonical));
        assert!(!take_fresh_blank(&bundle));
        assert!(!is_fresh_blank(&bundle));
        assert!(!is_fresh_blank(&canonical));

        let _second_guard = FreshBlankGuard::mark(&canonical);
        assert!(is_fresh_blank(&bundle));
        assert!(take_fresh_blank(&bundle));
        assert!(!take_fresh_blank(&canonical));
        assert!(!take_fresh_blank(Path::new(
            "/nonexistent-fresh-blank-fast-path/Untitled.cap"
        )));
    }

    #[test]
    fn fresh_blank_deleted_path_reuse_is_not_treated_as_fresh() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let dirs = std::slice::from_ref(&dir);
        let first = write_blank_bundle(&dir, "Untitled");
        let _guard = FreshBlankGuard::mark(&first);

        assert_eq!(
            delete_fresh_blank_with(&first, |path| delete_recording_directory_in(dirs, path)),
            Ok(true)
        );
        assert!(!first.exists());

        let recreated = write_blank_bundle(&dir, "Untitled");
        assert_eq!(recreated, first);
        assert!(!is_fresh_blank(&recreated));
        let listed: Vec<String> = scanned_recordings_in(dirs)
            .map(|(_, meta)| meta.pretty_name)
            .collect();
        assert_eq!(listed, ["Untitled"]);

        mark_fresh_blank(&recreated);
        assert!(is_fresh_blank(&recreated));
        assert_eq!(delete_recording_directory_in(dirs, &recreated), Ok(()));
        assert!(!recreated.exists());
        let again = write_blank_bundle(&dir, "Untitled");
        assert!(!is_fresh_blank(&again));

        mark_fresh_blank(&again);
        assert!(is_fresh_blank(&again));
        std::fs::rename(&again, root.path().join("vanished-aside")).unwrap();
        assert_eq!(delete_recording_directory_in(dirs, &again), Ok(()));
        let after_vanished = write_blank_bundle(&dir, "Untitled");
        assert!(!is_fresh_blank(&after_vanished));
    }

    #[test]
    fn two_fresh_blanks_release_and_close_independently() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let first = write_blank_bundle(&dir, "blank-one");
        let second = write_blank_bundle(&dir, "blank-two");
        let _first_guard = FreshBlankGuard::mark(&first);
        let _second_guard = FreshBlankGuard::mark(&second);

        let dirs = std::slice::from_ref(&dir);
        assert!(scanned_recordings_in(dirs).next().is_none());

        assert!(take_fresh_blank(&first));
        assert!(!is_fresh_blank(&first));
        assert!(is_fresh_blank(&second));
        let listed: Vec<String> = scanned_recordings_in(dirs)
            .map(|(_, meta)| meta.pretty_name)
            .collect();
        assert_eq!(listed, ["blank-one"]);

        mark_fresh_blank(&first);
        assert_eq!(
            delete_fresh_blank_with(&first, |path| delete_recording_directory_in(dirs, path)),
            Ok(true)
        );
        assert!(!first.exists());
        assert!(second.exists());
        assert!(!is_fresh_blank(&first));
        assert!(is_fresh_blank(&second));
    }

    #[test]
    fn fresh_blank_close_delete_only_removes_marked_projects_and_releases_on_error() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().to_path_buf();
        let marked = write_blank_bundle(&dir, "marked-blank");
        let unmarked = write_blank_bundle(&dir, "unmarked-blank");
        let dirs = std::slice::from_ref(&dir);

        let config = cap_export::audio_project::blank_project_config();
        let untouched = crate::editor_window::blank_canvas_untouched;
        assert!(untouched(&config, true, false, 1, false));
        assert!(!is_fresh_blank(&unmarked));
        assert_eq!(
            delete_fresh_blank_with(&unmarked, |path| delete_recording_directory_in(dirs, path)),
            Ok(false)
        );
        assert!(unmarked.exists());

        let _marked_guard = FreshBlankGuard::mark(&marked);
        let open = ProjectOpenInEditor::begin(&marked).unwrap();
        let blocked =
            delete_fresh_blank_with(&marked, |path| delete_recording_directory_in(dirs, path));
        assert!(blocked.is_err());
        assert!(marked.exists());
        assert!(!is_fresh_blank(&marked));
        let mut visible: Vec<String> = scanned_recordings_in(dirs)
            .map(|(_, meta)| meta.pretty_name)
            .collect();
        visible.sort();
        assert_eq!(visible, ["marked-blank", "unmarked-blank"]);

        drop(open);
        mark_fresh_blank(&marked);
        assert_eq!(
            delete_fresh_blank_with(&marked, |path| delete_recording_directory_in(dirs, path)),
            Ok(true)
        );
        assert!(!marked.exists());
        assert!(!is_fresh_blank(&marked));
        assert!(unmarked.exists());
    }

    #[test]
    fn editor_and_external_edits_exclude_each_other_until_released() {
        let root = tempfile::tempdir().unwrap();
        let project = write_blank_bundle(root.path(), "blank");
        let writer = ProjectEditLock::try_acquire(&project).unwrap();
        assert!(ProjectOpenInEditor::begin(&project).is_none());
        drop(writer);
        let editor = ProjectOpenInEditor::begin(&project).unwrap();
        assert_eq!(
            ProjectEditLock::try_acquire(&project.canonicalize().unwrap())
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(editor);
        assert!(ProjectEditLock::try_acquire(&project).is_ok());
    }

    #[test]
    fn unavailable_filesystem_lock_keeps_the_desktop_editor_guard() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("blank.cap");
        let editor = ProjectOpenInEditor::begin(&project).unwrap();
        assert!(ensure_not_open_in_editor(&project).is_err());
        assert!(!project.exists());
        drop(editor);
        assert!(ensure_not_open_in_editor(&project).is_ok());
    }

    /// A recording an editor window has open is not deletable through any
    /// path that leads to it, and none of its files are touched, until the
    /// window lets go. The editor registers the canonical path it opened.
    #[test]
    fn delete_refuses_a_recording_open_in_the_editor() {
        let root = temp_dir("delete-open-in-editor");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut dirs = vec![recordings.clone()];
        let (open, files) = write_recorded_bundle(&recordings, "open");
        let (other, _) = write_recorded_bundle(&recordings, "other");

        let editor = ProjectOpenInEditor::begin(&open.canonicalize().unwrap()).unwrap();

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut spellings = vec![open.clone(), open.canonicalize().unwrap()];
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&recordings, &alias).unwrap();
            spellings.push(alias.join("open.cap"));
            dirs.push(alias);
        }
        for spelling in &spellings {
            assert_eq!(
                delete_recording_directory_in(&dirs, spelling),
                Err(tr::dialog::delete_recording::open_in_editor().to_string()),
                "{}",
                spelling.display()
            );
            assert_eq!(files_under(&open), files, "{}", spelling.display());
        }
        assert_eq!(delete_recording_directory_in(&dirs, &other), Ok(()));
        assert!(!other.exists(), "other recordings stay deletable");

        drop(editor);
        assert_eq!(delete_recording_directory_in(&dirs, &open), Ok(()));
        assert!(!open.exists());
        assert_eq!(names_in(&recordings), Vec::<String>::new());

        std::fs::remove_dir_all(root).unwrap();
    }

    /// While a delete has a recording reserved, which covers its wait on a
    /// thumbnail still being written, an editor cannot open that recording
    /// under any path that leads to it. Other recordings still open.
    #[test]
    fn an_editor_cannot_open_a_recording_that_is_being_deleted() {
        let root = temp_dir("delete-reserved");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let (doomed, _) = write_recorded_bundle(&recordings, "doomed");
        let (other, _) = write_recorded_bundle(&recordings, "other");
        let key = doomed.canonicalize().unwrap();

        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut spellings = vec![doomed.clone(), key.clone()];
        #[cfg(unix)]
        {
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&recordings, &alias).unwrap();
            spellings.push(alias.join("doomed.cap"));
        }
        for spelling in &spellings {
            let deleting = ProjectBeingDeleted::begin(spelling).unwrap();
            assert!(
                ProjectOpenInEditor::begin(&key).is_none(),
                "{}",
                spelling.display()
            );
            assert!(ProjectOpenInEditor::begin(&other.canonicalize().unwrap()).is_some());
            drop(deleting);
            assert!(
                ProjectOpenInEditor::begin(&key).is_some(),
                "{}",
                spelling.display()
            );
        }

        let editor = ProjectOpenInEditor::begin(&key).unwrap();
        assert_eq!(
            ProjectBeingDeleted::begin(&doomed).err(),
            Some(tr::dialog::delete_recording::open_in_editor().to_string())
        );
        drop(editor);

        std::fs::remove_dir_all(root).unwrap();
    }

    /// A delete moves the recording into a holding folder beside it before
    /// removing it. Nothing of that is left behind, and what an earlier delete
    /// staged there and could not remove goes with it.
    #[test]
    fn delete_leaves_no_holding_folder_and_sweeps_an_earlier_one() {
        let root = temp_dir("delete-holding");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = vec![recordings.clone()];
        let (first, _) = write_recorded_bundle(&recordings, "first");
        let (second, _) = write_recorded_bundle(&recordings, "second");

        assert_eq!(delete_recording_directory_in(&dirs, &first), Ok(()));
        assert_eq!(names_in(&recordings), ["second.cap"]);

        let stale = recordings
            .join(DELETING_DIR)
            .join("4242-1700000000000000000-7/content");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::write(stale.join("display.mp4"), b"left behind").unwrap();
        assert_eq!(delete_recording_directory_in(&dirs, &second), Ok(()));
        assert_eq!(names_in(&recordings), Vec::<String>::new());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_right_after_a_stop_removes_the_recording_while_its_lock_is_held() {
        let root = temp_dir("delete-locked");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = vec![recordings.clone()];
        let (project, _) = write_recorded_bundle(&recordings, "stopped");
        let lock = cap_recording::recovery::RecordingLock::acquire(&project).unwrap();

        assert_eq!(delete_recording_directory_in(&dirs, &project), Ok(()));
        assert!(!project.exists());
        drop(lock);
        assert_eq!(names_in(&recordings), Vec::<String>::new());

        std::fs::remove_dir_all(root).unwrap();
    }

    /// A folder that already has the holding folder's name is not Cap's to
    /// empty. The delete goes through it and removes only what it staged.
    #[test]
    fn delete_keeps_what_it_did_not_stage_in_the_holding_folder() {
        let root = temp_dir("delete-holding-unowned");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = vec![recordings.clone()];
        let (bundle, _) = write_recorded_bundle(&recordings, "doomed");
        let holding = recordings.join(DELETING_DIR);
        for kept in [
            "notes/todo.txt",
            "1-2-3-4/display.mp4",
            "12-ab-3/display.mp4",
        ] {
            let path = holding.join(kept);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"not staged by a delete").unwrap();
        }
        std::fs::write(holding.join("1-2-3"), b"a file, not a staged folder").unwrap();
        let kept = files_under(&holding);

        assert_eq!(delete_recording_directory_in(&dirs, &bundle), Ok(()));
        assert_eq!(names_in(&recordings), [DELETING_DIR]);
        assert_eq!(files_under(&holding), kept);

        std::fs::remove_dir_all(root).unwrap();
    }

    /// The holding folder is created by the delete itself. Something else
    /// under its name, here a link out of the library, is neither followed
    /// nor removed, and the recording stays whole.
    #[cfg(unix)]
    #[test]
    fn delete_refuses_a_holding_folder_that_is_a_link() {
        let root = temp_dir("delete-holding-link");
        let recordings = root.join("recordings");
        let outside = root.join("outside");
        std::fs::create_dir_all(&recordings).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let dirs = vec![recordings.clone()];
        let (bundle, files) = write_recorded_bundle(&recordings, "linked");
        std::os::unix::fs::symlink(&outside, recordings.join(DELETING_DIR)).unwrap();

        let error = delete_recording_directory_in(&dirs, &bundle).unwrap_err();
        assert!(error.starts_with("Failed to delete recording"), "{error}");
        assert_eq!(files_under(&bundle), files);
        assert_eq!(names_in(&outside), ["keep.txt"]);

        std::fs::remove_dir_all(root).unwrap();
    }

    /// Windows will not delete a file or folder another handle has open
    /// without sharing deletion, which is how a decoder or a media player
    /// opens a file and how a terminal holds its current directory. Removing
    /// the folder in place stopped there with the files before it already
    /// gone: the recording was left with its video and metadata but no cursor
    /// data.
    #[cfg(windows)]
    #[test]
    fn delete_removes_nothing_when_something_in_the_recording_is_held_open() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ_WRITE: u32 = 0x3;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        for held in ["content/segments/segment-0/display.mp4", "content/segments"] {
            let root = temp_dir("delete-held-open");
            let recordings = root.join("recordings");
            std::fs::create_dir_all(&recordings).unwrap();
            let dirs = vec![recordings.clone()];
            let (bundle, files) = write_recorded_bundle(&recordings, "open");

            let handle = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(bundle.join(held))
                .unwrap();
            let error = delete_recording_directory_in(&dirs, &bundle).unwrap_err();
            assert!(error.contains("os error 32"), "{held}: {error}");
            assert_eq!(files_under(&bundle), files, "{held}: {error}");
            assert_eq!(names_in(&recordings), ["open.cap"], "{held}");

            drop(handle);
            assert_eq!(
                delete_recording_directory_in(&dirs, &bundle),
                Ok(()),
                "{held}"
            );
            assert_eq!(names_in(&recordings), Vec::<String>::new(), "{held}");

            std::fs::remove_dir_all(root).unwrap();
        }
    }

    /// A handle that shares deletion (an Explorer window on a folder inside,
    /// a file this app opened) stops Windows moving the folder but not
    /// deleting it. Such a recording was deletable before and still is.
    #[cfg(windows)]
    #[test]
    fn delete_removes_a_recording_with_handles_that_share_deletion() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let root = temp_dir("delete-shared-handles");
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let dirs = vec![recordings.clone()];
        let (bundle, _) = write_recorded_bundle(&recordings, "shared");

        let file =
            std::fs::File::open(bundle.join("content/segments/segment-0/display.mp4")).unwrap();
        let folder = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(bundle.join("content"))
            .unwrap();
        assert_eq!(delete_recording_directory_in(&dirs, &bundle), Ok(()));
        drop((file, folder));
        assert_eq!(names_in(&recordings), Vec::<String>::new());

        std::fs::remove_dir_all(root).unwrap();
    }

    /// The three `delete_recording_directory` guards, one test each.
    #[test]
    fn delete_rejects_traversal_paths_outside_and_symlink_escapes() {
        let root = temp_dir("delete");
        let recordings = root.join("recordings");
        let elsewhere = root.join("elsewhere");
        std::fs::create_dir_all(&recordings).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        let dirs = vec![recordings.clone()];

        // 1. A `..` component anywhere, even one that resolves back inside.
        let bundle = write_studio_bundle(&recordings, "keep-me", 1);
        let traversal = recordings.join("..").join("elsewhere");
        assert_eq!(
            delete_recording_directory_in(&dirs, &traversal),
            Err("Invalid path".to_string())
        );
        assert!(elsewhere.is_dir(), "the traversal target survives");

        // 2. A real path that is simply not in a recordings directory.
        assert_eq!(
            delete_recording_directory_in(&dirs, &elsewhere),
            Err("Path is not inside a recordings directory".to_string())
        );
        assert!(elsewhere.is_dir());

        // 3. A symlink *inside* the recordings directory pointing out of it.
        let victim = elsewhere.join("precious");
        std::fs::create_dir_all(&victim).unwrap();
        std::fs::write(victim.join("recording.mp4"), b"irreplaceable").unwrap();
        let escape = recordings.join("escape.cap");
        #[cfg(unix)]
        let symlink = std::os::unix::fs::symlink(&victim, &escape);
        #[cfg(windows)]
        let symlink = std::os::windows::fs::symlink_dir(&victim, &escape);
        match symlink {
            Ok(()) => assert_eq!(
                delete_recording_directory_in(&dirs, &escape),
                Err("Path is not inside a recordings directory".to_string()),
                "canonicalizing catches the symlink the prefix check let through"
            ),
            #[cfg(windows)]
            Err(error) if error.raw_os_error() == Some(1314) => {
                eprintln!("Skipping symlink assertion: Windows symlink privilege unavailable");
            }
            Err(error) => panic!("Failed to create symlink fixture: {error}"),
        }
        assert!(
            victim.join("recording.mp4").is_file(),
            "the symlink's target is untouched"
        );

        assert_eq!(
            delete_recording_directory_in(&dirs, &recordings),
            Err("Path is not inside a recordings directory".to_string())
        );
        assert!(recordings.is_dir(), "the recordings root survives");

        // And the happy path still deletes.
        assert_eq!(delete_recording_directory_in(&dirs, &bundle), Ok(()));
        assert!(!bundle.exists());
        // A path that is already gone is a no-op success, as it is there.
        assert_eq!(delete_recording_directory_in(&dirs, &bundle), Ok(()));

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn delete_rejects_an_allowed_root_nested_in_another_allowed_root() {
        let root = temp_dir("delete-nested-roots");
        let recordings = root.join("recordings");
        let nested = recordings.join("nested");
        let bundle = write_studio_bundle(&nested, "keep-me", 1);
        let dirs = [recordings, nested.clone()];

        for path in [&nested, &nested.canonicalize().unwrap()] {
            assert_eq!(
                delete_recording_directory_in(&dirs, path),
                Err("Path is not inside a recordings directory".to_string())
            );
            assert!(bundle.is_dir());
        }

        assert_eq!(delete_recording_directory_in(&dirs, &bundle), Ok(()));
        assert!(nested.is_dir());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn delete_accepts_a_canonical_windows_project_under_a_raw_root() {
        let root = temp_dir("delete-canonical-windows");
        let recordings = root.join("recordings");
        let bundle = write_studio_bundle(&recordings, "delete-me", 1);
        let canonical_bundle = bundle.canonicalize().unwrap();

        assert_eq!(
            delete_recording_directory_in(std::slice::from_ref(&recordings), &canonical_bundle),
            Ok(())
        );
        assert!(!canonical_bundle.exists());
        assert_eq!(
            delete_recording_directory_in(&[recordings], &canonical_bundle),
            Ok(())
        );

        std::fs::remove_dir_all(root).ok();
    }

    // -- The thumbnail cache ---------------------------------------------

    #[test]
    fn store_sweeps_stale_version_variants_but_not_lookalike_keys() {
        let root = temp_dir("sweep");
        let rgba = image::RgbaImage::from_pixel(8, 6, image::Rgba([200, 40, 40, 255]));

        let stale = CacheSlot {
            dir: root.clone(),
            prefix: "wallpaper-a-128".to_string(),
            version: 1,
        };
        stale.store(&rgba);
        assert!(stale.file().is_file());

        // A different key that the sweep prefix happens to be a string prefix
        // of, and a non-hex sibling; neither may be swept.
        let lookalike = root.join("wallpaper-a-128-128-ff.jpg");
        std::fs::write(&lookalike, b"other key").unwrap();
        let display = root.join("display.jpg");
        std::fs::write(&display, b"not a variant").unwrap();

        let fresh = CacheSlot {
            dir: root.clone(),
            prefix: "wallpaper-a-128".to_string(),
            version: 2,
        };
        fresh.store(&rgba);

        assert!(!stale.file().exists(), "the old version variant is swept");
        assert!(fresh.file().is_file());
        assert!(lookalike.is_file(), "another key's file survives the sweep");
        assert!(display.is_file());

        let loaded = fresh.load().expect("a stored thumbnail loads back");
        assert_eq!(loaded.size(0).width.0, 8);
        assert_eq!(loaded.size(0).height.0, 6);
        let missing = CacheSlot {
            dir: root.clone(),
            prefix: "wallpaper-a-128".to_string(),
            version: 3,
        };
        assert!(
            missing.load().is_none(),
            "a missing version variant is a miss, not a fallback"
        );

        std::fs::remove_dir_all(&root).ok();
    }
}
