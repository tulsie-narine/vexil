use super::*;

/// Every key the settings surfaces own.
const PREFIXES: &[&str] = &["settings.feedback.", "settings.quality."];

pub(super) fn is_settings_surface_key(key: &str) -> bool {
    PREFIXES.iter().any(|prefix| key.starts_with(prefix))
}

#[test]
fn settings_surfaces_match_the_literals_they_replaced() {
    let pairs: &[(&str, &str)] = &[
        (
            tr::settings::quality::instant::res_480p(),
            "Smallest files for very slow connections.",
        ),
        (
            tr::settings::quality::instant::res_720p(),
            "Smaller files for slower connections.",
        ),
        (
            tr::settings::quality::instant::res_1080p(),
            "Sharp text at a practical upload size.",
        ),
        (
            tr::settings::quality::instant::res_1440p(),
            "Extra detail for large, high-resolution screens.",
        ),
        (
            tr::settings::quality::instant::res_4k(),
            "The most detail. Best on a fast connection.",
        ),
        (tr::settings::feedback::diagnostic::show_file(), "Show file"),
    ];
    for (translated, literal) in pairs {
        assert_eq!(translated, literal);
    }

    let plain_keys = KEYS
        .iter()
        .filter(|key| is_settings_surface_key(key))
        .count();
    assert_eq!(
        pairs.len(),
        plain_keys,
        "every plain key has a literal above"
    );
}
