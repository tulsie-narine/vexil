use super::*;

#[test]
fn english_is_the_default_locale() {
    assert_eq!(Locale::ALL[index()], Locale::En);
    assert_eq!(Locale::En.code(), "en");
    assert_eq!(Locale::from_code("en"), Some(Locale::En));
}

#[test]
fn english_matches_the_literals_it_replaced() {
    let app_name = crate::menus::APP_NAME;
    let pairs: &[(&str, String)] = &[
        (tr::common::add(), "Add".into()),
        (
            tr::editor::audio_only::body(),
            "This recording has no video. Export the sound as MP3 or WAV, or add visuals to turn it into a video.".into(),
        ),
        (tr::editor::audio_only::export_audio(), "Export audio".into()),
        (tr::editor::audio_only::make_video(), "Make it a video".into()),
        (tr::editor::audio_only::show_visuals(), "Show visuals".into()),
        (tr::editor::audio_only::size_large(), "Large".into()),
        (tr::editor::audio_only::size_medium(), "Medium".into()),
        (tr::editor::audio_only::size_small(), "Small".into()),
        (tr::editor::audio_only::style_bars(), "Bars".into()),
        (tr::editor::audio_only::style_circle(), "Circle".into()),
        (tr::editor::audio_only::style_wave(), "Wave".into()),
        (tr::editor::audio_only::title(), "Audio only".into()),
        (tr::editor::audio_only::visuals(), "Visuals".into()),
        (tr::common::cancel(), "Cancel".into()),
        (tr::common::ok(), "OK".into()),
        (tr::common::reset(), "Reset".into()),
        (tr::common::save(), "Save".into()),
        (tr::menu::app::about(), format!("About {app_name}")),
        (tr::menu::app::hide(), format!("Hide {app_name}")),
        (tr::menu::app::hide_others(), "Hide Others".into()),
        (tr::menu::app::quit(), format!("Quit {app_name}")),
        (tr::menu::app::services(), "Services".into()),
        (tr::menu::file::close_window(), "Close Window".into()),
        (tr::menu::file::open_file(), "Open File…".into()),
        (tr::menu::file::open_prompt(), "Open Recording".into()),
        (tr::menu::file::open_recent(), "Open Recent".into()),
        (tr::menu::file::import_media(), "Import Media…".into()),
        (tr::menu::file::new_blank_project(), "New Blank Project".into()),
        (tr::menu::file::title(), "File".into()),
        (tr::menu::edit::copy(), "Copy".into()),
        (tr::menu::edit::cut(), "Cut".into()),
        (tr::menu::edit::paste(), "Paste".into()),
        (tr::menu::edit::redo(), "Redo".into()),
        (tr::menu::edit::select_all(), "Select All".into()),
        (tr::menu::edit::title(), "Edit".into()),
        (tr::menu::edit::undo(), "Undo".into()),
        (
            tr::menu::view::enter_full_screen(),
            "Enter Full Screen".into(),
        ),
        (tr::menu::timeline::clear_range(), "Clear In and Out".into()),
        (tr::menu::timeline::delete_range(), "Delete Range".into()),
        (tr::menu::timeline::mark_in(), "Mark In".into()),
        (tr::menu::timeline::mark_out(), "Mark Out".into()),
        (tr::menu::timeline::select_tool(), "Select Range Tool".into()),
        (tr::menu::timeline::split(), "Split at Playhead".into()),
        (tr::menu::timeline::title(), "Timeline".into()),
        (tr::menu::timeline::trim_end(), "Trim End to Playhead".into()),
        (tr::menu::timeline::trim_start(), "Trim Start to Playhead".into()),
        (tr::menu::timeline::zoom_in(), "Zoom In".into()),
        (tr::menu::timeline::zoom_out(), "Zoom Out".into()),
        (tr::menu::timeline::zoom_to_fit(), "Zoom to Fit".into()),
        (tr::menu::view::title(), "View".into()),
        (tr::menu::window::close_window(), "Close Window".into()),
        (tr::menu::window::minimize(), "Minimize".into()),
        (tr::menu::window::title(), "Window".into()),
        (tr::menu::window::zoom(), "Zoom".into()),
        (tr::menu::help::title(), "Help".into()),
        (
            tr::menu::about::licensed(),
            "Licensed under AGPL-3.0".into(),
        ),
        (tr::menu::about::website(), "Website".into()),
        (tr::menu::about::commit(), "Commit".into()),
        (tr::menu::help::documentation(), "Documentation".into()),
        (tr::menu::help::faq(), "FAQ".into()),
        (tr::menu::help::self_hosting(), "Self-hosting".into()),
        (tr::menu::help::help_center(), "Help Center".into()),
        (tr::menu::help::system_status(), "System Status".into()),
        (tr::menu::help::discord(), "Join Discord Community".into()),
    ];
    for (translated, literal) in pairs {
        assert_eq!(*translated, literal.as_str());
    }
    let plain_keys = KEYS
        .iter()
        .filter(|key| {
            !super::surface_tests::is_main_surface_key(key)
                && !super::settings_surface_tests::is_settings_surface_key(key)
                && !super::dialogs_surface_tests::is_dialogs_surface_key(key)
                && !super::editor_panels_surface_tests::is_editor_panels_surface_key(key)
                && !super::editor_shell_surface_tests::is_editor_shell_surface_key(key)
                && !key.starts_with(super::messages::KEY_PREFIX)
                && !key.starts_with("screenshot_output.")
        })
        .count()
        // `menu.about.version` takes an argument.
        - 1;
    assert_eq!(
        pairs.len(),
        plain_keys,
        "every plain key has a literal above"
    );
}

