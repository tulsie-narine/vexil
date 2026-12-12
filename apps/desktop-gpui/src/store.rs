//! Persisted state: this app's own, and the settings store it shares with
//! 0.6.0 and earlier (the Tauri app, still downloadable and able to open the
//! same data after a downgrade).
//!
//! Two files, both inside the app-data dir:
//!
//! - `gpui-state.json` -- ours. The Tauri app kept the camera window's chrome
//!   state in the webview's `localStorage` (`cameraWindowState`); there is no
//!   webview here, so the same shape lives in a file. Reads happen once at
//!   open; writes are whole-file rewrites on a background thread -- the state
//!   is a handful of scalars, atomicity beyond rename is not worth plumbing.
//! - `store` -- the tauri-plugin-store file 0.6.0 loads
//!   (`Store.load("store")` in `apps/desktop/src/store.ts` at `cap-v0.6.2`),
//!   holding `general_settings`, `recording_start_safety`, `auth`, `presets`
//!   and the rest. Both apps read and write it, so every write here is a
//!   read-modify-write on the raw JSON that touches exactly one key: see
//!   [`set_store_setting`].

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::i18n::tr;

/// `CameraPreviewShape` in the web app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CameraShape {
    #[default]
    Round,
    Square,
    Full,
}

/// `BackgroundBlurMode`. Cycled and persisted like the Tauri bubble's, and
/// processed live by the preview (`camera_blur.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BlurMode {
    #[default]
    Off,
    Light,
    Heavy,
    Remove,
}

/// The camera bubble's last shape and blur, as `CameraWindowState` from
/// `CameraPreviewChrome.tsx` saved them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraWindowState {
    pub shape: CameraShape,
    pub background_blur: BlurMode,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistedState {
    pub camera_window: Option<CameraWindowState>,
    #[serde(default)]
    pub export: Option<ExportPrefs>,
    #[serde(default)]
    pub editor_window: Option<EditorWindowMemory>,
}

/// Where the editor window last sat on each display, keyed by display UUID.
/// Offsets are measured from the display's top-left corner, so they survive
/// the display being moved around in the arrangement.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditorWindowMemory {
    #[serde(default)]
    pub last_display: Option<String>,
    #[serde(default)]
    pub displays: Vec<RememberedEditorFrame>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RememberedEditorFrame {
    pub display: String,
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

/// `export_settings` in the Tauri editor (`ExportPage.tsx` localStorage).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExportPrefs {
    pub format: String,
    pub fps: u32,
    pub export_to: String,
    pub resolution: String,
    pub compression: String,
    #[serde(default)]
    pub optimize_filesize: bool,
    #[serde(default)]
    pub cursor_only: bool,
    pub custom_bpp: Option<f32>,
    #[serde(default)]
    pub force_ffmpeg_decoder: bool,
    #[serde(default)]
    pub advanced_open: bool,
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub turbo: bool,
    #[serde(default)]
    pub gif_quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_tracks: Option<Vec<String>>,
    #[serde(default)]
    pub resolution_from_source: bool,
    #[serde(default)]
    pub fps_from_source: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_format: Option<String>,
    #[serde(default)]
    pub enhance_quality: bool,
    /// Shareable links keep their own quality: `compression` and
    /// `custom_bpp` above belong to File and Clipboard. `None` means the
    /// link default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_compression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_custom_bpp: Option<f32>,
}

pub(crate) use cap_cli_install::app_data_override;

/// The app-data dir -- where both stores live.
///
/// The Vexil identifier, resolved
/// the way each OS's app-data convention spells it; `branding` moves a
/// Cap profile left under `so.cap.desktop` here on first launch.
pub fn app_data_dir() -> PathBuf {
    if let Some(dir) = app_data_override() {
        return dir;
    }
    // A test that never redirects the store or a data folder must not write
    // into the developer's own Cap profile (the Notes dictionary mirror did).
    if cfg!(test) {
        return std::env::temp_dir().join(format!("cap-gpui-tests-{}", std::process::id()));
    }

    #[cfg(target_os = "macos")]
    {
        PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
            .join("Library/Application Support")
            .join(crate::branding::IDENTIFIER)
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join(crate::branding::IDENTIFIER)
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").unwrap_or_else(|| ".".into()))
                    .join(".local/share")
            });
        base.join(crate::branding::IDENTIFIER)
    }
}

pub(crate) fn bundled_resource_dirs() -> Vec<PathBuf> {
    let executable = std::env::current_exe().ok();
    let override_dir = std::env::var_os("CAP_GPUI_RESOURCES_DIR").map(PathBuf::from);
    bundled_resource_dirs_for(executable.as_deref(), override_dir.as_deref())
}

fn bundled_resource_dirs_for(
    executable: Option<&Path>,
    override_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(directory) = override_dir {
        directories.push(directory.to_path_buf());
    }

    if let Some(parent) = executable.and_then(Path::parent) {
        if parent.file_name().is_some_and(|name| name == "MacOS")
            && let Some(contents) = parent.parent()
        {
            directories.push(contents.join("Resources"));
        }
        if parent.file_name().is_some_and(|name| name == "bin")
            && let Some(prefix) = parent.parent()
        {
            directories.push(prefix.join("lib").join("cap"));
            // The Linux packages (deb, rpm, AppImage) install bundled
            // resources under the product name, `/usr/lib/Cap/assets`.
            directories.push(prefix.join("lib").join("Cap"));
        }
        directories.push(parent.join("resources"));
        directories.push(parent.to_path_buf());
    }

    directories
}

fn state_path() -> PathBuf {
    app_data_dir().join("gpui-state.json")
}

