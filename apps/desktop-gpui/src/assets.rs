//! Embedded assets.
//!
//! There are only a few dozen files, so they are baked in with `include_bytes!`
//! rather than pulling in `rust_embed` for a directory walk we can spell out by
//! hand. The [`AssetSource`] impl is load-bearing, not just tidy: gpui's `svg()`
//! element resolves every icon path through it, and an unregistered path fails
//! silently -- the element lays out at its declared size and draws nothing.

use std::borrow::Cow;

use gpui::{App, AssetSource, Result, SharedString};

/// Expands to `(path, bytes)` pairs rooted at `assets/`.
macro_rules! assets {
    ($dir:literal: $($name:literal),* $(,)?) => {
        &[$((
            concat!($dir, "/", $name),
            include_bytes!(concat!("../assets/", $dir, "/", $name)) as &[u8],
        )),*]
    };
}

/// Exactly the three faces the webview loads -- `unplugin-fonts` is configured
/// for `weights: [400, 500, 700]` (`packages/ui-solid/vite.js:31-33`) and
/// nothing else. Deliberately *not* four: there is no SemiBold here because
/// there is none over there, so a Tailwind `font-semibold` (600) finds no 600
/// face and CSS font-matching resolves it up to 700. Embedding a real 600 would
/// let this app render a weight the original cannot, which is how the two
/// drift apart.
const FONTS: &[(&str, &[u8])] = assets!("fonts":
    "Geist.ttf",
    "Geist-Medium.ttf",
    "Geist-Bold.ttf",
    // Adobe, SIL Open Font License 1.1 (the licence is embedded in the font).
    "SourceSerif4-Light.ttf",
);