#[test]
fn system_tags_resolve_to_catalogs() {
    for (tag, expected) in [
        ("en-US", Some(Locale::En)),
        ("en_GB.UTF-8", Some(Locale::En)),
        ("fr-CA", Some(Locale::Fr)),
        ("de_DE@euro", Some(Locale::De)),
        ("es-419", Some(Locale::Es)),
        ("hi-IN", Some(Locale::Hi)),
        ("ja-JP", Some(Locale::Ja)),
        ("JA", Some(Locale::Ja)),
        ("zh", Some(Locale::ZhCn)),
        ("zh-CN", Some(Locale::ZhCn)),
        ("zh-SG", Some(Locale::ZhCn)),
        ("zh-Hans", Some(Locale::ZhCn)),
        ("zh-Hans-HK", Some(Locale::ZhCn)),
        ("zh_CN.UTF-8", Some(Locale::ZhCn)),
        ("zh-Hant", None),
        ("zh-Hant-CN", None),
        ("zh-TW", None),
        ("zh-HK", None),
        ("pt-BR", None),
        ("C", None),
        ("", None),
    ] {
        assert_eq!(match_tag(tag), expected, "{tag:?}");
    }
}

#[test]
fn traditional_chinese_falls_through_to_the_next_language() {
    let tags = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
    assert_eq!(first_supported(tags(&["zh-Hant-TW", "ja-JP"])), Locale::Ja);
    assert_eq!(first_supported(tags(&["zh-Hant-TW"])), Locale::En);
    assert_eq!(first_supported(tags(&["pt-BR", "de-AT", "fr"])), Locale::De);
    assert_eq!(first_supported(Vec::new()), Locale::En);
}

#[test]
fn system_default_follows_the_system_language_and_a_choice_overrides_it() {
    assert_eq!(
        resolve_preference(Preference::System, || Locale::Ja),
        Locale::Ja
    );
    assert_eq!(
        resolve_preference(Preference::Fixed(Locale::De), || Locale::Ja),
        Locale::De
    );
}

#[test]
fn stored_preferences_round_trip_and_unknown_values_follow_the_system() {
    assert_eq!(Preference::from_setting(None), Preference::System);
    assert_eq!(Preference::from_setting(Some("system")), Preference::System);
    assert_eq!(Preference::from_setting(Some("pt-BR")), Preference::System);
    for locale in Locale::ALL {
        assert_eq!(
            Preference::from_setting(Some(locale.code())),
            Preference::Fixed(locale)
        );
    }
}

