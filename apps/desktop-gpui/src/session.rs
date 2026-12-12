//! The app-wide recording session: a gpui entity installed as a global. No
//! surface starts a recording any more, so it stays idle; the editor reads it
//! for the studio recording it may be preparing and for whether a capture
//! holds the microphone.

use gpui::{App, AppContext as _, Entity, Global};

use crate::recording;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StudioEditorPresentation<I = gpui::WindowId> {
    Opened(I),
    Dismissed,
}

impl<I: PartialEq> StudioEditorPresentation<I> {
    pub(crate) fn closed(&mut self, window: I) {
        if matches!(self, Self::Opened(current) if *current == window) {
            *self = Self::Dismissed;
        }
    }
}

#[derive(Clone)]
pub(crate) struct PreparingStudioEditor {
    pub(crate) project_path: std::path::PathBuf,
    pub(crate) finalization: recording::StudioFinalization,
    pub(crate) capture_stopped: bool,
    pub(crate) presentation: StudioEditorPresentation,
}

pub struct RecordingSession {
    pub phase: Phase,
    pub error: Option<String>,
    active_project_dir: Option<std::path::PathBuf>,
    preparing_studio_editor: Option<PreparingStudioEditor>,
}

struct SessionGlobal(Entity<RecordingSession>);
impl Global for SessionGlobal {}

impl RecordingSession {
    pub fn init(cx: &mut App) -> Entity<Self> {
        let session = cx.new(|_| Self {
            phase: Phase::Idle,
            error: None,
            active_project_dir: None,
            preparing_studio_editor: None,
        });
        cx.set_global(SessionGlobal(session.clone()));
        session
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<SessionGlobal>().0.clone()
    }

    /// True while a recording is in flight. Tolerates the global not being
    /// installed yet (reporting idle).
    pub fn recording_in_flight(cx: &App) -> bool {
        cx.has_global::<SessionGlobal>()
            && cx.global::<SessionGlobal>().0.read(cx).phase != Phase::Idle
    }

    pub fn active_project_dir(&self) -> Option<&std::path::Path> {
        self.active_project_dir.as_deref()
    }

    pub(crate) fn preparing_studio_editor(&self) -> Option<&PreparingStudioEditor> {
        self.preparing_studio_editor.as_ref()
    }

    pub(crate) fn preparing_studio_editor_mut(&mut self) -> Option<&mut PreparingStudioEditor> {
        self.preparing_studio_editor.as_mut()
    }

    #[cfg(target_os = "linux")]
    pub fn instant_cleanup_safe(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod studio_editor_presentation_tests {
    use super::*;

    #[test]
    fn explicit_reopening_retains_the_new_window_when_the_old_close_arrives() {
        let mut state = StudioEditorPresentation::Opened(1);
        state.closed(1);
        state = StudioEditorPresentation::Opened(2);
        state.closed(1);
        assert_eq!(state, StudioEditorPresentation::Opened(2));
        state.closed(2);
        assert_eq!(state, StudioEditorPresentation::Dismissed);
    }
}
