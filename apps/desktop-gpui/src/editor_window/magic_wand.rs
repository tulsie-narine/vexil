use super::*;
use crate::editor_magic_wand::{self, WandAnalysis};
use std::sync::atomic::AtomicBool;

const WORKING_PULSE: Duration = Duration::from_millis(1400);

impl EditorWindow {
    pub(super) fn render_magic_wand(&self, labels: bool, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme;
        let editor = theme.editor;
        let working = self.magic_wand_pending.is_some();
        let enabled = self.project_ready() && !working;
        let applied = self.project.magic_wand.is_some();
        let wash = Hsla::from(editor.accent);
        let ink = Hsla::from(if applied {
            editor.accent_ink
        } else {
            editor.text_2
        });
        let chip = div()
            .id("transport-magic-wand")
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(9.))
            .rounded(px(9.))
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(ink)
            .map(|this| {
                if applied {
                    this.bg(wash.opacity(0.14))
                } else {
                    this.bg(Hsla::from(editor.ctl)).shadow(editor.trough_ring())
                }
            })
            .when(!enabled, |this| this.opacity(0.45))
            .when(enabled, |this| {
                this.cursor_pointer()
                    .hover(move |style| {
                        if applied {
                            style.bg(wash.opacity(0.22))
                        } else {
                            style
                                .bg(Hsla::from(editor.ctl_hover))
                                .text_color(Hsla::from(editor.text_1))
                        }
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_magic_wand(window, cx);
                    }))
            })
            .tooltip_show_delay(ui::TOOLTIP_SHOW_DELAY)
            .tooltip(move |_, cx| {
                ui::Tooltip::new(&theme, tr::editor::window::magic_wand::tooltip()).view(cx)
            })
            .child(
                svg()
                    .path("icons/sparkles.svg")
                    .size(px(14.))
                    .flex_none()
                    .text_color(ink),
            )
            .when(labels, |this| {
                this.child(if working {
                    tr::editor::window::magic_wand::working()
                } else {
                    tr::editor::window::magic_wand::label()
                })
            });
        if !working || cx.reduce_motion() {
            return chip.into_any_element();
        }
        chip.with_animation(
            "magic-wand-working",
            Animation::new(WORKING_PULSE).repeat(),
            |chip, progress| chip.opacity(0.6 + 0.25 * (progress * std::f32::consts::TAU).cos()),
        )
        .into_any_element()
    }

    pub(super) fn toggle_magic_wand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project_ready() || self.magic_wand_pending.is_some() {
            return;
        }
        if self.project.magic_wand.is_some() {
            if self.commit_magic_wand_edit("magic_wand_remove", window, cx, |project| {
                editor_magic_wand::remove_wand(project);
            }) {
                self.show_notice(tr::editor::window::magic_wand::removed(), window, cx);
            }
            return;
        }
        self.magic_wand_generation += 1;
        let generation = self.magic_wand_generation;
        self.magic_wand_pending = Some(generation);
        cx.notify();
        let project = self.project.clone();
        let project_path = self.project_path.clone();
        let audio = self.instance.clone().map(|instance| {
            gpui_tokio::Tokio::spawn(cx, async move {
                cap_editor::get_audio_segments(&instance.segment_medias).await
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let audio = match audio {
                Some(task) => task.await.ok(),
                None => None,
            };
            let analysis = cx
                .background_executor()
                .spawn(async move {
                    let cancel = AtomicBool::new(false);
                    editor_magic_wand::analyze(&project_path, &project, audio.as_deref(), &cancel)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_magic_wand(generation, analysis, window, cx);
            });
        })
        .detach();
    }

    pub(super) fn finish_magic_wand(
        &mut self,
        generation: u64,
        analysis: WandAnalysis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.magic_wand_pending != Some(generation) {
            return;
        }
        self.magic_wand_pending = None;
        cx.notify();
        if analysis.is_empty() {
            self.show_notice(tr::editor::window::magic_wand::nothing(), window, cx);
            return;
        }
        if self.history.is_paused() {
            self.show_notice(tr::editor::window::magic_wand::busy(), window, cx);
            return;
        }
        let WandAnalysis { grade, gains } = analysis;
        if self.commit_magic_wand_edit("magic_wand_apply", window, cx, |project| {
            editor_magic_wand::apply_wand(project, grade, &gains);
        }) {
            self.show_notice(tr::editor::window::magic_wand::applied(), window, cx);
        }
    }

    fn commit_magic_wand_edit(
        &mut self,
        reason: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut ProjectConfiguration),
    ) -> bool {
        if !self.project_ready() {
            return false;
        }
        self.sidebar.style_target = None;
        self.edit_project(reason, window, cx, |project| {
            change(project);
            true
        });
        true
    }
}
