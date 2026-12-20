//! Files shown in the agent panel, in place of the agent session: a space's
//! file rows in the session bar open here. Each file stays open, with its
//! edits, cursor and scroll, until it is closed. They autosave as the
//! `autosave` setting says, like tabs; closing the workspace saves or asks
//! about unsaved edits, as they are not restored after a restart.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use collections::HashMap;
use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, Context, Entity, Focusable, PromptLevel, Subscription, Task, Window,
    prelude::*,
};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{
    AutosaveSetting, ItemHandle, Pane,
    item::{Item as _, SaveOptions},
};

use super::{AgentPanel, BaseView};

pub(super) struct PanelFile {
    pub(super) editor: Entity<Editor>,
    /// A save waiting for typing to pause, with `after_delay` autosave.
    pending_save: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

pub(super) type PanelFiles = HashMap<PathBuf, PanelFile>;

impl AgentPanel {
    /// Shows a file in the panel, opening it first.
    pub fn open_file(
        &mut self,
        path: PathBuf,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        if self.files.contains_key(&path) {
            self.set_base_view(BaseView::File { path }, focus, window, cx);
            return Task::ready(Ok(()));
        }
        let open_buffer = self
            .project
            .update(cx, |project, cx| project.open_local_buffer(&path, cx));
        cx.spawn_in(window, async move |this, cx| {
            let buffer = open_buffer.await?;
            this.update_in(cx, |this, window, cx| {
                let project = this.project.clone();
                let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx));
                if let Some(workspace) = this.workspace.upgrade() {
                    // Go to definition and the like open from it in the editor area.
                    workspace.update(cx, |workspace, cx| {
                        editor.update(cx, |editor, cx| {
                            editor.added_to_workspace(workspace, window, cx)
                        })
                    });
                }
                let subscriptions = this.watch_file(path.clone(), &editor, window, cx);
                this.files.insert(
                    path.clone(),
                    PanelFile {
                        editor,
                        pending_save: None,
                        _subscriptions: subscriptions,
                    },
                );
                this.set_base_view(BaseView::File { path }, focus, window, cx);
            })
        })
    }

    /// Keeps the title's unsaved dot current, and autosaves.
    fn watch_file(
        &self,
        path: PathBuf,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let edited =
            cx.subscribe_in(
                editor,
                window,
                move |this, editor, event, window, cx| match event {
                    EditorEvent::DirtyChanged | EditorEvent::Saved | EditorEvent::TitleChanged => {
                        cx.notify()
                    }
                    EditorEvent::Edited { .. } => {
                        let AutosaveSetting::AfterDelay { milliseconds } =
                            editor.workspace_settings(cx).autosave
                        else {
                            return;
                        };
                        let editor = editor.clone();
                        let save = cx.spawn_in(window, async move |this, cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(milliseconds.0))
                                .await;
                            this.update_in(cx, |this, window, cx| {
                                this.autosave_file(&editor, window, cx)
                            })
                            .ok();
                        });
                        if let Some(file) = this.files.get_mut(&path) {
                            file.pending_save = Some(save);
                        }
                    }
                    _ => {}
                },
            );
        let focus_handle = editor.focus_handle(cx);
        let left = cx.on_focus_out(&focus_handle, window, {
            let editor = editor.clone();
            move |this, _, window, cx| {
                // Not when focus went to its own menu.
                if editor.workspace_settings(cx).autosave == AutosaveSetting::OnFocusChange
                    && !editor.focus_handle(cx).contains_focused(window, cx)
                {
                    this.autosave_file(&editor, window, cx);
                }
            }
        });
        let window_left = cx.observe_window_activation(window, {
            let editor = editor.clone();
            move |this, window, cx| {
                if !window.is_window_active()
                    && matches!(
                        editor.workspace_settings(cx).autosave,
                        AutosaveSetting::OnWindowChange | AutosaveSetting::OnFocusChange
                    )
                {
                    this.autosave_file(&editor, window, cx);
                }
            }
        });
        vec![edited, left, window_left]
    }

    fn autosave_file(&self, editor: &Entity<Editor>, window: &mut Window, cx: &mut App) {
        if editor.read(cx).is_dirty(cx) {
            Pane::autosave_item(editor, self.project.clone(), window, cx).detach_and_log_err(cx);
        }
    }

    /// Open files with unsaved edits, for the workspace's close and Save All.
    pub(super) fn dirty_files(&self, cx: &App) -> Vec<Box<dyn ItemHandle>> {
        self.files
            .values()
            .filter(|file| file.editor.read(cx).is_dirty(cx))
            .map(|file| file.editor.boxed_clone())
            .collect()
    }

    /// The file the panel shows, if it shows one.
    pub fn shown_file(&self) -> Option<&Path> {
        match &self.base_view {
            BaseView::File { path } => Some(path),
            _ => None,
        }
    }

    pub(super) fn file_editor(&self, path: &Path) -> Option<&Entity<Editor>> {
        self.files.get(path).map(|file| &file.editor)
    }

    /// Closes a file the panel has open, asking first to save unsaved edits.
    /// Resolves to whether it closed (not when the user cancelled).
    pub fn close_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<bool>> {
        let Some(editor) = self.file_editor(&path).cloned() else {
            return Task::ready(Ok(true));
        };
        // Unsaved edits stay in a tab of the file in the editor area.
        let buffer = editor.read(cx).buffer().read(cx).as_singleton();
        let open_in_editor_area = self.workspace.upgrade().is_some_and(|workspace| {
            workspace
                .read(cx)
                .items_of_type::<Editor>(cx)
                .any(|other| other.read(cx).buffer().read(cx).as_singleton() == buffer)
        });
        if !editor.read(cx).is_dirty(cx) || open_in_editor_area {
            self.forget_file(&path, window, cx);
            return Task::ready(Ok(true));
        }
        // With autosave on, closing saves, as closing a tab does.
        if editor
            .workspace_settings(cx)
            .autosave
            .should_save_on_close()
        {
            let save = Pane::autosave_item(&editor, self.project.clone(), window, cx);
            return cx.spawn_in(window, async move |this, cx| {
                save.await?;
                this.update_in(cx, |this, window, cx| this.forget_file(&path, window, cx))?;
                Ok(true)
            });
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Save changes to {name}?"),
            Some("Your changes will be lost if you don't save them."),
            &["Save", "Don't Save", "Cancel"],
            cx,
        );
        let project = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            match answer.await? {
                0 => {
                    editor
                        .update_in(cx, |editor, window, cx| {
                            editor.save(
                                SaveOptions {
                                    format: true,
                                    force_format: false,
                                    autosave: false,
                                },
                                project,
                                window,
                                cx,
                            )
                        })?
                        .await?;
                }
                1 => {}
                _ => return Ok(false),
            }
            this.update_in(cx, |this, window, cx| this.forget_file(&path, window, cx))?;
            Ok(true)
        })
    }

    fn forget_file(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.files.remove(path);
        if self.shown_file() == Some(path) {
            self.base_view = BaseView::Uninitialized;
            self.refresh_base_view_subscriptions(window, cx);
            self.show_last_session(window, cx);
        }
        cx.notify();
    }

    /// Saves the shown file: the workspace's save would save the editor area's.
    pub(super) fn save_shown_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .shown_file()
            .and_then(|path| self.file_editor(path))
            .cloned()
        else {
            return;
        };
        let project = self.project.clone();
        let save = editor.update(cx, |editor, cx| {
            editor.save(
                SaveOptions {
                    format: true,
                    force_format: false,
                    autosave: false,
                },
                project,
                window,
                cx,
            )
        });
        cx.spawn(async move |_, _| save.await.log_err()).detach();
    }

    /// The shown file's title: its name, with a dot while it has unsaved edits.
    pub(super) fn render_file_title(&self, cx: &App) -> AnyElement {
        let Some(path) = self.shown_file() else {
            return Label::new("File").into_any_element();
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let dirty = self
            .file_editor(path)
            .is_some_and(|editor| editor.read(cx).is_dirty(cx));
        h_flex()
            .gap_1()
            .child(Label::new(name).truncate())
            .when(dirty, |title| {
                title.child(Label::new("•").color(Color::Accent))
            })
            .into_any_element()
    }

    pub(super) fn file_focus_handle(&self, path: &Path, cx: &App) -> Option<gpui::FocusHandle> {
        self.file_editor(path).map(|editor| editor.focus_handle(cx))
    }
}
