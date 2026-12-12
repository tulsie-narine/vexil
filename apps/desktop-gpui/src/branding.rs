use std::path::{Path, PathBuf};

pub const PRODUCT_NAME: &str = "Vexil";
pub const IDENTIFIER: &str = "com.vexil.app";
pub const LEGACY_IDENTIFIER: &str = "so.cap.desktop";
pub const PROJECT_EXTENSION: &str = "vexil";
pub const PROJECT_EXTENSIONS: [&str; 2] = [PROJECT_EXTENSION, "cap"];
pub const REPOSITORY_URL: &str = "https://github.com/tulsie-narine/vexil";
pub const RELEASES_URL: &str = "https://github.com/tulsie-narine/vexil/releases";
pub const ISSUES_URL: &str = "https://github.com/tulsie-narine/vexil/issues";

const ENV_PREFIX: &str = "VEXIL_";
const LEGACY_ENV_PREFIX: &str = "CAP_GPUI_";

pub fn is_project_extension(extension: &str) -> bool {
    PROJECT_EXTENSIONS.contains(&extension)
}

pub fn has_project_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| is_project_extension(&extension.to_ascii_lowercase()))
}

pub fn project_file_name(stem: &str) -> String {
    format!("{stem}.{PROJECT_EXTENSION}")
}

pub fn extension_label(bundle: &Path) -> String {
    let extension = bundle
        .extension()
        .and_then(|extension| extension.to_str())
        .filter(|extension| is_project_extension(extension))
        .unwrap_or(PROJECT_EXTENSION);
    format!(".{extension}")
}

/// Every switch is still read under its `CAP_GPUI_` name; a `VEXIL_` spelling
/// is copied over it before any thread starts, so the new name wins when both
/// are set.
pub fn adopt_environment() {
    let renamed = legacy_environment(std::env::vars_os());
    for (name, value) in renamed {
        unsafe {
            std::env::set_var(name, value);
        }
    }
}

fn legacy_environment(
    vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, std::ffi::OsString)> {
    vars.filter_map(|(name, value)| {
        let suffix = name.to_str()?.strip_prefix(ENV_PREFIX)?;
        (!suffix.is_empty()).then(|| (format!("{LEGACY_ENV_PREFIX}{suffix}"), value))
    })
    .collect()
}

pub fn migrate_legacy_data() -> Vec<String> {
    let mut notes = Vec::new();
    if cap_cli_install::app_data_override().is_some() {
        return notes;
    }
    let mut bases: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "windows")]
    bases.extend(std::env::var_os("APPDATA").map(PathBuf::from));
    #[cfg(target_os = "macos")]
    bases.extend(dirs::home_dir().map(|home| home.join("Library/Logs")));
    bases.extend(dirs::data_local_dir());
    bases.extend(dirs::data_dir());
    bases.sort();
    bases.dedup();
    for base in bases {
        migrate_legacy_dir(&base, &mut notes);
    }
    notes
}

#[derive(Debug, PartialEq)]
enum Migration {
    Skipped,
    Moved,
    Copied,
    Failed,
}

fn migrate_legacy_dir(base: &Path, notes: &mut Vec<String>) -> Migration {
    let legacy = base.join(LEGACY_IDENTIFIER);
    let current = base.join(IDENTIFIER);
    if current.exists() || !legacy.is_dir() {
        return Migration::Skipped;
    }
    match std::fs::rename(&legacy, &current) {
        Ok(()) => {
            notes.push(format!(
                "moved the Cap profile {} to {}",
                legacy.display(),
                current.display()
            ));
            return Migration::Moved;
        }
        Err(error) => notes.push(format!(
            "could not move the Cap profile {} ({error}); copying it instead",
            legacy.display()
        )),
    }
    let staging = base.join(format!("{IDENTIFIER}.migrating"));
    if staging.exists()
        && let Err(error) = std::fs::remove_dir_all(&staging)
    {
        notes.push(format!(
            "could not clear the unfinished copy {}: {error}",
            staging.display()
        ));
        return Migration::Failed;
    }
    let skipped = match copy_tree(&legacy, &staging) {
        Ok(skipped) => skipped,
        Err(error) => {
            notes.push(format!(
                "could not copy the Cap profile {}: {error}",
                legacy.display()
            ));
            let _ = std::fs::remove_dir_all(&staging);
            return Migration::Failed;
        }
    };
    for (path, error) in &skipped {
        notes.push(format!("left {} behind: {error}", path.display()));
    }
    match std::fs::rename(&staging, &current) {
        Ok(()) => {
            notes.push(format!(
                "copied the Cap profile {} to {}",
                legacy.display(),
                current.display()
            ));
            Migration::Copied
        }
        Err(error) => {
            notes.push(format!(
                "could not finish copying the Cap profile to {}: {error}",
                current.display()
            ));
            let _ = std::fs::remove_dir_all(&staging);
            Migration::Failed
        }
    }
}