/// Mostly Cap's own icon set, lifted from `packages/ui-solid/icons`. gpui
/// rasterises an SVG and keeps only its alpha, tinting the result with the
/// element's text colour, so these must be single-colour glyphs -- a full-colour
/// illustration would come out as a filled silhouette.
const ICONS: &[(&str, &[u8])] = assets!("icons":
    "app-window-mac.svg",
    "app-window.svg",
    "audio-lines.svg",
    "ban.svg",
    "globe.svg",
    "audio-on.svg",
    "camera.svg",
    "caret-down.svg",
    "captions.svg",
    "caption-close-windows.svg",
    "caption-maximize-windows.svg",
    "caption-minimize-windows.svg",
    "caption-restore-windows.svg",
    "circle.svg",
    "check.svg",
    "clapperboard.svg",
    "chevron-down.svg",
    "chevrons-up-down.svg",
    "crop.svg",
    "cursor.svg",
    "chevron-left.svg",
    "chevron-right.svg",
    "circle-plus.svg",
    "circle-x.svg",
    "flag.svg",
    "flag-filled.svg",
    "eye-off.svg",
    "flip-horizontal-2.svg",
    "focus.svg",
    "sparkles.svg",
    "folder.svg",
    "gear.svg",
    "hint-arrow-down.svg",
    "hint-arrow-left.svg",
    "hint-arrow-right.svg",
    "hint-arrow-up.svg",
    // The config sidebar's field glyphs. Four are Cap's own
    // (`packages/ui-solid/icons/{padding,corners,shadow,bg-blur}.svg`); the
    // rest of the background section's are Lucide, drawn here from the same
    // 24x24 originals `~icons/lucide/*` resolves to -- laptop (MacBook notch),
    // wind (motion blur), image-off (the "None" source tile). `shuffle` is the
    // gradient editor's own inline randomise glyph (`GradientEditor.tsx:237-253`),
    // which is Lucide `shuffle` with its paths spelled out in the TSX.
    "padding.svg",
    "corners.svg",
    "shadow.svg",
    "bg-blur.svg",
    "laptop.svg",
    "shuffle.svg",
    "image.svg",
    "info.svg",
    "keyboard.svg",
    "layers.svg",
    "layout.svg",
    "message-bubble.svg",
    "microphone.svg",
    "move-left.svg",
    "next.svg",
    // The timeline's track glyphs. `trackIcons` (`TL/index.tsx:70-80`) and
    // `getSceneIcon` (`TL/SceneTrack.tsx:80-96`) are Lucide, and the app has
    // no Cap equivalent for most of them, so these nine are the Lucide 24x24
    // originals: type, box-select (an alias of square-dashed since Lucide
    // 0.5xx), music, video, rotate-3d, clock, monitor, columns-2, panel-right.
    "box-select.svg",
    "columns-2.svg",
    // The Shape track's glyphs: Lucide's shapes, highlighter and a slash for
    // the line, plus a numbered circle for the step badge.
    "shapes.svg",
    "highlighter.svg",
    "slash.svg",
    "circle-number.svg",
    "monitor-outline.svg",
    "music.svg",
    "panel-right.svg",
    "rotate-3d.svg",
    "type.svg",
    "video.svg",
    "pause.svg",
    "play.svg",
    "plus.svg",
    "prev.svg",
    "redo.svg",
    "scissors.svg",
    "square.svg",
    "square-play.svg",
    "trash.svg",
    "triangle-alert.svg",
    "search.svg",
    "settings.svg",
    "undo.svg",
    "upload-arrow.svg",
    "x.svg",
    "x-mark.svg",
    // E5b's field glyphs: the rest of the sidebar's Lucide set, drawn from the
    // same 24x24 originals `~icons/lucide/*` resolves to. `ease-curve` stands
    // in for `~icons/hugeicons/ease-curve-control-points`, which is the one
    // non-Lucide glyph in the sidebar (Smooth Movement's header).
    "align-center.svg",
    "align-left.svg",
    "align-right.svg",
    "arrow-left-right.svg",
    "download.svg",
    "flip-vertical-2.svg",
    "mouse-pointer-2.svg",
    "mouse-pointer-ban.svg",
    "move.svg",
    "move-right.svg",
    "palette.svg",
    "refresh-cw.svg",
    "rotate-ccw.svg",
    "volume-x.svg",
    "sliders-horizontal.svg",
    "zoom-in.svg",
    "zoom-out.svg",
    // The settings Recordings page. `link` is Cap's own
    // (`packages/ui-solid/icons/link.svg`, which is Lucide's glyph); `import`
    // and `edit` are the Lucide 24x24 originals `~icons/lucide/*` resolves to;
    // `record-fill` and `warning-bold` are Phosphor's 256x256 originals, which
    // is what `IconPhRecordFill` / `IconPhWarningBold` are in `recordings.tsx`.
    "edit.svg",
    "copy.svg",
    "clipboard-paste.svg",
    // The remaining settings pages (`settings_pages.rs`). `circle-check` is
    // Cap's own (`packages/ui-solid/icons/circle-check.svg`, hotkeys.tsx's
    // IconCapCircleCheck); the rest are the Lucide 24x24 originals the pages'
    // `~icons/lucide/*` imports resolve to, except `google-drive`, which is
    // integrations/index.tsx's inline multi-colour logo flattened to one fill
    // (gpui's `svg()` keeps only the alpha).
    "circle-check.svg",
    // Pinned screenshots: the close, padlock and Drag me glyphs drawn to the
    // reference's measured shapes.
    // The screenshot editor's annotation toolbar, layers panel and header
    // (`AnnotationTools.tsx`, `LayersPanel.tsx`, `Header.tsx`). Lucide 24x24
    // originals, matching the `~icons/lucide/*` imports over there.
    "pencil.svg",
    "arrow-up-right.svg",
    "more-horizontal.svg",
    "save.svg",
    "grip-vertical.svg",
    "chevron-up.svg",
    "arrow-left.svg",
    "arrow-left-to-line.svg",
    "arrow-right-to-line.svg",
    "timeline-fit.svg",
    "list.svg",
    "timeline-mark-in.svg",
    "timeline-mark-out.svg",
    "timeline-range.svg",
    "folder-open.svg",
    // The documents window (`meetings_ui/documents`). Lucide 24x24 originals.
    // Meeting Mode's calendar sign-in rows (`meetings_ui/settings/accounts.rs`):
    // the Google and Microsoft marks, flattened to one fill.
    // The notes window's navigation and transcript panel.
);

pub struct Assets;

impl Assets {
    fn all() -> impl Iterator<Item = &'static (&'static str, &'static [u8])> {
        FONTS
            .iter()
            .chain(ICONS.iter())
    }
}

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(Self::all()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Self::all()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}

