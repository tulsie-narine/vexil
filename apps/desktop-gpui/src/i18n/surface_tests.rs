use super::*;

pub(super) const NEW_COMMON: &[&str] = &[
    "common.close",
    "common.go_back",
    "common.no",
    "common.yes",
];

pub(super) fn is_main_surface_key(key: &str) -> bool {
    ["main.", "controls.", "camera.", "onboarding."]
        .iter()
        .any(|prefix| key.starts_with(prefix))
        || NEW_COMMON.contains(&key)
}

#[test]
fn recovery_errors_name_the_folder_and_say_nothing_was_deleted() {
    let path = "/Users/me/Cap/recording.cap";
    assert_eq!(
        tr::main::recovery::error::nothing_saved(path),
        format!(
            "No video was saved before this recording stopped, so there is nothing to recover. Its files are still in {path}."
        )
    );
    assert_eq!(
        tr::main::recovery::error::rebuild_failed("concat failed", path),
        format!(
            "Vexil could not rebuild this recording (concat failed). Nothing was deleted, and the original files are in {path}."
        )
    );
    assert_eq!(
        tr::main::recovery::error::storage("No space left on device", path),
        format!(
            "There is not enough free space to recover this recording (No space left on device). Free up some space and press Recover again. Nothing was deleted, and the files are in {path}."
        )
    );
}