/// A file another process holds open is skipped rather than failing the whole
/// copy, so a running Cap does not keep its own recordings from carrying over.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<Vec<(PathBuf, std::io::Error)>> {
    let mut skipped = Vec::new();
    let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((source, target)) = pending.pop() {
        std::fs::create_dir_all(&target)?;
        for entry in std::fs::read_dir(&source)? {
            let entry = entry?;
            let path = entry.path();
            let destination = target.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push((path, destination));
            } else if let Err(error) = std::fs::copy(&path, &destination) {
                skipped.push((path, error));
            }
        }
    }
    Ok(skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_bundles_take_either_extension() {
        assert!(has_project_extension(Path::new("/r/a.vexil")));
        assert!(has_project_extension(Path::new("/r/a.cap")));
        assert!(!has_project_extension(Path::new("/r/a.mp4")));
        assert!(!has_project_extension(Path::new("/r/a")));
        assert_eq!(project_file_name("Demo"), "Demo.vexil");
        assert_eq!(extension_label(Path::new("/r/a.cap")), ".cap");
        assert_eq!(extension_label(Path::new("/r/a.vexil")), ".vexil");
        assert_eq!(extension_label(Path::new("/r/Untitled")), ".vexil");
    }

    #[test]
    fn vexil_switches_map_onto_their_legacy_names() {
        let vars = [
            ("VEXIL_APP_DATA_DIR", "/p"),
            ("VEXIL_", "x"),
            ("CAP_GPUI_AUTO_EDITOR", "/a.cap"),
            ("PATH", "/bin"),
        ]
        .into_iter()
        .map(|(name, value)| (name.into(), value.into()));
        assert_eq!(
            legacy_environment(vars),
            [("CAP_GPUI_APP_DATA_DIR".to_string(), "/p".into())]
        );
    }

    #[test]
    fn a_legacy_profile_moves_to_the_new_identifier() {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join(LEGACY_IDENTIFIER);
        std::fs::create_dir_all(legacy.join("recordings/a.cap")).unwrap();
        std::fs::write(legacy.join("store"), "{}").unwrap();

        assert_eq!(migrate_legacy_dir(base.path(), &mut Vec::new()), Migration::Moved);
        let current = base.path().join(IDENTIFIER);
        assert!(current.join("recordings/a.cap").is_dir());
        assert_eq!(std::fs::read_to_string(current.join("store")).unwrap(), "{}");
        assert!(!legacy.exists());
        assert_eq!(migrate_legacy_dir(base.path(), &mut Vec::new()), Migration::Skipped);
    }

    #[test]
    fn an_existing_profile_is_never_replaced() {
        let base = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(base.path().join(LEGACY_IDENTIFIER)).unwrap();
        std::fs::create_dir_all(base.path().join(IDENTIFIER)).unwrap();

        assert_eq!(migrate_legacy_dir(base.path(), &mut Vec::new()), Migration::Skipped);
        assert!(base.path().join(LEGACY_IDENTIFIER).is_dir());
    }

    #[test]
    fn copying_keeps_the_legacy_profile_and_every_file() {
        let base = tempfile::tempdir().unwrap();
        let legacy = base.path().join(LEGACY_IDENTIFIER);
        std::fs::create_dir_all(legacy.join("screenshots/s.cap")).unwrap();
        std::fs::write(legacy.join("screenshots/s.cap/original.png"), "png").unwrap();
        let copy = base.path().join("copy");

        assert!(copy_tree(&legacy, &copy).unwrap().is_empty());
        assert_eq!(
            std::fs::read_to_string(copy.join("screenshots/s.cap/original.png")).unwrap(),
            "png"
        );
        assert!(legacy.join("screenshots/s.cap/original.png").is_file());
    }
}
