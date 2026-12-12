use crate::editor_color::PRESET_CUSTOM;
use cap_editor::AudioSegment;
use cap_project::{MagicWandState, ProjectConfiguration, TimelineSegment};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const TARGET_MEAN: f64 = 0.46;
const TARGET_RANGE: f64 = 0.85;
const MAX_FRAMES: usize = 24;
const MAX_BRIGHTNESS_CHANGE: f64 = 0.10;
const MAX_CONTRAST_CHANGE: f64 = 0.10;
const EXPOSURE_STEPS: u32 = 20;
const CONTRAST_STEPS: u32 = 20;
const MIN_FRAMES: usize = 3;

pub(crate) type ClipKey = (u32, f64, f64);

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ImageStats {
    histogram: [u64; 256],
    chroma_sum: f64,
    pixels: u64,
}

impl Default for ImageStats {
    fn default() -> Self {
        Self {
            histogram: [0; 256],
            chroma_sum: 0.0,
            pixels: 0,
        }
    }
}

impl ImageStats {
    pub(crate) fn accumulate(&mut self, bgra: &[u8], width: u32, height: u32) {
        let pixels = (width as usize).saturating_mul(height as usize);
        for &[b, g, r, _] in bgra.as_chunks::<4>().0.iter().take(pixels) {
            let luma = 0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b);
            self.histogram[luma.round().clamp(0.0, 255.0) as usize] += 1;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            self.chroma_sum += f64::from(max - min) / 255.0;
            self.pixels += 1;
        }
    }

    pub(crate) fn pixels(&self) -> u64 {
        self.pixels
    }

    fn chroma(&self) -> f64 {
        if self.pixels == 0 {
            0.0
        } else {
            self.chroma_sum / self.pixels as f64
        }
    }

    fn mean(&self) -> f64 {
        self.weighted(|value| value)
    }

    fn weighted(&self, map: impl Fn(f64) -> f64) -> f64 {
        if self.pixels == 0 {
            return 0.0;
        }
        let sum: f64 = self
            .histogram
            .iter()
            .enumerate()
            .map(|(bin, &count)| map(bin_value(bin)) * count as f64)
            .sum();
        sum / self.pixels as f64
    }

    fn percentile(&self, fraction: f64) -> f64 {
        let target = (fraction * self.pixels as f64).ceil().max(1.0) as u64;
        let mut seen = 0;
        for (bin, &count) in self.histogram.iter().enumerate() {
            seen += count;
            if seen >= target {
                return bin_value(bin);
            }
        }
        1.0
    }
}