pub fn load() -> PersistedState {
    std::fs::read(state_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

static UPDATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Read-modify-write on the caller's thread; callers hand this to the
/// background executor. Writers are serialized and the file is replaced by
/// rename, because [`load`] treats a half-written file as empty and the next
/// update would then persist defaults over every other preference.
pub fn update(mutate: impl FnOnce(&mut PersistedState)) {
    let _guard = UPDATE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = state_path();
    let mut state = load();
    mutate(&mut state);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match serde_json::to_vec_pretty(&state) {
        Ok(bytes) => {
            let temp = path.with_extension("json.tmp");
            if let Err(error) =
                std::fs::write(&temp, bytes).and_then(|()| std::fs::rename(&temp, &path))
            {
                tracing::warn!("persisting gpui state: {error}");
            }
        }
        Err(error) => tracing::warn!("serializing gpui state: {error}"),
    }
}

// ---------------------------------------------------------------------------
// The Tauri settings store
// ---------------------------------------------------------------------------

#[cfg(test)]
thread_local! {
    static TEST_TAURI_STORE_PATH: std::cell::RefCell<Option<PathBuf>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
pub(crate) fn set_test_tauri_store_path(path: Option<PathBuf>) {
    TEST_TAURI_STORE_PATH.with(|current| *current.borrow_mut() = path);
}

/// The tauri-plugin-store file, shared with the shipping app.
///
/// `CAP_GPUI_TAURI_STORE` redirects it at a copy, which is how the tests --
/// and any verification run that must not touch the user's real settings --
/// work.
pub fn tauri_store_path() -> PathBuf {
    #[cfg(test)]
    if let Some(path) = TEST_TAURI_STORE_PATH.with(|path| path.borrow().clone()) {
        return path;
    }

    match std::env::var("CAP_GPUI_TAURI_STORE") {
        Ok(path) if !path.is_empty() => PathBuf::from(path),
        // `Store.load("store")`: no extension, and the sibling `store.json`
        // is a different (stale) file.
        _ => app_data_dir().join("store"),
    }
}

static STORE_UPDATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The whole store as raw JSON.
///
/// A missing or whitespace-only file is an empty store. Nonempty invalid JSON
/// is returned as `None` so no write path can silently replace
/// someone's settings with a fresh object.
fn read_store(path: &std::path::Path) -> Option<Map<String, Value>> {
    read_store_file(path)
}

fn read_store_file(path: &Path) -> Option<Map<String, Value>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(Map::new()),
        Err(error) => {
            tracing::warn!("reading the Tauri store: {error}");
            return None;
        }
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Some(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Some(map),
        Ok(_) => {
            tracing::error!("the Tauri store is not a JSON object; refusing to write to it");
            None
        }
        Err(error) => {
            tracing::error!("the Tauri store did not parse ({error}); refusing to write to it");
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StoreFileStamp {
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

/// Filesystem mtimes are only as fine as the clock that stamps them (a
/// scheduler tick on Linux, two seconds on FAT), so a rewrite that lands in
/// the same tick as the read we cached can leave every field of the stamp
/// unchanged. A cached parse is only trusted once the file's mtime is older
/// than the read by more than that, the same rule git uses for racily clean
/// index entries.
const STORE_MTIME_SETTLE: Duration = Duration::from_secs(3);

impl StoreFileStamp {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;

        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn settled_before(&self, read_at: SystemTime) -> bool {
        self.modified
            .and_then(|modified| modified.checked_add(STORE_MTIME_SETTLE))
            .is_some_and(|settled| settled < read_at)
    }
}

struct CachedStore {
    stamp: StoreFileStamp,
    read_at: SystemTime,
    store: Arc<Map<String, Value>>,
}

static STORE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedStore>>> =
    LazyLock::new(Default::default);

fn store_cache() -> MutexGuard<'static, HashMap<PathBuf, CachedStore>> {
    STORE_CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// [`read_store`] for readers, which run inside render: the export page asks
/// for the auth section on every progress tick. The file is shared with the
/// Tauri app, which can rewrite it at any time, so every call still stats it
/// and re-reads when anything about the file changed; only the read and parse
/// are skipped. Writers keep reading the disk directly.
fn cached_store(path: &Path) -> Option<Arc<Map<String, Value>>> {
    let read_at = SystemTime::now();
    let stamp = match std::fs::metadata(path) {
        Ok(metadata) => StoreFileStamp::of(&metadata),
        Err(_) => {
            store_cache().remove(path);
            return read_store(path).map(Arc::new);
        }
    };

    if let Some(cached) = store_cache().get(path)
        && cached.stamp == stamp
        && cached.stamp.settled_before(cached.read_at)
    {
        return Some(cached.store.clone());
    }

    let Some(store) = read_store(path).map(Arc::new) else {
        store_cache().remove(path);
        return None;
    };
    store_cache().insert(
        path.to_path_buf(),
        CachedStore {
            stamp,
            read_at,
            store: store.clone(),
        },
    );
    Some(store)
}

/// One section of the store (`general_settings`, `recording_start_safety`,
/// ...) as raw JSON. Empty when absent or the wrong shape.
pub fn store_section(section: &str) -> Map<String, Value> {
    cached_store(&tauri_store_path())
        .and_then(|store| match store.get(section) {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn notification_sounds_enabled() -> bool {
    cached_store(&tauri_store_path())
        .and_then(|store| {
            store
                .get(GENERAL_SETTINGS)
                .and_then(Value::as_object)
                .map(|settings| bool_at(settings, "enableNotifications", true))
        })
        .unwrap_or(false)
}

/// Write one key of one section, preserving every other byte of meaning in
/// the file.
///
/// This is the whole compatibility contract with the Tauri app. It reads the
/// raw JSON, replaces exactly `store[section][key]`, and writes it back, so
/// keys this app has never heard of -- everything under `auth`, `presets`,
/// `teleprompter`, the migration flags, and the two thirds of
/// `general_settings` no page here renders -- survive untouched. Serializing
/// a typed struct back over the file would drop them all.
///
/// Returns false when the store could not be read or written; the caller has
/// already updated its in-memory copy, which is the same optimistic order
/// `handleChange` uses in `general.tsx`.
pub fn set_store_setting(section: &str, key: &str, value: Value) -> bool {
    update_store(|store| {
        let entry = store
            .entry(section.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        entry
            .as_object_mut()
            .expect("just replaced any non-object with an object")
            .insert(key.to_string(), value);
        true
    })
}

pub fn set_editor_preview_quality(quality: EditorPreviewQuality) -> bool {
    update_store_section(GENERAL_SETTINGS, |general| {
        general.insert(
            "editorPreviewQuality".to_string(),
            Value::from(quality.as_json()),
        );
        general.insert(
            EDITOR_PREVIEW_QUALITY_CHOSEN_KEY.to_string(),
            Value::Bool(true),
        );
        true
    })
}

/// Replace or remove one top-level store section. `authStore.set(null)` in
/// the Tauri app drops the whole `auth` object; writing keys one at a time
/// would leave a half-signed-out session behind.
pub fn set_store_value(section: &str, value: Value) -> bool {
    update_store(|store| {
        if value.is_null() {
            store.remove(section);
        } else {
            store.insert(section.to_string(), value);
        }
        true
    })
}

/// Replace one top-level section only if `update` agrees, deciding from the
/// section as it is on disk at write time rather than from a copy read before
/// a network round trip.
pub fn update_store_section(
    section: &str,
    update: impl FnOnce(&mut Map<String, Value>) -> bool,
) -> bool {
    update_store(|store| {
        let mut current = match store.remove(section) {
            Some(Value::Object(map)) => map,
            _ => Map::new(),
        };
        let keep = update(&mut current);
        store.insert(section.to_string(), Value::Object(current));
        keep
    })
}

/// Reads, mutates and rewrites the store as one step, so two writers cannot
/// both start from the same snapshot and drop each other's changes. Returning
/// false from `mutate` leaves the file untouched.
fn update_store(mutate: impl FnOnce(&mut Map<String, Value>) -> bool) -> bool {
    let _guard = STORE_UPDATE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = tauri_store_path();
    let Some(mut store) = read_store(&path) else {
        return false;
    };
    if !mutate(&mut store) {
        return false;
    }
    let written = write_store(&path, &Value::Object(store));
    store_cache().remove(&path);
    written
}

/// Pretty JSON, two-space indent, no trailing newline -- byte-shape identical
/// to what tauri-plugin-store writes, so a store the two apps take turns on
/// does not churn.
///
/// The store holds the sign-in, so on Unix only its owner may read it.
fn write_owner_only(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        // A leftover temp file would keep its old mode if it were reopened.
        let _ = std::fs::remove_file(path);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

/// Written to a sibling temp file and renamed, so a crash mid-write cannot
/// leave a half-written store behind (the Tauri app would refuse to parse it,
/// and the user would lose every setting).
fn write_store(path: &std::path::Path, store: &Value) -> bool {
    let bytes = match serde_json::to_vec_pretty(store) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::error!("serializing the Tauri store: {error}");
            return false;
        }
    };

    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        tracing::warn!("creating the store directory: {error}");
        return false;
    }

    let temp = path.with_extension("gpui-tmp");
    if let Err(error) = write_owner_only(&temp, &bytes) {
        tracing::warn!("writing the Tauri store: {error}");
        let _ = std::fs::remove_file(&temp);
        return false;
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        tracing::warn!("replacing the Tauri store: {error}");
        let _ = std::fs::remove_file(&temp);
        return false;
    }
    true
}

// -- Typed reads ------------------------------------------------------------
//
// Field by field rather than `serde::Deserialize` on a struct: one setting
// written by a newer Tauri build with a value this enum does not know would
// fail a whole-struct deserialize and blank the entire page. Here it falls
// back to its default and every other row still shows the user's real value.

fn bool_at(map: &Map<String, Value>, key: &str, default: bool) -> bool {
    map.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn u32_at(map: &Map<String, Value>, key: &str, default: u32) -> u32 {
    map.get(key)
        .and_then(Value::as_u64)
        .map(|value| value as u32)
        .unwrap_or(default)
}

fn opt_u32_at(map: &Map<String, Value>, key: &str) -> Option<u32> {
    map.get(key)
        .and_then(Value::as_u64)
        .map(|value| value as u32)
}

fn opt_f32_at(map: &Map<String, Value>, key: &str) -> Option<f32> {
    map.get(key)
        .and_then(Value::as_f64)
        .map(|value| value as f32)
}

fn opt_string_at(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(Value::as_str)
        .map(|value| value.to_string())
}

fn string_at(map: &Map<String, Value>, key: &str, default: &str) -> String {
    opt_string_at(map, key).unwrap_or_else(|| default.to_string())
}

fn strings_at(map: &Map<String, Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(Value::as_str)
                .map(|value| value.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn enum_at<T: SettingsEnum>(map: &Map<String, Value>, key: &str) -> T {
    map.get(key)
        .and_then(Value::as_str)
        .and_then(T::from_json)
        .unwrap_or_default()
}

/// A string-valued setting with a fixed option list -- the shape every
/// `#[serde(rename_all = "camelCase")]` enum in
/// `apps/desktop/src-tauri/src/general_settings.rs` serializes to.
pub trait SettingsEnum: Sized + Default + Copy + PartialEq + 'static {
    const ALL: &'static [Self];
    fn from_json(value: &str) -> Option<Self>;
    fn as_json(self) -> &'static str;
}

macro_rules! settings_enum {
    (
        $(#[$meta:meta])*
        $name:ident {
            $($variant:ident = $json:literal;)+
        }
        default = $default:ident
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($variant,)+
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }

        impl SettingsEnum for $name {
            const ALL: &'static [Self] = &[$(Self::$variant,)+];

            fn from_json(value: &str) -> Option<Self> {
                match value {
                    $($json => Some(Self::$variant),)+
                    _ => None,
                }
            }

            fn as_json(self) -> &'static str {
                match self {
                    $(Self::$variant => $json,)+
                }
            }
        }
    };
}

settings_enum! {
    /// `AppTheme`. The previews are labelled System/Light/Dark in
    /// `AppearanceSection`.
    AppTheme {
        System = "system";
        Light = "light";
        Dark = "dark";
    }
    default = System
}

settings_enum! {
    /// `StudioRecordingQuality`, whose Rust default is `balanced`.
    StudioQuality {
        Compatibility = "compatibility";
        Balanced = "balanced";
        Ultra = "ultra";
    }
    default = Balanced
}

impl From<StudioQuality> for cap_recording::StudioQuality {
    fn from(quality: StudioQuality) -> Self {
        match quality {
            StudioQuality::Compatibility => Self::Compatibility,
            StudioQuality::Balanced => Self::Balanced,
            StudioQuality::Ultra => Self::Ultra,
        }
    }
}

type InstantResolutionTier = (u32, &'static str, fn() -> &'static str);

pub(crate) const INSTANT_RESOLUTION_TIERS: &[InstantResolutionTier] = &[
    (854, "480p", tr::settings::quality::instant::res_480p),
    (1280, "720p", tr::settings::quality::instant::res_720p),
    (1920, "1080p", tr::settings::quality::instant::res_1080p),
    (2560, "1440p", tr::settings::quality::instant::res_1440p),
    (3840, "4K", tr::settings::quality::instant::res_4k),
];

settings_enum! {
    /// `MainWindowRecordingStartBehaviour`. British spelling in both the JSON
    /// and the label, as shipped.
    MainWindowStartBehaviour {
        Close = "close";
        Minimise = "minimise";
    }
    default = Close
}

settings_enum! {
    /// How a window recording captures the picked window: the region of the
    /// screen it covers, or (Focused) the window by itself, centred by the
    /// picker and followed if it moves.
    WindowCaptureStyle {
        ScreenRegion = "screenRegion";
        FocusedWindow = "focusedWindow";
    }
    default = ScreenRegion
}

settings_enum! {
    /// `PostStudioRecordingBehaviour`.
    PostStudioBehaviour {
        OpenEditor = "openEditor";
        ShowOverlay = "showOverlay";
        DoNothing = "doNothing";
    }
    default = OpenEditor
}

settings_enum! {
    /// What a finished screenshot does next. GPUI-only: the Tauri app always
    /// opened the editor and never reads this key.
    PostScreenshotBehaviour {
        OpenEditor = "openEditor";
        Copy = "copy";
        CopyAndOpenEditor = "copyAndOpenEditor";
        Save = "save";
    }
    default = OpenEditor
}

settings_enum! {
    /// `PostDeletionBehaviour`.
    PostDeletionBehaviour {
        DoNothing = "doNothing";
        ReopenRecordingWindow = "reopenRecordingWindow";
    }
    default = DoNothing
}

settings_enum! {
    /// `UpdateChannel` from `src-tauri/src/updates.rs`.
    UpdateChannel {
        Stable = "stable";
        Nightly = "nightly";
    }
    default = Stable
}

settings_enum! {
    UpdateDownloadPolicy {
        Manual = "manual";
        Auto = "auto";
        Never = "never";
    }
    default = Manual
}

settings_enum! {
    EditorPreviewQuality {
        Quarter = "quarter";
        Half = "half";
        Full = "full";
    }
    default = Half
}

impl EditorPreviewQuality {
    pub fn scale(self) -> f32 {
        match self {
            Self::Full => 1.0,
            Self::Half => 0.65,
            Self::Quarter => 0.25,
        }
    }

    /// Every earlier build wrote the whole settings object, so a stored `half`
    /// without [`EDITOR_PREVIEW_QUALITY_CHOSEN_KEY`] is the old default, not a
    /// choice. Full and Quarter were only ever picked by hand.
    fn from_general(general: &Map<String, Value>) -> Self {
        let stored = general
            .get("editorPreviewQuality")
            .and_then(Value::as_str)
            .and_then(Self::from_json);
        match stored {
            Some(quality)
                if quality != Self::Half
                    || bool_at(general, EDITOR_PREVIEW_QUALITY_CHOSEN_KEY, false) =>
            {
                quality
            }
            _ => Self::for_this_machine(),
        }
    }

    /// Full on Apple Silicon, where the GPU draws it at no measurable cost,
    /// and Half elsewhere until Full is measured there. A renderer that fell
    /// back to (or was forced onto) a software adapter reads back every frame
    /// on the CPU, so it stays on Half too.
    pub fn for_this_machine() -> Self {
        let software = SOFTWARE_RENDERING.load(std::sync::atomic::Ordering::Acquire)
            || cap_rendering::force_software_wgpu_adapter();
        if cfg!(all(target_os = "macos", target_arch = "aarch64")) && !software {
            Self::Full
        } else {
            Self::Half
        }
    }

    /// Called with the shared render device's adapter, or `true` when no
    /// hardware device could be made.
    pub fn note_rendering_adapter(software: bool) {
        SOFTWARE_RENDERING.store(software, std::sync::atomic::Ordering::Release);
    }
}

static SOFTWARE_RENDERING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// One entry of `general_settings.excludedWindows` (`WindowExclusion`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WindowExclusion {
    pub bundle_identifier: Option<String>,
    pub owner_name: Option<String>,
    pub window_title: Option<String>,
}

impl WindowExclusion {
    fn from_json(value: &Value) -> Option<Self> {
        let map = value.as_object()?;
        let exclusion = Self {
            bundle_identifier: opt_string_at(map, "bundleIdentifier"),
            owner_name: opt_string_at(map, "ownerName"),
            window_title: opt_string_at(map, "windowTitle").map(current_window_title),
        };
        (exclusion != Self::default()).then_some(exclusion)
    }
}

/// `DEFAULT_EXCLUDED_WINDOW_TITLES` in `general_settings.rs`, which is what
/// the page's Reset button asks the backend for.
pub const DEFAULT_EXCLUDED_WINDOW_TITLES: &[&str] = &[
    "Vexil",
    "Vexil Settings",
    "Vexil Recording Controls",
    "Vexil Camera",
    "Vexil Window Capture Occluder",
    "Vexil Capture Area",
    "Vexil Mode Selection",
    "Vexil Recordings Overlay",
    "Vexil Teleprompter",
];

/// Rules saved by Cap name its windows by their old titles.
fn current_window_title(title: String) -> String {
    title
        .strip_prefix("Cap")
        .map(|rest| format!("{}{rest}", crate::branding::PRODUCT_NAME))
        .filter(|renamed| DEFAULT_EXCLUDED_WINDOW_TITLES.contains(&renamed.as_str()))
        .unwrap_or(title)
}

pub fn default_excluded_windows() -> Vec<WindowExclusion> {
    DEFAULT_EXCLUDED_WINDOW_TITLES
        .iter()
        .map(|title| WindowExclusion {
            bundle_identifier: None,
            owner_name: None,
            window_title: Some((*title).to_string()),
        })
        .collect()
}

/// `https://cap.so` -- `default_server_url()` in `general_settings.rs`, which
/// is also what `clientEnv.VITE_SERVER_URL` resolves to in a release build.
pub const DEFAULT_SERVER_URL: &str = "https://cap.so";

/// The `general_settings` section, as the General page reads it.
///
/// The defaults are `createDefaultGeneralSettings()` plus the per-row `??`
/// fallbacks in `general.tsx` -- i.e. what the shipping page *shows* for a key
/// that is not in the file. `enableNativeCameraPreview` disagrees with the
/// Rust struct's own `#[serde(default)]`; the page is the authority here
/// because this is a page.
#[derive(Debug, Clone, PartialEq)]
pub struct GeneralSettings {
    pub theme: AppTheme,
    /// `uiLanguage`: absent, `"system"`, or a catalog code such as `"fr"`. A
    /// GPUI-only key; the Tauri app keeps it as an unknown field.
    pub ui_language: Option<String>,
    pub hide_dock_icon: bool,
    pub hide_menu_bar_icon: bool,
    pub enable_notifications: bool,
    pub instant_mode_max_resolution: u32,
    pub instant_mode_auto_resolution: bool,
    pub disable_auto_open_links: bool,
    /// GPUI-only `showMainWindowAfterInstantRecording`: whether the main
    /// window comes back after an Instant recording whose link did not open.
    /// Kept as stored, absent included, so every reader resolves it the same
    /// way in [`Self::post_instant_behaviour`].
    pub show_main_window_after_instant: Option<bool>,
    pub studio_recording_quality: StudioQuality,
    pub studio_custom_video_bitrate: bool,
    pub studio_video_bitrate_mbps: Option<u32>,
    pub recording_countdown: Option<u32>,
    pub main_window_recording_start_behaviour: MainWindowStartBehaviour,
    pub window_capture_style: WindowCaptureStyle,
    pub hide_desktop_icons: bool,
    pub focus_center: bool,
    pub post_studio_recording_behaviour: PostStudioBehaviour,
    pub post_screenshot_behaviour: PostScreenshotBehaviour,
    pub capture_hdr_screenshots: bool,
    /// GPUI-only: a cancelled picker leaves the main window hidden unless it
    /// was on screen when the picker opened.
    pub keep_main_hidden_on_cancel: bool,
    /// GPUI-only: closing the last editor leaves the main window hidden.
    pub keep_main_hidden_after_editor: bool,
    pub post_deletion_behaviour: PostDeletionBehaviour,
    pub delete_instant_recordings_after_upload: bool,
    pub crash_recovery_recording: bool,
    pub custom_cursor_capture: bool,
    pub auto_zoom_on_clicks: bool,
    pub default_zoom_amount: Option<f32>,
    pub capture_keyboard_events: bool,
    pub macbook_notch_overlay: bool,
    /// GPUI-only `recordingMarkerSound`: a short cue when a marker is added
    /// during a Studio recording. Off by default, because a microphone or
    /// system audio capture can record the cue.
    pub recording_marker_sound: bool,
    /// GPUI-only `keepDrawingsOnScreen`: strokes drawn on screen while
    /// recording stay until cleared instead of fading out.
    pub keep_drawings: bool,
    pub max_fps: u32,
    pub max_fps_match_display: bool,
    pub recordings_path: Option<String>,
    /// Custom folders the library has been pointed at before. Not rendered by
    /// any page -- the recordings scan reads it, because
    /// `known_recordings_dirs` keeps listing recordings that were left behind
    /// in a folder the user has since switched away from.
    pub previous_recordings_paths: Vec<String>,
    pub default_project_name_template: Option<String>,
    pub excluded_windows: Vec<WindowExclusion>,
    pub update_channel: UpdateChannel,
    pub update_download_policy: UpdateDownloadPolicy,
    pub server_url: String,
    pub enable_telemetry: bool,
    pub editor_preview_quality: EditorPreviewQuality,
    /// How fast the editor preview plays. Preview only: export and the
    /// project never see it. Anything but one of the offered steps reads as 1x.
    pub editor_preview_speed: cap_editor::PreviewSpeed,
    /// Whether the editor's paused preview shows the enhanced frame. Preview
    /// only: exports use the export page's own option.
    pub editor_preview_enhance: bool,
    /// The Experimental page's two toggles. Both default false the way the
    /// page shows them (`!!settings.enableNativeCameraPreview` /
    /// `!!settings.outOfProcessMuxer` in experimental.tsx).
    pub enable_native_camera_preview: bool,
    pub out_of_process_muxer: bool,
    /// Not part of `general_settings` at all: the mic-confirmation toggle
    /// lives in the store's own `recording_start_safety` section
    /// (`RECORDING_START_SAFETY_DEFAULTS`), and the page renders it in the
    /// middle of the Recording card as if it were one of them.
    pub confirm_without_microphone: bool,
    /// Also outside `general_settings`: the `audio_enhancement` section's
    /// `enabledByDefault`, rendered in the Recording card next to it.
    pub studio_sound_by_default: bool,
}

pub const HIDE_DESKTOP_ICONS_KEY: &str = "hideDesktopIcons";
pub const CAPTURE_HDR_SCREENSHOTS_KEY: &str = "captureHdrScreenshots";
pub const INSTANT_MODE_AUTO_RESOLUTION_KEY: &str = "instantModeAutoResolution";
pub const SHOW_MAIN_WINDOW_AFTER_INSTANT_KEY: &str = "showMainWindowAfterInstantRecording";
pub const EDITOR_PREVIEW_SPEED_KEY: &str = "editorPreviewSpeed";
pub const EDITOR_PREVIEW_QUALITY_CHOSEN_KEY: &str = "editorPreviewQualityChosen";
pub const EDITOR_PREVIEW_ENHANCE_KEY: &str = "editorPreviewEnhance";

pub const RECORDING_MARKER_SOUND_KEY: &str = "recordingMarkerSound";
pub const KEEP_DRAWINGS_KEY: &str = "keepDrawingsOnScreen";
pub const MAX_FPS_MATCH_DISPLAY_KEY: &str = "maxFpsMatchDisplay";

pub const STUDIO_CUSTOM_VIDEO_BITRATE_KEY: &str = "studioCustomVideoBitrate";
pub const STUDIO_VIDEO_BITRATE_MBPS_KEY: &str = "studioVideoBitrateMbps";

/// The section names, so the write calls read as the store keys they are.
pub const GENERAL_SETTINGS: &str = "general_settings";
pub const RECORDING_START_SAFETY: &str = "recording_start_safety";

/// `audioEnhancementStore` (`apps/desktop/src/store.ts`): whether new Studio
/// recordings start with Studio Sound on. Defaults on; the editor's Audio tab
/// and the Recording settings card both write it.
pub const AUDIO_ENHANCEMENT: &str = "audio_enhancement";
pub const STUDIO_SOUND_BY_DEFAULT_KEY: &str = "enabledByDefault";

pub fn studio_sound_by_default() -> bool {
    bool_at(
        &store_section(AUDIO_ENHANCEMENT),
        STUDIO_SOUND_BY_DEFAULT_KEY,
        true,
    )
}

pub fn studio_sound_isolation() -> cap_project::VoiceIsolation {
    store_section(AUDIO_ENHANCEMENT)
        .get("isolation")
        .cloned()
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

pub fn set_studio_sound_isolation(isolation: cap_project::VoiceIsolation) -> bool {
    set_store_setting(
        AUDIO_ENHANCEMENT,
        "isolation",
        serde_json::to_value(isolation).unwrap(),
    )
}

pub fn set_studio_sound_defaults(enabled: bool, isolation: cap_project::VoiceIsolation) -> bool {
    let mut section = store_section(AUDIO_ENHANCEMENT);
    section.insert(STUDIO_SOUND_BY_DEFAULT_KEY.into(), Value::Bool(enabled));
    section.insert("isolation".into(), serde_json::to_value(isolation).unwrap());
    set_store_value(AUDIO_ENHANCEMENT, Value::Object(section))
}
/// `RecordingSettingsStore::KEY` (`src-tauri/src/recording_settings.rs:37`) --
/// the section the tray's mode picker reads and writes.
pub const RECORDING_SETTINGS: &str = "recording_settings";

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordingDeviceSettings {
    pub camera: Option<cap_recording::feeds::camera::CameraDeviceSettings>,
    pub microphone: Option<cap_recording::feeds::microphone::MicrophoneDeviceSettings>,
}

impl RecordingDeviceSettings {
    pub fn for_microphone(
        name: &str,
    ) -> Option<cap_recording::feeds::microphone::MicrophoneDeviceSettings> {
        store_section(RECORDING_SETTINGS)
            .get("microphoneDeviceSettings")?
            .get(name)
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordingInputSettings {
    pub camera_id: Option<cap_recording::feeds::camera::DeviceOrModelID>,
    pub microphone_name: Option<String>,
}

impl RecordingInputSettings {
    pub fn load() -> Self {
        let settings = store_section(RECORDING_SETTINGS);
        Self {
            camera_id: settings.get("cameraId").and_then(recording_camera_id),
            microphone_name: settings
                .get("micName")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
        }
    }
}

fn recording_camera_id(value: &Value) -> Option<cap_recording::feeds::camera::DeviceOrModelID> {
    use cap_recording::feeds::camera::DeviceOrModelID;

    let object = value.as_object()?;
    if object.len() != 1 {
        return None;
    }
    if let Some(id) = object.get("DeviceID").and_then(Value::as_str) {
        return (!id.is_empty()).then(|| DeviceOrModelID::DeviceID(id.to_string()));
    }
    let model = object.get("ModelID")?.as_str()?.to_string();
    cap_camera::ModelID::try_from(model)
        .ok()
        .map(DeviceOrModelID::ModelID)
}

pub const HIDE_MENU_BAR_ICON_KEY: &str = "hideMenuBarIcon";

impl Default for GeneralSettings {
    fn default() -> Self {
        Self::from_sections(&Map::new(), &Map::new(), &Map::new())
    }
}

impl GeneralSettings {
    /// What a drawn or generated zoom starts at in a project on the given
    /// auto zoom rules. Projects from before the rules changed keep 1.5x
    /// when no amount was chosen.
    pub fn zoom_amount_for(&self, auto_zoom_version: u32) -> f32 {
        self.default_zoom_amount.unwrap_or(
            if auto_zoom_version >= cap_project::auto_zoom::AUTO_ZOOM_VERSION {
                cap_project::auto_zoom::DEFAULT_AUTO_ZOOM_AMOUNT as f32
            } else {
                1.5
            },
        )
    }

    pub fn load() -> Self {
        let store = cached_store(&tauri_store_path()).unwrap_or_default();
        let empty = Map::new();
        let section = |name: &str| store.get(name).and_then(Value::as_object).unwrap_or(&empty);
        Self::from_sections(
            section(GENERAL_SETTINGS),
            section(RECORDING_START_SAFETY),
            section(AUDIO_ENHANCEMENT),
        )
    }

    fn from_sections(
        general: &Map<String, Value>,
        safety: &Map<String, Value>,
        audio_enhancement: &Map<String, Value>,
    ) -> Self {
        Self {
            theme: enum_at(general, "theme"),
            ui_language: opt_string_at(general, crate::i18n::SETTING_KEY),
            hide_dock_icon: bool_at(general, "hideDockIcon", false),
            hide_menu_bar_icon: bool_at(general, HIDE_MENU_BAR_ICON_KEY, false),
            enable_notifications: bool_at(general, "enableNotifications", true),
            instant_mode_max_resolution: general
                .get("instantModeMaxResolution")
                .and_then(Value::as_u64)
                .and_then(|saved| {
                    INSTANT_RESOLUTION_TIERS
                        .iter()
                        .find_map(|&(width, _, _)| (u64::from(width) == saved).then_some(width))
                })
                .unwrap_or(cap_recording::DEFAULT_INSTANT_MODE_MAX_RESOLUTION),
            instant_mode_auto_resolution: bool_at(general, INSTANT_MODE_AUTO_RESOLUTION_KEY, false),
            disable_auto_open_links: bool_at(general, "disableAutoOpenLinks", false),
            show_main_window_after_instant: general
                .get(SHOW_MAIN_WINDOW_AFTER_INSTANT_KEY)
                .and_then(Value::as_bool),
            studio_recording_quality: enum_at(general, "studioRecordingQuality"),
            studio_custom_video_bitrate: bool_at(general, STUDIO_CUSTOM_VIDEO_BITRATE_KEY, false),
            studio_video_bitrate_mbps: opt_u32_at(general, STUDIO_VIDEO_BITRATE_MBPS_KEY),
            recording_countdown: opt_u32_at(general, "recordingCountdown"),
            main_window_recording_start_behaviour: enum_at(
                general,
                "mainWindowRecordingStartBehaviour",
            ),
            window_capture_style: enum_at(general, "windowCaptureStyle"),
            hide_desktop_icons: bool_at(general, HIDE_DESKTOP_ICONS_KEY, false),
            focus_center: bool_at(general, "focusCenter", false),
            post_studio_recording_behaviour: enum_at(general, "postStudioRecordingBehaviour"),
            post_screenshot_behaviour: enum_at(general, "postScreenshotBehaviour"),
            capture_hdr_screenshots: bool_at(general, CAPTURE_HDR_SCREENSHOTS_KEY, false),
            keep_main_hidden_on_cancel: bool_at(general, "keepMainHiddenOnCancel", false),
            keep_main_hidden_after_editor: bool_at(general, "keepMainHiddenAfterEditor", false),
            post_deletion_behaviour: enum_at(general, "postDeletionBehaviour"),
            delete_instant_recordings_after_upload: bool_at(
                general,
                "deleteInstantRecordingsAfterUpload",
                false,
            ),
            crash_recovery_recording: bool_at(general, "crashRecoveryRecording", true),
            // The one snake_case key in the store: `#[serde(rename =
            // "custom_cursor_capture2")]` on `custom_cursor_capture`, which
            // is how the setting was re-defaulted without inheriting the old
            // key's values.
            custom_cursor_capture: bool_at(general, "custom_cursor_capture2", true),
            auto_zoom_on_clicks: bool_at(general, "autoZoomOnClicks", true),
            default_zoom_amount: opt_f32_at(general, "defaultZoomAmount"),
            capture_keyboard_events: bool_at(general, "captureKeyboardEvents", true),
            macbook_notch_overlay: bool_at(general, "macbookNotchOverlay", false),
            recording_marker_sound: bool_at(general, RECORDING_MARKER_SOUND_KEY, false),
            keep_drawings: bool_at(general, KEEP_DRAWINGS_KEY, false),
            max_fps: u32_at(general, "maxFps", 60),
            max_fps_match_display: bool_at(general, MAX_FPS_MATCH_DISPLAY_KEY, false),
            recordings_path: opt_string_at(general, "recordingsPath"),
            previous_recordings_paths: strings_at(general, "previousRecordingsPaths"),
            default_project_name_template: opt_string_at(general, "defaultProjectNameTemplate"),
            // Key absent -> the default exclusion list, matching the Rust
            // struct's `#[serde(default = "default_excluded_windows")]`. Key
            // present but empty means the user removed every entry.
            excluded_windows: general
                .get("excludedWindows")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(WindowExclusion::from_json)
                        .collect()
                })
                .unwrap_or_else(default_excluded_windows),
            update_channel: enum_at(general, "updateChannel"),
            update_download_policy: enum_at(general, "updateDownloadPolicy"),
            server_url: string_at(general, "serverUrl", DEFAULT_SERVER_URL),
            enable_telemetry: bool_at(general, "enableTelemetry", true),
            editor_preview_quality: EditorPreviewQuality::from_general(general),
            editor_preview_speed: general
                .get(EDITOR_PREVIEW_SPEED_KEY)
                .and_then(Value::as_f64)
                .and_then(cap_editor::PreviewSpeed::from_f64)
                .unwrap_or_default(),
            editor_preview_enhance: bool_at(general, EDITOR_PREVIEW_ENHANCE_KEY, false),
            enable_native_camera_preview: bool_at(general, "enableNativeCameraPreview", false),
            out_of_process_muxer: bool_at(general, "outOfProcessMuxer", false),
            confirm_without_microphone: bool_at(
                safety,
                "confirmBeforeRecordingWithoutMicrophone",
                true,
            ),
            studio_sound_by_default: bool_at(audio_enhancement, STUDIO_SOUND_BY_DEFAULT_KEY, true),
        }
    }
}

/// A v4 UUID from std's own entropy (`RandomState` is randomly seeded per
/// thread) -- no `uuid`/`rand` dependency for two identifiers a year.
pub fn new_uuid_v4() -> String {
    use std::hash::{BuildHasher, Hasher};

    let word = |salt: u64| {
        let mut hasher = std::hash::RandomState::new().build_hasher();
        hasher.write_u64(salt);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0),
        );
        hasher.finish()
    };
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&word(0x9e37_79b9).to_le_bytes());
    bytes[8..].copy_from_slice(&word(0x85eb_ca6b).to_le_bytes());
    // Version 4, variant 10xx.
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_write_replaces_the_file_each_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.gpui-tmp");
        write_owner_only(&path, b"first").unwrap();
        write_owner_only(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn tests_never_reach_the_real_cap_profile() {
        if std::env::var("CAP_GPUI_APP_DATA_DIR").is_ok_and(|dir| !dir.trim().is_empty()) {
            return;
        }
        assert!(app_data_dir().starts_with(std::env::temp_dir()));
        assert!(
            tauri_store_path().starts_with(std::env::temp_dir())
                || TEST_TAURI_STORE_PATH.with(|path| path.borrow().is_some())
        );
    }

    struct TempStore {
        path: PathBuf,
    }

    impl TempStore {
        fn new(name: &str, contents: Option<&str>) -> Self {
            let path = std::env::temp_dir()
                .join(format!("cap-gpui-store-test-{}-{name}", std::process::id()));
            match contents {
                Some(contents) => std::fs::write(&path, contents).unwrap(),
                None => {
                    let _ = std::fs::remove_file(&path);
                }
            }
            TEST_TAURI_STORE_PATH.with(|current| {
                assert!(current.borrow().is_none());
                *current.borrow_mut() = Some(path.clone());
            });
            Self { path }
        }

        fn read(&self) -> Value {
            serde_json::from_slice(&std::fs::read(&self.path).unwrap()).unwrap()
        }
    }

    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            TEST_TAURI_STORE_PATH.with(|current| *current.borrow_mut() = None);
        }
    }

    fn load_general_settings_separately() -> GeneralSettings {
        GeneralSettings::from_sections(
            &store_section(GENERAL_SETTINGS),
            &store_section(RECORDING_START_SAFETY),
            &store_section(AUDIO_ENHANCEMENT),
        )
    }

    #[test]
    fn general_settings_load_matches_separate_section_reads() {
        for contents in [
            None,
            Some("invalid json"),
            Some("[]"),
            Some(r#"{"general_settings":["wrong shape"],"audio_enhancement":null}"#),
            Some(
                r#"{"general_settings":{"theme":"dark","maxFps":24},"recording_start_safety":{"confirmBeforeRecordingWithoutMicrophone":false},"audio_enhancement":{"enabledByDefault":false}}"#,
            ),
        ] {
            let _store = TempStore::new("general-settings-load", contents);
            assert_eq!(GeneralSettings::load(), load_general_settings_separately());
        }
    }

    fn backdate(path: &Path, modified: SystemTime) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    fn seconds_ago(seconds: u64) -> SystemTime {
        SystemTime::now()
            .checked_sub(Duration::from_secs(seconds))
            .unwrap()
    }

    #[test]
    #[ignore]
    fn benchmark_cached_store_section_reads() {
        use std::{hint::black_box, time::Instant};

        let config = crate::presets::preset_config(&cap_project::ProjectConfiguration::default());
        let contents = serde_json::to_string_pretty(&serde_json::json!({
            "general_settings": {"theme": "dark", "maxFps": 60, "hasCompletedStartup": true},
            "recording_start_safety": {"confirmBeforeRecordingWithoutMicrophone": false},
            "audio_enhancement": {"enabledByDefault": true},
            "auth": {
                "secret": {"api_key": "k".repeat(64)},
                "plan": {"upgraded": true, "manual": false},
                "organizations": [{"id": "1", "name": "One"}, {"id": "2", "name": "Two"}]
            },
            "presets": {"presets": [{"name": "Preset", "config": config}], "default": null},
            "teleprompter": {"script": "A recording script. ".repeat(60)}
        }))
        .unwrap();
        let store = TempStore::new("cache-benchmark", Some(&contents));
        backdate(&store.path, seconds_ago(60));
        let uncached = || {
            read_store(&tauri_store_path())
                .and_then(|mut store| store.remove("auth"))
                .and_then(|value| match value {
                    Value::Object(map) => Some(map),
                    _ => None,
                })
                .unwrap_or_default()
        };
        assert_eq!(uncached(), store_section("auth"));
        let measure = |read: &dyn Fn() -> Map<String, Value>| {
            let start = Instant::now();
            for _ in 0..1000 {
                black_box(read());
            }
            start.elapsed().as_secs_f64() * 1_000_000.0 / 1000.0
        };
        let mut before = Vec::new();
        let mut after = Vec::new();
        for _ in 0..9 {
            before.push(measure(&uncached));
            after.push(measure(&|| store_section("auth")));
        }
        before.sort_by(f64::total_cmp);
        after.sort_by(f64::total_cmp);
        eprintln!(
            "store_bytes={} uncached_median_us={:.3} cached_median_us={:.3} uncached_runs_us={before:?} cached_runs_us={after:?}",
            contents.len(),
            before[4],
            after[4]
        );
    }

    #[test]
    #[ignore]
    fn benchmark_general_settings_load() {
        use std::{hint::black_box, time::Instant};

        for preset_count in [0, 10, 50] {
            let config =
                crate::presets::preset_config(&cap_project::ProjectConfiguration::default());
            let presets: Vec<_> = (0..preset_count)
                .map(|index| serde_json::json!({"name": format!("Preset {index}"), "config": config}))
                .collect();
            let contents = serde_json::to_string_pretty(&serde_json::json!({
                "general_settings": {"theme": "dark", "maxFps": 60},
                "recording_start_safety": {"confirmBeforeRecordingWithoutMicrophone": false},
                "audio_enhancement": {"enabledByDefault": true},
                "presets": {"presets": presets, "default": null},
                "teleprompter": {"script": "A recording script. ".repeat(100)}
            }))
            .unwrap();
            let _store = TempStore::new("general-settings-benchmark", Some(&contents));
            assert_eq!(GeneralSettings::load(), load_general_settings_separately());
            let measure = |load: fn() -> GeneralSettings| {
                let start = Instant::now();
                for _ in 0..200 {
                    black_box(load());
                }
                start.elapsed().as_secs_f64() * 1_000_000.0 / 200.0
            };
            let mut separate = Vec::new();
            let mut current = Vec::new();
            for round in 0..9 {
                if round % 2 == 0 {
                    separate.push(measure(load_general_settings_separately));
                    current.push(measure(GeneralSettings::load));
                } else {
                    current.push(measure(GeneralSettings::load));
                    separate.push(measure(load_general_settings_separately));
                }
            }
            separate.sort_by(f64::total_cmp);
            current.sort_by(f64::total_cmp);
            eprintln!(
                "presets={preset_count} bytes={} separate_median_us={:.3} current_median_us={:.3} separate_runs_us={separate:?} current_runs_us={current:?}",
                contents.len(),
                separate[4],
                current[4]
            );
        }
    }

    #[test]
    fn section_updates_merge_into_disk_state_and_can_decline() {
        let store = TempStore::new(
            "section-update",
            Some(r#"{"auth":{"user_id":"a","plan":null},"general_settings":{"x":1}}"#),
        );

        assert!(update_store_section("auth", |auth| {
            auth.insert("organizations".into(), serde_json::json!([]));
            true
        }));
        let written = store.read();
        assert_eq!(written["auth"]["user_id"], "a");
        assert_eq!(written["auth"]["organizations"], serde_json::json!([]));
        assert_eq!(written["general_settings"]["x"], 1);

        assert!(!update_store_section("auth", |auth| {
            auth.insert("user_id".into(), "b".into());
            false
        }));
        assert_eq!(store.read()["auth"]["user_id"], "a");
    }

    #[test]
    fn notification_sounds_follow_tauri_settings_without_writing() {
        for (contents, enabled) in [
            (None, false),
            (Some("{}"), false),
            (Some("invalid json"), false),
            (Some(r#"{"general_settings":{}}"#), true),
            (
                Some(r#"{"general_settings":{"enableNotifications":false}}"#),
                false,
            ),
            (
                Some(r#"{"general_settings":{"enableNotifications":true}}"#),
                true,
            ),
        ] {
            let store = TempStore::new("notification-sounds", contents);
            assert_eq!(notification_sounds_enabled(), enabled);
            assert_eq!(
                std::fs::read_to_string(&store.path).ok().as_deref(),
                contents
            );
        }
    }

    #[test]
    fn recording_inputs_keep_saved_identity_without_device_enumeration() {
        let store = TempStore::new(
            "recording-inputs-absent-device",
            Some(
                r#"{"recording_settings":{"cameraId":{"DeviceID":"unplugged-camera"},"micName":"Unplugged microphone"}}"#,
            ),
        );
        let before = std::fs::read(&store.path).unwrap();
        let first = RecordingInputSettings::load();
        assert_eq!(
            first.microphone_name.as_deref(),
            Some("Unplugged microphone")
        );
        assert_eq!(
            first.camera_id,
            Some(cap_recording::feeds::camera::DeviceOrModelID::DeviceID(
                "unplugged-camera".into()
            ))
        );
        assert_eq!(RecordingInputSettings::load(), first);
        assert_eq!(std::fs::read(&store.path).unwrap(), before);
    }

    #[test]
    fn temporary_stores_are_thread_local_without_mutating_process_environment() {
        let original = std::env::var_os("CAP_GPUI_TAURI_STORE");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let workers = (0..4)
            .map(|index| {
                let barrier = barrier.clone();
                let original = original.clone();
                std::thread::spawn(move || {
                    let store = TempStore::new(&format!("thread-local-{index}"), None);
                    assert_eq!(super::tauri_store_path(), store.path);
                    assert!(super::set_store_setting(
                        GENERAL_SETTINGS,
                        "maxFps",
                        Value::from(24 + index)
                    ));
                    barrier.wait();
                    assert_eq!(GeneralSettings::load().max_fps, 24 + index);
                    assert_eq!(std::env::var_os("CAP_GPUI_TAURI_STORE"), original);
                })
            })
            .collect::<Vec<_>>();

        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(std::env::var_os("CAP_GPUI_TAURI_STORE"), original);
    }

    #[test]
    fn the_menu_bar_icon_shows_unless_hidden() {
        let store = TempStore::new(
            "menu-bar-icon",
            Some(r#"{"general_settings":{"hasCompletedStartup":true}}"#),
        );
        assert!(!GeneralSettings::load().hide_menu_bar_icon);
        assert!(super::set_store_setting(
            GENERAL_SETTINGS,
            HIDE_MENU_BAR_ICON_KEY,
            Value::Bool(true)
        ));
        assert!(GeneralSettings::load().hide_menu_bar_icon);
        assert_eq!(
            store.read()["general_settings"]["hasCompletedStartup"],
            Value::Bool(true)
        );
    }

    #[test]
    fn instant_auto_resolution_is_opt_in_and_preserves_the_maximum() {
        let store = TempStore::new(
            "instant-auto-resolution",
            Some(r#"{"general_settings":{"instantModeMaxResolution":2560}}"#),
        );
        assert!(!GeneralSettings::load().instant_mode_auto_resolution);
        for enabled in [true, false] {
            assert!(set_store_setting(
                GENERAL_SETTINGS,
                INSTANT_MODE_AUTO_RESOLUTION_KEY,
                Value::Bool(enabled)
            ));
            let reloaded = GeneralSettings::load();
            assert_eq!(reloaded.instant_mode_auto_resolution, enabled);
            assert_eq!(reloaded.instant_mode_max_resolution, 2560);
            assert_eq!(
                store.read()[GENERAL_SETTINGS]["instantModeAutoResolution"],
                enabled
            );
        }
    }

    #[test]
    fn ui_language_round_trips_without_touching_other_keys() {
        let store = TempStore::new(
            "ui-language",
            Some(
                r#"{"general_settings":{"theme":"dark","uiLanguage":"pt-BR","futureSetting":{"keep":[1]}}}"#,
            ),
        );
        assert_eq!(
            GeneralSettings::load().ui_language.as_deref(),
            Some("pt-BR")
        );
        assert!(super::set_store_setting(
            GENERAL_SETTINGS,
            crate::i18n::SETTING_KEY,
            Value::from("fr")
        ));
        let after = store.read();
        assert_eq!(after["general_settings"]["uiLanguage"], "fr");
        assert_eq!(after["general_settings"]["theme"], "dark");
        assert_eq!(
            after["general_settings"]["futureSetting"],
            serde_json::json!({ "keep": [1] })
        );
        assert_eq!(GeneralSettings::load().ui_language.as_deref(), Some("fr"));
    }

    /// A store that does not parse is someone's settings in a state we do not
    /// understand. Writing a fresh object over it would delete their auth
    /// token and every preset.
    #[test]
    fn a_corrupt_store_is_never_overwritten() {
        for contents in ["{ this is not json", r#"{"auth":"token""#, "null", "[]"] {
            let store = TempStore::new("corrupt", Some(contents));
            assert!(!super::set_store_setting(
                GENERAL_SETTINGS,
                "hideDockIcon",
                Value::Bool(true)
            ));
            assert_eq!(std::fs::read_to_string(&store.path).unwrap(), contents);
        }
    }

    /// Every value the page can read back has to survive the round trip, and
    /// an unknown enum value must degrade to that one row's default rather
    /// than blanking the page.
    #[test]
    fn typed_reads_match_the_store_shape() {
        let _store = TempStore::new(
            "typed-reads",
            Some(
                r#"{
  "general_settings": {
    "theme": "dark",
    "studioRecordingQuality": "ultra",
    "postDeletionBehaviour": "somethingFromTheFuture",
    "recordingCountdown": 5,
    "custom_cursor_capture2": false,
    "defaultZoomAmount": 2.5,
    "maxFps": 120,
    "serverUrl": "https://cap.example.com",
    "excludedWindows": [{ "bundleIdentifier": null, "ownerName": null, "windowTitle": "Cap" }]
  }
}"#,
            ),
        );

        let settings = GeneralSettings::load();
        assert_eq!(settings.theme, AppTheme::Dark);
        assert_eq!(settings.studio_recording_quality, StudioQuality::Ultra);
        // Unknown value -> this row's default, everything else intact.
        assert_eq!(
            settings.post_deletion_behaviour,
            PostDeletionBehaviour::DoNothing
        );
        assert_eq!(settings.recording_countdown, Some(5));
        assert!(!settings.custom_cursor_capture);
        assert_eq!(settings.default_zoom_amount, Some(2.5));
        assert_eq!(settings.max_fps, 120);
        assert_eq!(settings.server_url, "https://cap.example.com");
        assert_eq!(settings.excluded_windows.len(), 1);
        // Absent keys take the page's defaults, not the struct's zero values.
        assert!(settings.enable_notifications);
        assert!(settings.crash_recovery_recording);
        assert!(settings.confirm_without_microphone);
        assert!(settings.studio_sound_by_default);
        assert_eq!(settings.instant_mode_max_resolution, 1920);
        assert_eq!(GeneralSettings::default().zoom_amount_for(0), 1.5);
        assert!(GeneralSettings::default().auto_zoom_on_clicks);
        assert_eq!(settings.zoom_amount_for(0), 2.5);
    }

    /// An absent store is an empty one -- a fresh install must not be a write
    /// failure, and the file appears on the first change.
    #[test]
    fn a_missing_store_is_created() {
        let _store = TempStore::new("missing", None);

        assert_eq!(GeneralSettings::load(), GeneralSettings::default());
        assert!(super::set_store_setting(
            GENERAL_SETTINGS,
            "enableTelemetry",
            Value::Bool(false)
        ));
        assert!(!GeneralSettings::load().enable_telemetry);
    }

    #[test]
    fn bundled_resource_paths_follow_the_installed_executable() {
        let executable = std::path::Path::new("/Applications/Cap.app/Contents/MacOS/cap-gpui");
        let override_dir = std::path::Path::new("/tmp/cap-resources");

        assert_eq!(
            super::bundled_resource_dirs_for(Some(executable), Some(override_dir)),
            vec![
                override_dir.to_path_buf(),
                std::path::PathBuf::from("/Applications/Cap.app/Contents/Resources"),
                std::path::PathBuf::from("/Applications/Cap.app/Contents/MacOS/resources"),
                std::path::PathBuf::from("/Applications/Cap.app/Contents/MacOS"),
            ]
        );

        let executable = std::path::Path::new("/opt/cap/cap-gpui");
        assert_eq!(
            super::bundled_resource_dirs_for(Some(executable), None),
            vec![
                std::path::PathBuf::from("/opt/cap/resources"),
                std::path::PathBuf::from("/opt/cap"),
            ]
        );

        let executable = std::path::Path::new("/usr/bin/cap-gpui");
        assert_eq!(
            super::bundled_resource_dirs_for(Some(executable), None),
            vec![
                std::path::PathBuf::from("/usr/lib/cap"),
                std::path::PathBuf::from("/usr/lib/Cap"),
                std::path::PathBuf::from("/usr/bin/resources"),
                std::path::PathBuf::from("/usr/bin"),
            ]
        );
    }

    #[test]
    fn bundled_resources_resolve_in_the_linux_package_layout() {
        let root = tempfile::tempdir().unwrap();
        let executable = root.path().join("usr/bin/Cap");
        std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
        std::fs::write(&executable, b"").unwrap();
        std::fs::create_dir_all(root.path().join("usr/lib/Cap/assets/backgrounds/macOS")).unwrap();

        assert!(
            super::bundled_resource_dirs_for(Some(&executable), None)
                .iter()
                .any(|directory| directory.join("assets/backgrounds").is_dir()),
            "no resource directory holds the packaged backgrounds"
        );
    }

    #[test]
    fn hiding_desktop_icons_in_recordings_is_opt_in_and_independent_of_screenshots() {
        let store = TempStore::new(
            "hide-desktop-icons-in-recordings",
            Some(
                r#"{"general_settings":{"hideDesktopIconsWhileCapturing":true,"excludedWindows":[]}}"#,
            ),
        );
        assert!(!GeneralSettings::load().hide_desktop_icons);
        for enabled in [true, false] {
            assert!(set_store_setting(
                GENERAL_SETTINGS,
                HIDE_DESKTOP_ICONS_KEY,
                Value::Bool(enabled)
            ));
            let saved = store.read();
            assert_eq!(saved[GENERAL_SETTINGS]["hideDesktopIcons"], enabled);
            assert_eq!(
                saved[GENERAL_SETTINGS]["hideDesktopIconsWhileCapturing"],
                true
            );
            let settings = GeneralSettings::load();
            assert_eq!(settings.hide_desktop_icons, enabled);
            assert!(settings.excluded_windows.is_empty());
        }
    }

    #[test]
    fn hdr_screenshots_are_opt_in_and_persist_across_reloads() {
        let store = TempStore::new(
            "hdr-screenshots",
            Some(r#"{ "general_settings": { "postScreenshotBehaviour": "copy" } }"#),
        );
        assert!(!GeneralSettings::load().capture_hdr_screenshots);
        for enabled in [true, false] {
            assert!(set_store_setting(
                GENERAL_SETTINGS,
                CAPTURE_HDR_SCREENSHOTS_KEY,
                Value::Bool(enabled)
            ));
            assert_eq!(
                store.read()[GENERAL_SETTINGS]["captureHdrScreenshots"],
                enabled
            );
            let settings = GeneralSettings::load();
            assert_eq!(settings.capture_hdr_screenshots, enabled);
            assert_eq!(
                settings.post_screenshot_behaviour,
                PostScreenshotBehaviour::Copy
            );
        }
    }

    #[test]
    fn uuids_are_v4_shaped_and_distinct() {
        let a = new_uuid_v4();
        let b = new_uuid_v4();
        assert_ne!(a, b);
        assert_eq!(a.len(), 36);
        assert_eq!(a.as_bytes()[14], b'4');
        assert!(matches!(a.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    }

    #[test]
    fn editor_preview_quality_defaults_per_machine_until_chosen() {
        let read = |quality: Option<&str>, chosen: Option<bool>| {
            let mut general = Map::new();
            if let Some(quality) = quality {
                general.insert("editorPreviewQuality".to_string(), Value::from(quality));
            }
            if let Some(chosen) = chosen {
                general.insert(
                    EDITOR_PREVIEW_QUALITY_CHOSEN_KEY.to_string(),
                    Value::from(chosen),
                );
            }
            GeneralSettings::from_sections(&general, &Map::new(), &Map::new())
                .editor_preview_quality
        };
        let machine = EditorPreviewQuality::for_this_machine();
        if cfg!(all(target_os = "macos", target_arch = "aarch64"))
            && !cap_rendering::force_software_wgpu_adapter()
        {
            assert_eq!(machine, EditorPreviewQuality::Full);
        }
        if cfg!(target_os = "linux") {
            assert_eq!(machine, EditorPreviewQuality::Half);
        }
        assert_eq!(read(None, None), machine);
        assert_eq!(read(Some("half"), None), machine);
        assert_eq!(read(Some("half"), Some(false)), machine);
        assert_eq!(read(Some("bogus"), Some(true)), machine);
        assert_eq!(read(Some("half"), Some(true)), EditorPreviewQuality::Half);
        assert_eq!(read(Some("full"), None), EditorPreviewQuality::Full);
        assert_eq!(read(Some("quarter"), None), EditorPreviewQuality::Quarter);
        assert_eq!(read(Some("full"), Some(true)), EditorPreviewQuality::Full);
    }

    #[test]
    fn choosing_half_keeps_it_over_the_machine_default() {
        let store = TempStore::new(
            "preview-quality",
            Some(r#"{ "general_settings": { "editorPreviewQuality": "half", "theme": "dark" } }"#),
        );
        assert_eq!(
            GeneralSettings::load().editor_preview_quality,
            EditorPreviewQuality::for_this_machine()
        );
        assert!(set_editor_preview_quality(EditorPreviewQuality::Half));
        let written = store.read();
        assert_eq!(written["general_settings"]["editorPreviewQuality"], "half");
        assert_eq!(
            written["general_settings"][EDITOR_PREVIEW_QUALITY_CHOSEN_KEY],
            true
        );
        assert_eq!(written["general_settings"]["theme"], "dark");
        assert_eq!(
            GeneralSettings::load().editor_preview_quality,
            EditorPreviewQuality::Half
        );
    }

    #[test]
    fn editor_preview_speed_reads_offered_steps_and_falls_back_to_normal() {
        let read = |value: Option<Value>| {
            let mut general = Map::new();
            if let Some(value) = value {
                general.insert(EDITOR_PREVIEW_SPEED_KEY.to_string(), value);
            }
            GeneralSettings::from_sections(&general, &Map::new(), &Map::new())
                .editor_preview_speed
                .as_f64()
        };
        assert_eq!(read(None), 1.0);
        for speed in cap_editor::PreviewSpeed::ALL {
            assert_eq!(
                read(Some(serde_json::json!(speed.as_f64()))),
                speed.as_f64()
            );
        }
        assert_eq!(read(Some(serde_json::json!(2))), 2.0);
        assert_eq!(read(Some(serde_json::json!(2.5))), 1.0);
        assert_eq!(read(Some(serde_json::json!(-1))), 1.0);
        assert_eq!(read(Some(serde_json::json!("2"))), 1.0);
        assert_eq!(read(Some(Value::Null)), 1.0);
    }

    /// Key absent -> the default exclusion list (the Rust struct's serde
    /// default); key present but empty -> the user cleared every entry.
    #[test]
    fn excluded_windows_default_only_when_key_is_absent() {
        let absent = GeneralSettings::from_sections(&Map::new(), &Map::new(), &Map::new());
        assert_eq!(absent.excluded_windows, default_excluded_windows());
        assert!(
            absent
                .excluded_windows
                .iter()
                .any(|e| e.window_title.as_deref() == Some("Vexil Camera"))
        );

        let mut general = Map::new();
        general.insert("excludedWindows".to_string(), Value::Array(Vec::new()));
        let cleared = GeneralSettings::from_sections(&general, &Map::new(), &Map::new());
        assert!(cleared.excluded_windows.is_empty());
    }
}