#[test]
fn picker_lists_endonyms_and_pseudo_only_in_debug_builds() {
    let endonyms: Vec<&str> = Locale::ALL.iter().map(|locale| locale.endonym()).collect();
    let mut expected = vec![
        "English",
        "简体中文",
        "日本語",
        "Français",
        "Español",
        "Deutsch",
        "हिन्दी",
    ];
    if cfg!(debug_assertions) {
        expected.push("Pseudo");
    }
    assert_eq!(endonyms, expected);
    assert_eq!(
        Locale::from_code("pseudo").is_some(),
        cfg!(debug_assertions)
    );
}

#[test]
fn only_cjk_and_devanagari_catalogs_change_the_font_cascade() {
    let first = |locale| {
        crate::theme::locale_font_fallbacks(locale)
            .map(|fallbacks| fallbacks.fallback_list().to_vec())
    };
    for locale in [Locale::En, Locale::Fr, Locale::Es, Locale::De] {
        assert_eq!(first(locale), None, "{locale:?}");
    }
    assert_eq!(
        first(Locale::Ja).unwrap(),
        ["Hiragino Sans", "Yu Gothic UI", "Noto Sans CJK JP"]
    );
    assert_eq!(
        first(Locale::ZhCn).unwrap(),
        ["PingFang SC", "Microsoft YaHei UI", "Noto Sans CJK SC"]
    );
    assert_eq!(
        first(Locale::Hi).unwrap(),
        ["Kohinoor Devanagari", "Nirmala UI", "Noto Sans Devanagari"]
    );
}

/// Geist has no CJK or Devanagari glyphs, so those clusters are sized the way
/// the system faces set them: ideographs and kana are one em, Devanagari
/// letters a little over half, vowel signs a third or nothing.
fn missing_glyph_width(cluster: &str, size: f32) -> f32 {
    cluster
        .chars()
        .map(|c| match c {
            '\u{0900}'..='\u{0902}'
            | '\u{093A}'
            | '\u{093C}'
            | '\u{0941}'..='\u{0948}'
            | '\u{094D}'
            | '\u{0951}'..='\u{0957}'
            | '\u{0962}'..='\u{0963}' => 0.,
            '\u{0903}'
            | '\u{093B}'
            | '\u{093E}'..='\u{0940}'
            | '\u{0949}'..='\u{094C}'
            | '\u{094E}'..='\u{094F}' => 0.34,
            '\u{0900}'..='\u{097F}' => 0.62,
            _ => 1.,
        })
        .sum::<f32>()
        * size
}

/// Every string with a `max_px` budget, in every catalog, measured with the
/// bundled Geist Medium (the widest weight these labels use). A translation
/// over 92% of the budget fails (the system UI font differs from Geist by a
/// few percent), unless English is already wider, which then is the limit.
#[test]
fn translations_fit_their_width_budgets() {
    use cosmic_text::{
        Attrs, Buffer, Family, FontSystem, Metrics, Shaping, Weight, fontdb::Database,
    };

    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let mut database = Database::new();
    for name in ["Geist.ttf", "Geist-Medium.ttf"] {
        database.load_font_data(std::fs::read(fonts.join(name)).unwrap());
    }
    let mut system = FontSystem::new_with_locale_and_db("en-US".into(), database);
    let attrs = Attrs::new()
        .family(Family::Name("Geist"))
        .weight(Weight::MEDIUM);

    let mut measure = |text: &str, size: f32| {
        let mut buffer = Buffer::new(&mut system, Metrics::new(size, size * 1.25));
        buffer.set_size(&mut system, None, None);
        buffer.set_text(&mut system, text, &attrs, Shaping::Advanced);
        buffer.shape_until_scroll(&mut system, false);
        buffer
            .layout_runs()
            .map(|run| {
                let mut width = 0.;
                let mut missing_cluster = None;
                for glyph in run.glyphs {
                    if glyph.glyph_id != 0 {
                        width += glyph.w;
                    } else if missing_cluster != Some((glyph.start, glyph.end)) {
                        // A shaped syllable can be several .notdef glyphs
                        // that all point at the same cluster.
                        missing_cluster = Some((glyph.start, glyph.end));
                        width += missing_glyph_width(&run.text[glyph.start..glyph.end], size);
                    }
                }
                width
            })
            .fold(0., f32::max)
    };

    let mut measured = 0;
    let mut failures = Vec::new();
    for fit in &FITS {
        // English is what ships today; where it already runs past 92% the
        // translations may not be any wider than it.
        let limit = (fit.max_px * 0.92).max(measure(fit.text[0], fit.size));
        for (locale, text) in Locale::ALL.iter().zip(fit.text).skip(1) {
            if locale.code() == "pseudo" {
                continue;
            }
            let width = measure(text, fit.size);
            measured += 1;
            if width > limit {
                failures.push(format!(
                    "{} `{}` {text:?}: {width:.1}px, limit {limit:.1}px of {}px",
                    locale.code(),
                    fit.key,
                    fit.max_px
                ));
            }
        }
    }
    assert!(measured > 0);
    assert!(
        failures.is_empty(),
        "over 92% of the width budget:\n{}",
        failures.join("\n")
    );
}

