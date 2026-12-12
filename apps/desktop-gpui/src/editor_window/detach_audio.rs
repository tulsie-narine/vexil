use super::*;

use cap_project::{AudioMeta, StudioRecordingMeta};

impl EditorWindow {
    pub(super) fn clip_detachable_audio(&self, index: usize) -> Vec<edits::DetachedAudio> {
        let Some(instance) = self.instance.as_ref() else {
            return Vec::new();
        };
        let Some(timeline) = self.project.timeline.as_ref() else {
            return Vec::new();
        };
        let Some(segment) = timeline.segments.get(index) else {
            return Vec::new();
        };
        let name = crate::editor_clips::display_name(&timeline.segments, index);
        let clip = segment.recording_clip as usize;
        let Some(studio) = instance.meta().studio_meta() else {
            return Vec::new();
        };
        let (display_start, tracks): (Option<f64>, Vec<(&AudioMeta, bool)>) = match studio {
            StudioRecordingMeta::SingleSegment { segment } => (
                segment.display.start_time,
                segment.audio.iter().map(|audio| (audio, true)).collect(),
            ),
            StudioRecordingMeta::MultipleSegments { inner } => {
                let Some(source) = inner.segments.get(clip) else {
                    return Vec::new();
                };
                (
                    source.display.start_time,
                    source
                        .mic
                        .iter()
                        .map(|audio| (audio, true))
                        .chain(source.usable_system_audio().map(|audio| (audio, false)))
                        .collect(),
                )
            }
        };
        let recordings = instance.recordings.segments.get(clip);
        tracks
            .into_iter()
            .map(|(audio, microphone)| {
                let offset = match (audio.start_time, display_start) {
                    (Some(audio), Some(display)) => audio - display,
                    _ => 0.0,
                };
                let duration = recordings.and_then(|recording| {
                    if microphone {
                        recording.mic.map(|mic| mic.duration)
                    } else {
                        recording.system_audio.map(|system| system.duration)
                    }
                });
                edits::DetachedAudio {
                    path: audio.path.as_str().to_string(),
                    name: if microphone {
                        name.clone()
                    } else {
                        tr::editor::window::clip_menu::detached_system_audio(name.clone())
                    },
                    offset,
                    duration,
                }
            })
            .collect()
    }

    pub(super) fn detach_video_audio(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.video_menu = None;
        let mut lane = None;
        let changed = self.edit(
            |timeline| {
                lane = edits::detach_video_audio(timeline, index);
                lane.is_some()
            },
            window,
            cx,
        );
        let Some(lane) = lane.filter(|_| changed) else {
            return;
        };
        self.finish_detach(lane, window, cx);
    }

    fn finish_detach(&mut self, lane: u32, window: &mut Window, cx: &mut Context<Self>) {
        let used = self
            .project
            .timeline
            .as_ref()
            .map_or(0, |timeline| edits::used_lane_count(&timeline.audio_segments));
        self.tracks.audio = self.tracks.audio.max(used);
        self.rebuild_timeline();
        self.reveal_audio_lane(lane);
        self.note_edit("detach-audio", Some(TrackKind::Audio));
        cx.notify();
        window.refresh();
    }

    pub(super) fn detach_clip_audio(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sources = self.clip_detachable_audio(index);
        let Some(at) = self.timeline.clips.get(index).map(|clip| clip.start) else {
            return;
        };
        if sources.is_empty() {
            return;
        }
        self.clip_speed = None;
        let mut lanes = Vec::new();
        let changed = self.edit(
            |timeline| {
                lanes = edits::detach_clip_audio(timeline, index, at, sources);
                !lanes.is_empty()
            },
            window,
            cx,
        );
        if let Some(lane) = lanes.first().copied().filter(|_| changed) {
            self.finish_detach(lane, window, cx);
        }
    }
}