fn bin_value(bin: usize) -> f64 {
    bin as f64 / 255.0
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AutoGrade {
    pub exposure_stops: f32,
    pub contrast: f32,
    pub saturation: f32,
}

fn map_value(value: f64, exposure: f64, contrast: f64) -> f64 {
    ((value * exposure.exp2()) - 0.5) * (1.0 + contrast) + 0.5
}

fn grade_cost(stats: &ImageStats, exposure: f64, contrast: f64, bounds: (f64, f64, f64)) -> f64 {
    let (p2, p98, ceiling) = bounds;
    let mean = stats.weighted(|value| map_value(value, exposure, contrast).clamp(0.0, 1.0));
    let clipped_high = stats.weighted(|value| {
        f64::from(u8::from(
            map_value(value, exposure, contrast) > 1.0 && value < 0.985,
        ))
    });
    let clipped_low = stats.weighted(|value| {
        f64::from(u8::from(
            map_value(value, exposure, contrast) < 0.0 && value > 0.015,
        ))
    });
    let range = map_value(p98, exposure, contrast).clamp(0.0, 1.0)
        - map_value(p2, exposure, contrast).clamp(0.0, 1.0);
    let dark = (TARGET_MEAN - mean).max(0.0);
    let bright = (mean - ceiling).max(0.0);
    4.0 * (dark * dark + bright * bright)
        + 8.0 * clipped_high
        + 4.0 * clipped_low
        + (TARGET_RANGE - range).max(0.0).powi(2)
        + 0.03 * exposure * exposure
        + 0.6 * contrast * contrast
}

pub(crate) fn solve_grade(stats: &ImageStats) -> Option<AutoGrade> {
    if stats.pixels == 0 {
        return None;
    }
    let bounds = (
        stats.percentile(0.02),
        stats.percentile(0.98),
        stats.mean().max(TARGET_MEAN),
    );
    let mut best = (0.0, 0.0, grade_cost(stats, 0.0, 0.0, bounds));
    let max_exposure = (1.0 + MAX_BRIGHTNESS_CHANGE).log2();
    for exposure_step in 0..=EXPOSURE_STEPS {
        let exposure =
            -max_exposure + 2.0 * max_exposure * f64::from(exposure_step) / f64::from(EXPOSURE_STEPS);
        for contrast_step in 0..=CONTRAST_STEPS {
            let contrast = -MAX_CONTRAST_CHANGE
                + 2.0 * MAX_CONTRAST_CHANGE * f64::from(contrast_step) / f64::from(CONTRAST_STEPS);
            let cost = grade_cost(stats, exposure, contrast, bounds);
            if cost < best.2 - 1e-9 {
                best = (exposure, contrast, cost);
            }
        }
    }
    let chroma = stats.chroma();
    let saturation = if chroma > 0.02 && chroma < 0.10 {
        ((0.14 - chroma) * 2.0).clamp(0.0, 0.2)
    } else {
        0.0
    };
    let grade = AutoGrade {
        exposure_stops: best.0 as f32,
        contrast: best.1 as f32,
        saturation: saturation as f32,
    };
    if grade.exposure_stops.abs() < 0.03 && grade.contrast.abs() < 0.02 && grade.saturation < 0.03 {
        None
    } else {
        Some(grade)
    }
}

pub(crate) fn clip_key(segment: &TimelineSegment) -> ClipKey {
    (segment.recording_clip, segment.start, segment.end)
}

pub(crate) fn apply_wand(
    project: &mut ProjectConfiguration,
    grade: Option<AutoGrade>,
    gains: &[(ClipKey, f32)],
) {
    if project.magic_wand.is_some() {
        remove_wand(project);
    }
    let screen_before = project.color_correction.screen.clone();
    if let Some(grade) = grade {
        let screen = &mut project.color_correction.screen;
        if screen.intensity.abs() < 1e-3 {
            screen.intensity = 1.0;
        }
        let intensity = screen.intensity;
        screen.exposure = (grade.exposure_stops / 1.5 / intensity).clamp(-1.0, 1.0);
        screen.contrast = (grade.contrast / intensity).clamp(-1.0, 1.0);
        screen.saturation = (grade.saturation / intensity).clamp(-1.0, 1.0);
        screen.preset = PRESET_CUSTOM.to_string();
    }
    if let Some(timeline) = project.timeline.as_mut() {
        for segment in &mut timeline.segments {
            let key = clip_key(segment);
            if let Some((_, gain)) = gains.iter().find(|(candidate, _)| *candidate == key) {
                segment.auto_gain_db = Some(*gain);
            }
        }
    }
    project.magic_wand = Some(MagicWandState {
        screen_before,
        screen_applied: project.color_correction.screen.clone(),
    });
}

pub(crate) fn remove_wand(project: &mut ProjectConfiguration) {
    if let Some(state) = project.magic_wand.take() {
        let screen = &mut project.color_correction.screen;
        if *screen == state.screen_applied {
            *screen = state.screen_before;
        } else {
            let (before, applied) = (&state.screen_before, &state.screen_applied);
            if screen.exposure == applied.exposure {
                screen.exposure = before.exposure;
            }
            if screen.contrast == applied.contrast {
                screen.contrast = before.contrast;
            }
            if screen.saturation == applied.saturation {
                screen.saturation = before.saturation;
            }
        }
    }
    if let Some(timeline) = project.timeline.as_mut() {
        for segment in &mut timeline.segments {
            segment.auto_gain_db = None;
        }
    }
}

pub(crate) fn sample_times(project: &ProjectConfiguration) -> Vec<(u32, f64)> {
    let Some(timeline) = project.timeline.as_ref() else {
        return Vec::new();
    };
    let mut times = Vec::new();
    for segment in &timeline.segments {
        let duration = segment.end - segment.start;
        if !duration.is_finite() || duration <= 0.0 {
            continue;
        }
        let count = ((duration / 10.0).ceil() as usize).clamp(2, 4);
        for index in 0..count {
            let fraction = (index as f64 + 0.5) / count as f64;
            times.push((segment.recording_clip, segment.start + fraction * duration));
        }
    }
    times.truncate(MAX_FRAMES);
    times
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct WandAnalysis {
    pub grade: Option<AutoGrade>,
    pub gains: Vec<(ClipKey, f32)>,
}

impl WandAnalysis {
    pub(crate) fn is_empty(&self) -> bool {
        self.grade.is_none() && self.gains.is_empty()
    }
}

pub(crate) fn analyze(
    project_path: &Path,
    project: &ProjectConfiguration,
    audio: Option<&[AudioSegment]>,
    cancel: &AtomicBool,
) -> WandAnalysis {
    let mut stats = ImageStats::default();
    let mut frames = 0;
    for (recording_clip, time) in sample_times(project) {
        if cancel.load(Ordering::Relaxed) {
            return WandAnalysis::default();
        }
        if let Ok((width, height, bgra)) =
            crate::editor_clips::decode_clip_frame_bgra(project_path, recording_clip, time)
        {
            stats.accumulate(&bgra, width, height);
            frames += 1;
        }
    }
    let grade = if frames >= MIN_FRAMES && stats.pixels() > 0 {
        solve_grade(&stats)
    } else {
        None
    };
    let mut gains = Vec::new();
    if let (Some(audio), Some(timeline)) = (audio, project.timeline.as_ref()) {
        for segment in &timeline.segments {
            let Some((lufs, peak)) =
                cap_editor::measure_clip_loudness(audio, project, segment, cancel)
            else {
                continue;
            };
            if let Some(gain) = cap_audio::auto_gain_db(lufs, peak) {
                gains.push((clip_key(segment), gain));
            }
        }
    }
    if cancel.load(Ordering::Relaxed) {
        return WandAnalysis::default();
    }
    WandAnalysis { grade, gains }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_project::{ColorCorrection, TimelineConfiguration};

    fn stats_from(values: &[(u8, usize)], chroma: u8) -> ImageStats {
        let mut bgra = Vec::new();
        for &(value, count) in values {
            for _ in 0..count {
                let r = value.saturating_add(chroma);
                bgra.extend_from_slice(&[value, value, r, 255]);
            }
        }
        let mut stats = ImageStats::default();
        let pixels = (bgra.len() / 4) as u32;
        stats.accumulate(&bgra, pixels, 1);
        stats
    }

    fn assert_in_ranges(grade: &AutoGrade) {
        let max_exposure = (1.0 + MAX_BRIGHTNESS_CHANGE).log2() as f32 + 1e-6;
        assert!((-max_exposure..=max_exposure).contains(&grade.exposure_stops));
        assert!((-0.1..=0.1 + 1e-6).contains(&grade.contrast));
        assert!((0.0..=0.2).contains(&grade.saturation));
    }

    fn project_with_clips() -> ProjectConfiguration {
        let mut project = ProjectConfiguration::default();
        let mut timeline: TimelineConfiguration =
            serde_json::from_value(serde_json::json!({ "segments": [], "zoomSegments": [] }))
                .unwrap();
        timeline.segments = vec![
            TimelineSegment {
                recording_clip: 0,
                timescale: 1.0,
                start: 0.0,
                end: 5.0,
                ..Default::default()
            },
            TimelineSegment {
                recording_clip: 1,
                timescale: 1.0,
                start: 2.0,
                end: 40.0,
                ..Default::default()
            },
        ];
        project.timeline = Some(timeline);
        project
    }

    fn grade() -> AutoGrade {
        AutoGrade {
            exposure_stops: 0.6,
            contrast: 0.1,
            saturation: 0.08,
        }
    }

    #[test]
    fn accumulate_reads_bgra_luma_and_chroma() {
        let mut stats = ImageStats::default();
        stats.accumulate(&[0, 0, 255, 255, 255, 255, 255, 255], 2, 1);
        assert_eq!(stats.pixels(), 2);
        assert_eq!(stats.histogram[54], 1);
        assert_eq!(stats.histogram[255], 1);
        assert!((stats.chroma() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn dark_footage_is_brightened_without_new_clipping() {
        let stats = stats_from(&[(20, 300), (45, 400), (70, 250), (110, 50)], 0);
        let grade = solve_grade(&stats).unwrap();
        assert!(grade.exposure_stops > 0.0);
        assert_in_ranges(&grade);
        let brightest = map_value(
            110.0 / 255.0,
            f64::from(grade.exposure_stops),
            f64::from(grade.contrast),
        );
        assert!(brightest <= 1.0);
    }

    #[test]
    fn white_ui_footage_is_left_alone() {
        let stats = stats_from(&[(245, 850), (30, 100), (128, 50)], 0);
        assert_eq!(solve_grade(&stats), None);
    }

    #[test]
    fn balanced_footage_is_left_alone() {
        let values: Vec<(u8, usize)> = (0..=255u8).map(|value| (value, 10)).collect();
        assert_eq!(solve_grade(&stats_from(&values, 0)), None);
    }

    #[test]
    fn flat_footage_gains_contrast() {
        let stats = stats_from(&[(95, 300), (115, 400), (140, 300)], 0);
        let grade = solve_grade(&stats).unwrap();
        assert!(grade.contrast > 0.0);
        assert_in_ranges(&grade);
    }

    #[test]
    fn muted_colors_gain_saturation_within_range() {
        let values: Vec<(u8, usize)> = (0..=230u8).map(|value| (value, 10)).collect();
        let grade = solve_grade(&stats_from(&values, 12)).unwrap();
        assert!(grade.saturation > 0.03);
        assert_in_ranges(&grade);
    }

    #[test]
    fn apply_scales_by_intensity_and_tags_custom() {
        let mut project = project_with_clips();
        apply_wand(&mut project, Some(grade()), &[]);
        let full = project.color_correction.screen.clone();
        assert_eq!(full.preset, PRESET_CUSTOM);
        assert!((full.exposure - 0.4).abs() < 1e-6);

        let mut project = project_with_clips();
        project.color_correction.screen.intensity = 0.5;
        apply_wand(&mut project, Some(grade()), &[]);
        let half = &project.color_correction.screen;
        assert!((half.exposure - full.exposure * 2.0).abs() < 1e-6);
        assert!((half.contrast - full.contrast * 2.0).abs() < 1e-6);
        assert!((half.saturation - full.saturation * 2.0).abs() < 1e-6);

        let mut project = project_with_clips();
        project.color_correction.screen.intensity = 0.0;
        apply_wand(&mut project, Some(grade()), &[]);
        assert_eq!(project.color_correction.screen.intensity, 1.0);
    }

    #[test]
    fn apply_then_remove_restores_the_original() {
        let mut project = project_with_clips();
        project.color_correction.screen.vignette = 0.2;
        project.timeline.as_mut().unwrap().segments[0].volume = Some(0.5);
        let original = serde_json::to_value(&project).unwrap();
        let key = clip_key(&project.timeline.as_ref().unwrap().segments[0]);
        apply_wand(&mut project, Some(grade()), &[(key, 4.0)]);
        assert!(project.magic_wand.is_some());
        assert_ne!(serde_json::to_value(&project).unwrap(), original);
        remove_wand(&mut project);
        assert_eq!(serde_json::to_value(&project).unwrap(), original);
    }

    #[test]
    fn remove_keeps_later_user_grade_changes() {
        let mut project = project_with_clips();
        apply_wand(&mut project, Some(grade()), &[]);
        project.color_correction.screen.vignette = 0.3;
        project.color_correction.screen.contrast = 0.5;
        remove_wand(&mut project);
        let screen = &project.color_correction.screen;
        assert_eq!(screen.vignette, 0.3);
        assert_eq!(screen.contrast, 0.5);
        assert_eq!(screen.exposure, ColorCorrection::default().exposure);
        assert_eq!(screen.saturation, ColorCorrection::default().saturation);
        assert_eq!(project.magic_wand, None);
    }

    #[test]
    fn gains_only_land_on_matching_clips() {
        let mut project = project_with_clips();
        let segments = &project.timeline.as_ref().unwrap().segments;
        let key = clip_key(&segments[1]);
        let stale = (0, 0.0, 4.0);
        apply_wand(&mut project, None, &[(key, -3.0), (stale, 6.0)]);
        let segments = &project.timeline.as_ref().unwrap().segments;
        assert_eq!(segments[0].auto_gain_db, None);
        assert_eq!(segments[1].auto_gain_db, Some(-3.0));
        assert_eq!(project.color_correction.screen, ColorCorrection::default());
        remove_wand(&mut project);
        let segments = &project.timeline.as_ref().unwrap().segments;
        assert_eq!(segments[1].auto_gain_db, None);
    }

    #[test]
    fn samples_two_to_four_frames_per_clip() {
        let times = sample_times(&project_with_clips());
        assert_eq!(times.len(), 6);
        assert_eq!(times[0], (0, 1.25));
        assert_eq!(times[1], (0, 3.75));
        assert!(
            times[2..]
                .iter()
                .all(|(clip, time)| *clip == 1 && (2.0..40.0).contains(time))
        );
    }
}
