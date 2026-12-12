use super::*;

impl EditorWindow {
    pub(super) fn save_project_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.project_ready() {
            return;
        }
        match self.flush_pending_saves(cx) {
            Ok(()) => self.show_notice(tr::editor::window::save::saved(), window, cx),
            Err(error) => self.show_notice(error, window, cx),
        }
    }

    pub(super) fn save_project_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_as || !self.project_ready() {
            return;
        }
        if let Some(reason) = self.busy_reason() {
            self.show_notice(reason, window, cx);
            return;
        }
        if let Err(error) = self.flush_pending_saves(cx) {
            self.show_notice(error, window, cx);
            return;
        }
        let source = self.project_path.clone();
        let name = self
            .summary()
            .map(|summary| summary.pretty_name.clone())
            .or_else(|| {
                source
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let suggested = crate::editor_export::export_file_name(&name, crate::branding::PROJECT_EXTENSION);
        self.saving_as = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let chosen = crate::platform::save_file_panel_async(&suggested, &[crate::branding::PROJECT_EXTENSION], cx).await;
            let result = match chosen {
                None => None,
                Some(chosen) => Some(
                    match crate::project_save::save_as_destination(&chosen, &source) {
                        Ok(destination) => cx
                            .background_executor()
                            .spawn(async move {
                                crate::project_save::copy_project_bundle(&source, &destination)
                                    .map(|()| destination)
                            })
                            .await
                            .map_err(|error| {
                                tracing::error!("failed to save a copy of the project: {error}");
                                tr::editor::window::save::copy_failed(error)
                            }),
                        Err(error) => Err(error.message().to_string()),
                    },
                ),
            };
            this.update_in(cx, |this, window, cx| {
                this.saving_as = false;
                match result {
                    Some(Ok(destination)) => this.finish_save_as(destination, window, cx),
                    Some(Err(message)) => this.show_notice(message, window, cx),
                    None => {}
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn finish_save_as(
        &mut self,
        destination: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_save().borrow_mut().flush();
        if let Err(error) = self.project.write(&destination) {
            self.show_notice(tr::editor::window::save::copy_failed(error), window, cx);
            return;
        }
        if let Some(name) = destination
            .file_stem()
            .map(|stem| stem.to_string_lossy().trim().to_string())
            .filter(|name| (5..=100).contains(&name.chars().count()))
            && let Ok(mut meta) = RecordingMeta::load_for_project(&destination)
        {
            meta.pretty_name = name;
            if let Err(error) = meta.save_for_project() {
                tracing::warn!("failed to name the saved copy: {error}");
            }
        }
        crate::library::release_fresh_blank(&self.project_path, cx);
        let from = self.project_path.clone();
        cx.defer(move |cx| crate::app_windows::switch_editor_project(&from, destination, cx));
    }
}
