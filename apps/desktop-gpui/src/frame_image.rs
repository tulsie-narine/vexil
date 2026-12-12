use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use cap_export::ExporterBase;
use cap_project::{ProjectConfiguration, XY};
use gpui::{App, Task};
use image::RgbaImage;

use crate::i18n::tr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
}

impl Action {
    pub fn available() -> Vec<Self> {
        vec![Self::Copy]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Copy => tr::editor::window::frame_image::copy(),
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Copy => "c",
        }
    }

    pub fn for_keystroke(keystroke: &gpui::Keystroke) -> Option<Self> {
        let modifiers = keystroke.modifiers;
        let primary = if cfg!(target_os = "macos") {
            modifiers.platform && !modifiers.control
        } else {
            modifiers.control && !modifiers.platform
        };
        if !primary || !modifiers.shift || modifiers.alt || modifiers.function {
            return None;
        }
        let key = keystroke.key.to_ascii_lowercase();
        Self::available()
            .into_iter()
            .find(|action| action.key() == key)
    }

    pub fn keys_hint(self) -> String {
        let letter = self.key().to_ascii_uppercase();
        if cfg!(target_os = "macos") {
            format!("⇧⌘{letter}")
        } else {
            format!("Ctrl+Shift+{letter}")
        }
    }
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Each render builds its own decoders and GPU pipelines, so requests made
/// while one runs are dropped rather than queued.
pub struct Running(());

impl Running {
    pub fn start() -> Option<Self> {
        RUNNING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct StillSettings {
    pub project: ProjectConfiguration,
    pub fps: u32,
    pub resolution_base: XY<u32>,
    pub force_ffmpeg_decoder: bool,
}

pub fn render(
    project_path: PathBuf,
    settings: StillSettings,
    time: f64,
    cx: &mut App,
) -> Task<anyhow::Result<RgbaImage>> {
    gpui_tokio::Tokio::spawn_result(cx, async move {
        let started = std::time::Instant::now();
        let StillSettings {
            project,
            fps,
            resolution_base,
            force_ffmpeg_decoder,
        } = settings;
        let base = ExporterBase::builder(project_path)
            .with_config(project)
            .with_force_ffmpeg_decoder(force_ffmpeg_decoder)
            .keep_playback_audio()
            .build_video_only()
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let frame = cap_export::still::frame_at(time, fps, base.total_frames(fps));
        let image = base
            .render_still(frame, fps, resolution_base)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        tracing::info!(
            frame,
            fps,
            width = image.width(),
            height = image.height(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            "frame to image rendered"
        );
        Ok(image)
    })
}

/// Marked sRGB because that is what the renderer writes.
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, String> {
    let srgb = cap_gpui_kernels::image_meta::ImageMeta {
        dpi: None,
        colour: cap_gpui_kernels::image_meta::Colour::Srgb,
    };
    let mut bytes = Vec::new();
    cap_gpui_kernels::png::write_capture(
        &mut bytes,
        image.as_raw(),
        image.width(),
        image.height(),
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|error| error.to_string())?;
    Ok(cap_gpui_kernels::image_meta::tag_png(bytes, &srgb))
}

static LATEST_COPY: AtomicU64 = AtomicU64::new(0);

/// Claimed when the action starts, so a copy made while the frame renders
/// is not replaced by this older one.
pub fn begin_copy() -> u64 {
    LATEST_COPY.fetch_add(1, Ordering::AcqRel) + 1
}

fn is_latest_copy(copy: u64) -> bool {
    LATEST_COPY.load(Ordering::Acquire) == copy
}

pub fn copy(image: RgbaImage, copy: u64, cx: &mut App) -> Task<Result<bool, String>> {
    cx.spawn(async move |cx| {
        let png = cx
            .background_executor()
            .spawn(async move {
                encode_png(&image).and_then(crate::platform::prepare_clipboard_image)
            })
            .await?;
        if !is_latest_copy(copy) {
            return Ok(false);
        }
        cx.update(|cx| crate::platform::write_clipboard_image(png, cx))
            .map(|()| true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keystroke(text: &str) -> gpui::Keystroke {
        gpui::Keystroke::parse(text).unwrap()
    }

    #[test]
    fn copy_has_its_own_shortcut_and_plain_keys_do_nothing() {
        let primary = if cfg!(target_os = "macos") {
            "cmd"
        } else {
            "ctrl"
        };
        assert_eq!(
            Action::for_keystroke(&keystroke(&format!("{primary}-shift-c"))),
            Some(Action::Copy)
        );
        for text in ["c", "shift-c", "alt-shift-c"] {
            assert_eq!(Action::for_keystroke(&keystroke(text)), None, "{text}");
        }
        // Copy and cut keep their own meaning without Shift.
        assert_eq!(
            Action::for_keystroke(&keystroke(&format!("{primary}-c"))),
            None
        );
        assert_eq!(
            Action::for_keystroke(&keystroke(&format!("{primary}-alt-shift-c"))),
            None
        );
    }

    #[test]
    fn one_frame_at_a_time() {
        let first = Running::start().expect("nothing is running yet");
        assert!(Running::start().is_none());
        drop(first);
        assert!(Running::start().is_some());
    }

    #[test]
    fn a_newer_copy_supersedes_an_older_one() {
        let older = begin_copy();
        let newer = begin_copy();
        assert!(!is_latest_copy(older));
        assert!(is_latest_copy(newer));
    }

    #[test]
    fn translucent_frames_keep_their_alpha() {
        let image = RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 128]));
        let png = encode_png(&image).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(decoded.as_raw(), image.as_raw());
    }
}
