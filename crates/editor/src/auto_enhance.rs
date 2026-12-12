use crate::audio::{AudioSegment, clip_audio_offsets, clip_renderer_tracks, clip_track_samples};
use cap_audio::LoudnessMeter;
use cap_project::{ProjectConfiguration, TimelineSegment};
use std::sync::atomic::{AtomicBool, Ordering};

const SAMPLE_RATE: f64 = cap_audio::AudioData::SAMPLE_RATE as f64;
const BLOCK_FRAMES: usize = cap_audio::AudioData::SAMPLE_RATE as usize / 10;

pub fn measure_clip_loudness(
    segments: &[AudioSegment],
    project: &ProjectConfiguration,
    clip: &TimelineSegment,
    cancel: &AtomicBool,
) -> Option<(Option<f32>, f32)> {
    if project.audio.mute || project.audio.improve || clip.speed_audio_muted() {
        return None;
    }
    if !clip.start.is_finite() || !clip.end.is_finite() || clip.end <= clip.start {
        return None;
    }
    let segment = segments.get(clip.recording_clip as usize)?;
    if segment.tracks.is_empty() {
        return None;
    }
    let offsets = clip_audio_offsets(project, clip.recording_clip);
    let available = clip_track_samples(&segment.tracks, &offsets);
    let start = (clip.start.max(0.0) * SAMPLE_RATE).round() as usize;
    let end = ((clip.end * SAMPLE_RATE).round() as usize).min(available);
    if start >= end {
        return None;
    }
    let tracks = clip_renderer_tracks(&segment.tracks, project, &offsets);
    let mut meter = LoudnessMeter::new(2);
    let mut block = vec![0.0; BLOCK_FRAMES * 2];
    let mut cursor = start;
    while cursor < end {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        let frames = (end - cursor).min(BLOCK_FRAMES);
        block.fill(0.0);
        let rendered = cap_audio::render_audio(&tracks, cursor, frames, 0, &mut block);
        if rendered == 0 {
            break;
        }
        meter.push_interleaved(&block[..rendered * 2]);
        cursor += rendered;
    }
    Some((meter.integrated_lufs(), meter.peak_dbfs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioSegmentTrack;
    use cap_audio::{AudioData, StereoMode};
    use cap_project::ClipSpeedAudioMode;
    use std::sync::Arc;

    fn tone(seconds: usize, amplitudes: &[f32]) -> Vec<f32> {
        let rate = AudioData::SAMPLE_RATE as usize;
        let mut samples = Vec::with_capacity(seconds * rate * 2);
        for frame in 0..seconds * rate {
            let amplitude = amplitudes[frame / rate];
            let value =
                amplitude * (frame as f32 * 1_000.0 * std::f32::consts::TAU / rate as f32).sin();
            samples.push(value);
            samples.push(value);
        }
        samples
    }

    fn fixture(samples: Vec<f32>) -> Vec<AudioSegment> {
        vec![AudioSegment {
            tracks: vec![AudioSegmentTrack::new(
                Arc::new(AudioData::from_samples(samples, 2)),
                |_| 0.0,
                |_| StereoMode::Stereo,
                |_| 0.0,
            )],
        }]
    }

    fn clip(start: f64, end: f64) -> TimelineSegment {
        TimelineSegment {
            timescale: 1.0,
            start,
            end,
            ..Default::default()
        }
    }

    #[test]
    fn measures_only_the_clip_source_range() {
        let samples = tone(3, &[0.05, 0.4, 0.05]);
        let rate = AudioData::SAMPLE_RATE as usize;
        let mut reference = LoudnessMeter::new(2);
        reference.push_interleaved(&samples[rate * 2..rate * 4]);
        let expected = reference.integrated_lufs().unwrap();
        let segments = fixture(samples);
        let project = ProjectConfiguration::default();
        let cancel = AtomicBool::new(false);

        let (lufs, peak) =
            measure_clip_loudness(&segments, &project, &clip(1.0, 2.0), &cancel).unwrap();
        assert!((lufs.unwrap() - expected).abs() < 0.05);
        assert!((peak - reference.peak_dbfs()).abs() < 0.05);
        assert!((peak - 20.0 * 0.4f32.log10()).abs() < 0.1);

        let (quiet, _) =
            measure_clip_loudness(&segments, &project, &clip(0.0, 1.0), &cancel).unwrap();
        assert!(quiet.unwrap() < lufs.unwrap() - 15.0);
    }

    #[test]
    fn skips_muted_improved_speed_muted_and_cancelled_clips() {
        let segments = fixture(tone(1, &[0.2]));
        let cancel = AtomicBool::new(false);
        let mut project = ProjectConfiguration::default();
        project.audio.mute = true;
        assert!(measure_clip_loudness(&segments, &project, &clip(0.0, 1.0), &cancel).is_none());
        project.audio.mute = false;
        project.audio.improve = true;
        assert!(measure_clip_loudness(&segments, &project, &clip(0.0, 1.0), &cancel).is_none());
        project.audio.improve = false;
        let mut sped = clip(0.0, 1.0);
        sped.timescale = 2.0;
        sped.speed_audio_mode = Some(ClipSpeedAudioMode::Mute);
        assert!(measure_clip_loudness(&segments, &project, &sped, &cancel).is_none());
        assert!(measure_clip_loudness(&segments, &project, &clip(5.0, 6.0), &cancel).is_none());
        cancel.store(true, Ordering::Relaxed);
        assert!(measure_clip_loudness(&segments, &project, &clip(0.0, 1.0), &cancel).is_none());
    }
}
