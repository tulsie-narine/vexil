//! The About dialog text on Linux, where gpui draws no menu bar.

use crate::i18n::tr;

/// The About dialog's text: the version, then the lines the macOS About panel
/// shows under it.
pub(crate) fn about_message(version: &str) -> String {
    format!(
        "{}\n\nCopyright \u{a9} 2023-present Cap Software, Inc.\n{}",
        tr::menu::about::version(version),
        tr::menu::about::licensed(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn about_names_the_version_and_licence() {
        assert_eq!(
            about_message("0.7.0"),
            "Version 0.7.0\n\nCopyright \u{a9} 2023-present Cap Software, Inc.\nLicensed under AGPL-3.0"
        );
    }
}