#[test]
fn english_messages_format_like_the_literals_they_replaced() {
    assert_eq!(tr::menu::about::version("0.7.0"), "Version 0.7.0");
}

#[test]
fn prompt_buttons_keep_their_roles() {
    assert_eq!(
        gpui::PromptButton::ok(tr::common::ok()),
        gpui::PromptButton::from("Ok")
    );
    assert_eq!(
        gpui::PromptButton::cancel(tr::common::cancel()),
        gpui::PromptButton::from("Cancel")
    );
}

#[test]
fn every_key_is_used_outside_the_catalog() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let i18n = src.join("i18n");
    let mut sources = String::new();
    let mut pending = vec![src];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if path != i18n {
                    pending.push(path);
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push_str(&std::fs::read_to_string(&path).unwrap());
                sources.push('\n');
            }
        }
    }
    sources.push_str(&std::fs::read_to_string(i18n.join("messages.rs")).unwrap());
    let unused: Vec<&str> = KEYS
        .iter()
        .copied()
        .filter(|key| {
            let accessor = format!("tr::{}", key.replace('.', "::"));
            !sources.match_indices(&accessor).any(|(at, _)| {
                sources[at + accessor.len()..]
                    .chars()
                    .next()
                    .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'))
            })
        })
        .collect();
    assert!(
        unused.is_empty(),
        "keys in locales/en.toml that no code reads: {unused:?}"
    );
}

#[test]
fn windows_force_ffmpeg_description_drops_the_parenthetical() {
    const CHILD: &str = "CAP_GPUI_TEST_FORCE_FFMPEG_DESCRIPTION";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "i18n::tests::windows_force_ffmpeg_description_drops_the_parenthetical",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env_remove(LOCALE_ENV)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    for (locale, expected) in [
        (Locale::De, "Hardware-Decoder überspringen"),
        (Locale::Es, "Omitir el decodificador por hardware"),
        (Locale::Fr, "Ignorer le décodeur matériel"),
        (Locale::Hi, "हार्डवेयर डिकोडर छोड़ें"),
        (Locale::Ja, "ハードウェアデコーダを使わない"),
        (Locale::ZhCn, "跳过硬件解码器"),
        (Locale::En, "Skip hardware decoder"),
    ] {
        let code = locale.code();
        init(Some(code));
        let windows = tr::editor::export::advanced::force_ffmpeg_description_windows();
        assert_eq!(windows, expected, "{code}");
        let parenthetical = tr::editor::export::advanced::force_ffmpeg_description()
            .strip_prefix(windows)
            .map(str::trim_start);
        assert!(
            parenthetical.is_some_and(|rest| {
                rest.starts_with(['(', '（']) && rest.ends_with([')', '）'])
            }),
            "{code}: {parenthetical:?}"
        );
    }
}