impl Assets {
    /// Register the embedded Geist faces with the text system.
    ///
    /// gpui resolves `.font_family("Geist")` against whatever the platform text
    /// system knows about, so this has to run before the first window renders or
    /// text silently falls back to the system UI font.
    pub fn load_fonts(&self, cx: &App) -> Result<()> {
        cx.text_system().add_fonts(
            FONTS
                .iter()
                .map(|(_, bytes)| Cow::Borrowed(*bytes))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every source file that draws icons; both directions of the asset checks
    /// scan the same list.
    const ICON_SOURCES: &[&str] = &[
        // Not a window: the Recents card's per-kind pill and fallback glyphs
        // are named on `MediaKind`, next to the `Recents.tsx` lines they come
        // from, so the table has to scan here too.
        include_str!("library.rs"),
        // System audio's cog and the recording settings popover it opens.
        include_str!("ui/start_pill.rs"),
        include_str!("editor_window.rs"),
        include_str!("editor_window/frame.rs"),
        include_str!("editor_window/scenes.rs"),
        include_str!("editor_window/markers.rs"),
        include_str!("editor_window/timeline_tools.rs"),
        include_str!("editor_window/enhance.rs"),
        include_str!("editor_window/magic_wand.rs"),
        // The timeline's nine track glyphs and its scene-mode icons are named
        // in the strip's own module, not in the window that hosts it.
        include_str!("editor_timeline.rs"),
        // The config sidebar's field glyphs and the background section's
        // source tiles, same split.
        include_str!("editor_sidebar.rs"),
        // The five later tabs, the colour-grade section and the eight segment
        // panels each name their own glyphs.
        include_str!("editor_tabs.rs"),
        // The cursor tab's style picker and ripple section live one directory
        // down, and the ripple field names its own glyph.
        include_str!("editor_sidebar/cursor.rs"),
        include_str!("editor_color.rs"),
        include_str!("editor_panels.rs"),
        // The crop dialog's ratio / Full / Reset glyphs and the chevron
        // between its two panes.
        include_str!("editor_crop.rs"),
        // The clips sidebar's cards, import menu and record modal.
        include_str!("editor_clips.rs"),
        // The export page's destination cards and share-status glyphs.
        include_str!("editor_export.rs"),
        include_str!("editor_audio_only.rs"),
        // The screenshot card and the preview beside it.
        // The screenshot editor's toolbar, popovers and zoom HUD; the
        // annotation module names the tool and layer glyphs.
        // The crop overlay's own ratio glyph.
        include_str!("editor_window/style_preset_ui.rs"),
        // `ui::SelectionHeader` names the check and the trash itself.
        include_str!("ui/selection_header.rs"),
        include_str!("ui/radio_cards.rs"),
        include_str!("ui/windows_caption.rs"),
        include_str!("ui/hint.rs"),
        include_str!("ui/select.rs"),
        // The onboarding window's welcome cards and permissions surface; the
        // per-permission row glyphs are named on `OSPermission::icon`.
        include_str!("permissions.rs"),
    ];

    /// Every icon a window asks for must be in the table. gpui draws
    /// nothing at all for a path it cannot resolve, and does not log, so a typo
    /// here is otherwise only visible by looking at the window.
    #[test]
    fn every_referenced_icon_is_embedded() {
        let source = ICON_SOURCES.concat();
        let source = source.as_str();

        let referenced: Vec<&str> = source
            .match_indices("\"icons/")
            .filter_map(|(start, _)| {
                let rest = &source[start + 1..];
                rest.split('"').next()
            })
            .filter(|path| path.ends_with(".svg"))
            .collect();

        assert!(
            !referenced.is_empty(),
            "found no icon references to check -- has main_window.rs stopped \
             spelling paths as string literals?"
        );

        let missing: Vec<&str> = referenced
            .into_iter()
            .filter(|path| Assets.load(path).unwrap().is_none())
            .collect();

        assert!(
            missing.is_empty(),
            "icons referenced but not embedded: {missing:?}"
        );
    }

    /// And the other direction: an icon that stopped being drawn during a
    /// refactor is dead weight in the binary, and nothing else would notice.
    #[test]
    fn every_embedded_icon_is_referenced() {
        let source = ICON_SOURCES.concat();
        let source = source.as_str();

        let unused: Vec<&str> = ICONS
            .iter()
            .map(|(path, _)| *path)
            .filter(|path| !source.contains(path))
            .collect();

        assert!(
            unused.is_empty(),
            "icons embedded but never drawn: {unused:?}"
        );
    }

    /// Same contract for the bitmaps, which `img()` resolves through the
    /// identical `AssetSource` path and fails just as silently.

    #[test]
    fn fonts_and_icons_resolve() {
        assert!(Assets.load("fonts/Geist.ttf").unwrap().is_some());
        assert!(Assets.load("icons/camera.svg").unwrap().is_some());
        assert!(Assets.load("icons/nope.svg").unwrap().is_none());
        assert_eq!(Assets.list("fonts").unwrap().len(), FONTS.len());
        assert_eq!(Assets.list("icons").unwrap().len(), ICONS.len());
    }
}
