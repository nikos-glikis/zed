//! Terminals under an agent session. Each agent session in the panel keeps
//! its own tabs of terminals, shown below it. While the bottom dock is wide,
//! the shown session's terminals move into it, before its own tabs, and
//! move back when it narrows or another session is shown.

use std::{path::PathBuf, time::Duration};

use collections::{HashMap, HashSet};
use gpui::{
    Action, AnyElement, App, Context, DragMoveEvent, Entity, Focusable, Pixels, PromptLevel,
    Subscription, WeakEntity, Window, prelude::*, px,
};
use serde::{Deserialize, Serialize};
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use ui::{IconButton, IconName, IconSize, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    HideStatusItem, ItemHandle, Pane, Panel, StatusItemView, ToggleWideBottomDock, Workspace,
    move_item, pane,
};

use super::AgentPanel;
use crate::ToggleSessionTerminals;
use crate::thread_metadata_store::{ThreadId, ThreadMetadataStore};

#[derive(Default)]
pub(super) struct SessionTerminals {
    panes: HashMap<ThreadId, Entity<Pane>>,
    hidden: HashSet<ThreadId>,
    height: Option<Pixels>,
    /// The terminals moved into the wide bottom dock, with their session.
    merged: Vec<(ThreadId, WeakEntity<TerminalView>)>,
    wide: bool,
    subscriptions: HashMap<ThreadId, Subscription>,
    _workspace_observation: Option<Subscription>,
}

#[derive(Serialize, Deserialize, Debug)]
pub(super) struct SerializedSessionTerminals {
    thread_id: ThreadId,
    working_directories: Vec<Option<PathBuf>>,
    #[serde(default)]
    hidden: bool,
}

#[derive(Clone)]
pub(super) struct DraggedSessionTerminalsDivider;

impl Render for DraggedSessionTerminalsDivider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// The status bar button for the terminals under the shown agent session.
pub struct SessionTerminalsButton {
    workspace: WeakEntity<Workspace>,
    observed_panel: Option<(WeakEntity<AgentPanel>, Subscription)>,
}

impl SessionTerminalsButton {
    pub fn new(workspace: &Workspace) -> Self {
        Self {
            workspace: workspace.weak_handle(),
            observed_panel: None,
        }
    }
}

impl Render for SessionTerminalsButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
        let Some(panel) = panel else {
            return div().hidden();
        };
        // The panel loads after the status bar: follow it once it exists.
        if self
            .observed_panel
            .as_ref()
            .is_none_or(|(observed, _)| observed.upgrade().as_ref() != Some(&panel))
        {
            let observation = cx.observe(&panel, |_, _, cx| cx.notify());
            self.observed_panel = Some((panel.downgrade(), observation));
        }
        let panel = panel.read(cx);
        if panel.active_thread_id(cx).is_none() {
            return div().hidden();
        }
        let shown = panel.session_terminals_shown(cx);
        let workspace = self.workspace.clone();
        div().child(
            IconButton::new("session-terminals-status", IconName::Terminal)
                .icon_size(IconSize::Small)
                .toggle_state(shown)
                .tooltip(|_, cx| {
                    Tooltip::for_action(
                        "Terminals Under This Agent Session",
                        &ToggleSessionTerminals,
                        cx,
                    )
                })
                .on_click(move |_, window, cx| {
                    let Some(workspace) = workspace.upgrade() else {
                        return;
                    };
                    let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
                        return;
                    };
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_panel::<AgentPanel>(window, cx)
                    });
                    panel.update(cx, |panel, cx| panel.toggle_session_terminals(window, cx));
                }),
        )
    }
}

impl StatusItemView for SessionTerminalsButton {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    /// Shown only with the agent panel, which has its own setting.
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

pub(super) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleSessionTerminals, window, cx| {
        let Some(panel) = workspace.panel::<AgentPanel>(cx) else {
            return;
        };
        workspace.open_panel::<AgentPanel>(window, cx);
        let panel = panel.downgrade();
        // The panel reads the workspace, which this action is updating.
        window.defer(cx, move |window, cx| {
            panel
                .update(cx, |panel, cx| panel.toggle_session_terminals(window, cx))
                .log_err();
        });
    });
}

impl AgentPanel {
    /// Follows the workspace's wide bottom dock.
    pub(super) fn observe_wide_bottom_dock(
        &mut self,
        workspace: &Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_terminals.wide = workspace.bottom_dock_wide();
        let Some(workspace) = workspace.weak_handle().upgrade() else {
            return;
        };
        self.session_terminals._workspace_observation =
            Some(
                cx.observe_in(&workspace, window, |this, workspace, window, cx| {
                    let wide = workspace.read(cx).bottom_dock_wide();
                    if wide != this.session_terminals.wide {
                        this.session_terminals.wide = wide;
                        this.sync_wide_terminals(window, cx);
                    }
                }),
            );
    }

    fn session_terminal_pane(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Pane> {
        if let Some(pane) = self.session_terminals.panes.get(&thread_id) {
            return pane.clone();
        }
        let panel = cx.weak_entity();
        let pane = cx.new(|cx| {
            let mut pane = Pane::new(
                self.workspace.clone(),
                self.project.clone(),
                Default::default(),
                None,
                workspace::NewTerminal::default().boxed_clone(),
                false,
                window,
                cx,
            );
            pane.display_nav_history_buttons(None);
            pane.set_should_display_tab_bar(|_, _| true);
            pane.set_zoom_out_on_close(false);
            pane.set_can_split(None);
            pane.set_render_tab_bar_buttons(cx, move |_, _, cx| {
                let new_panel = panel.clone();
                let wide = new_panel
                    .upgrade()
                    .is_some_and(|panel| panel.read(cx).session_terminals.wide);
                let buttons = h_flex()
                    .gap_0p5()
                    .child(
                        IconButton::new("session-terminal-new", IconName::Plus)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text("New Terminal"))
                            .on_click(move |_, window, cx| {
                                new_panel
                                    .update(cx, |panel, cx| panel.new_session_terminal(window, cx))
                                    .log_err();
                            }),
                    )
                    .child(
                        IconButton::new("session-terminal-wide", IconName::ArrowRightLeft)
                            .icon_size(IconSize::Small)
                            .toggle_state(wide)
                            .tooltip(|_, cx| {
                                Tooltip::for_action(
                                    "Wide: Merge into the Bottom Terminal",
                                    &ToggleWideBottomDock,
                                    cx,
                                )
                            })
                            .on_click(|_, window, cx| {
                                window.dispatch_action(ToggleWideBottomDock.boxed_clone(), cx)
                            }),
                    )
                    .child(
                        IconButton::new("session-terminal-hide", IconName::ChevronDown)
                            .icon_size(IconSize::Small)
                            .tooltip(|_, cx| {
                                Tooltip::for_action("Hide Terminals", &ToggleSessionTerminals, cx)
                            })
                            .on_click(|_, window, cx| {
                                window.dispatch_action(ToggleSessionTerminals.boxed_clone(), cx)
                            }),
                    );
                (None, Some(buttons.into_any_element()))
            });
            pane
        });
        let subscription = cx.subscribe_in(
            &pane,
            window,
            move |this, pane, event: &pane::Event, window, cx| match event {
                pane::Event::Remove { .. } => {
                    // The last terminal closed: give focus back to the session.
                    if this.active_thread_id(cx) == Some(thread_id)
                        && pane.read(cx).items_len() == 0
                    {
                        this.activation_focus_handle(cx).focus(window, cx);
                    }
                    this.serialize(cx);
                    cx.notify();
                }
                // The pane's owner wires its items to the workspace, as the
                // terminal panel does: a shell's exit then closes its tab.
                pane::Event::AddItem { item } => {
                    if let Some(workspace) = this.workspace.upgrade() {
                        workspace.update(cx, |workspace, cx| {
                            item.added_to_pane(workspace, pane.clone(), window, cx)
                        });
                    }
                    this.serialize(cx);
                    cx.notify();
                }
                pane::Event::RemovedItem { .. } | pane::Event::ActivateItem { .. } => {
                    this.serialize(cx);
                    cx.notify();
                }
                _ => {}
            },
        );
        self.session_terminals
            .subscriptions
            .insert(thread_id, subscription);
        self.session_terminals.panes.insert(thread_id, pane.clone());
        pane
    }

    pub(super) fn new_session_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread_id) = self.active_thread_id(cx) else {
            return;
        };
        let working_directory = self.default_terminal_working_directory(cx);
        self.spawn_session_terminal(thread_id, working_directory, true, window, cx);
    }

    fn spawn_session_terminal(
        &mut self,
        thread_id: ThreadId,
        working_directory: Option<PathBuf>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let terminal = self.project.update(cx, |project, cx| {
            project.create_terminal_shell(working_directory, cx)
        });
        let workspace = self.workspace.clone();
        let workspace_id = self.workspace_id;
        let project = self.project.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let terminal = match terminal.await {
                Ok(terminal) => terminal,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| workspace.show_error(error, cx))
                        .log_err();
                    return;
                }
            };
            this.update_in(cx, |this, window, cx| {
                let view = cx.new(|cx| {
                    let mut view =
                        TerminalView::new(terminal, workspace, workspace_id, project, window, cx);
                    view.set_saved_by_owner(true);
                    view
                });
                let pane = this.session_terminal_pane(thread_id, window, cx);
                if focus {
                    this.session_terminals.hidden.remove(&thread_id);
                }
                pane.update(cx, |pane, cx| {
                    pane.add_item(Box::new(view), true, focus, None, window, cx)
                });
                this.sync_wide_terminals(window, cx);
                this.serialize(cx);
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    /// Shows the session's terminals and focuses them, or hides them when
    /// they have focus. Opens a first terminal when the session has none.
    pub(super) fn toggle_session_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread_id) = self.active_thread_id(cx) else {
            return;
        };
        if self.session_terminals.wide {
            if let Some(workspace) = self.workspace.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    workspace.focus_panel::<TerminalPanel>(window, cx);
                });
            }
            if self.session_terminals.panes.get(&thread_id).is_none()
                && !self.has_merged_terminals(thread_id)
            {
                self.new_session_terminal(window, cx);
            }
            return;
        }
        let Some(pane) = self
            .session_terminals
            .panes
            .get(&thread_id)
            .filter(|pane| pane.read(cx).items_len() > 0)
            .cloned()
        else {
            self.new_session_terminal(window, cx);
            return;
        };
        if self.session_terminals.hidden.remove(&thread_id) {
            pane.focus_handle(cx).focus(window, cx);
        } else if pane.focus_handle(cx).contains_focused(window, cx) {
            self.session_terminals.hidden.insert(thread_id);
            self.activation_focus_handle(cx).focus(window, cx);
        } else {
            pane.focus_handle(cx).focus(window, cx);
        }
        self.serialize(cx);
        cx.notify();
    }

    pub(super) fn session_terminals_shown(&self, cx: &App) -> bool {
        self.active_thread_id(cx).is_some_and(|thread_id| {
            !self.session_terminals.hidden.contains(&thread_id)
                && self
                    .session_terminals
                    .panes
                    .get(&thread_id)
                    .is_some_and(|pane| pane.read(cx).items_len() > 0)
        })
    }

    pub(super) fn session_terminal_height(&self) -> Option<Pixels> {
        self.session_terminals.height
    }

    /// Reopens the saved terminals, in their folders, under their sessions.
    pub(super) fn restore_session_terminals(
        &mut self,
        saved: &[SerializedSessionTerminals],
        height: Option<f32>,
        default_directory: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session_terminals.height = height.map(px);
        for saved in saved {
            if saved.hidden {
                self.session_terminals.hidden.insert(saved.thread_id);
            }
            for working_directory in &saved.working_directories {
                self.spawn_session_terminal(
                    saved.thread_id,
                    working_directory
                        .clone()
                        .or_else(|| default_directory.clone()),
                    false,
                    window,
                    cx,
                );
            }
        }
    }

    fn has_merged_terminals(&self, thread_id: ThreadId) -> bool {
        self.session_terminals
            .merged
            .iter()
            .any(|(merged_thread, view)| *merged_thread == thread_id && view.upgrade().is_some())
    }

    /// Moves the shown session's terminals into the bottom dock while it is
    /// wide, and every other merged terminal back under its session.
    pub(super) fn sync_wide_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(bottom) = workspace.read(cx).panel::<TerminalPanel>(cx) else {
            return;
        };
        // A terminal added while it restores would be kept as an extra split.
        if bottom.read(cx).is_restoring() {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                this.update_in(cx, |this, window, cx| this.sync_wide_terminals(window, cx))
                    .log_err();
            })
            .detach();
            return;
        }
        let bottom_panes = bottom
            .read(cx)
            .panes()
            .into_iter()
            .cloned()
            .collect::<Vec<_>>();
        let shown = self
            .session_terminals
            .wide
            .then(|| self.active_thread_id(cx))
            .flatten();
        // A session that is gone leaves its terminals to the bottom dock.
        let orphaned = self
            .session_terminals
            .panes
            .keys()
            .copied()
            .filter(|thread_id| !self.thread_exists(*thread_id, cx))
            .collect::<Vec<_>>();
        for thread_id in orphaned {
            if let Some(from) = self.session_terminals.panes.get(&thread_id).cloned() {
                let to = bottom.read(cx).active_pane().clone();
                for view in from
                    .read(cx)
                    .items_of_type::<TerminalView>()
                    .collect::<Vec<_>>()
                {
                    view.update(cx, |view, _| view.set_saved_by_owner(false));
                    let index = to.read(cx).items_len();
                    move_item(&from, &to, view.entity_id(), index, false, window, cx);
                }
            }
            self.forget_session_terminals(thread_id, cx);
        }
        for (thread_id, view) in std::mem::take(&mut self.session_terminals.merged) {
            let Some(view) = view.upgrade() else {
                continue;
            };
            if Some(thread_id) == shown {
                self.session_terminals
                    .merged
                    .push((thread_id, view.downgrade()));
                continue;
            }
            // A terminal dragged out of the bottom dock is the user's to place.
            let Some(from) = bottom_panes
                .iter()
                .find(|pane| pane.read(cx).index_for_item(&view).is_some())
            else {
                continue;
            };
            let to = self.session_terminal_pane(thread_id, window, cx);
            let index = to.read(cx).items_len();
            move_item(from, &to, view.entity_id(), index, false, window, cx);
        }
        let Some(thread_id) = shown else {
            self.mark_merged_tabs(&bottom_panes, cx);
            cx.notify();
            return;
        };
        let Some(from) = self.session_terminals.panes.get(&thread_id).cloned() else {
            self.mark_merged_tabs(&bottom_panes, cx);
            return;
        };
        let views = from
            .read(cx)
            .items_of_type::<TerminalView>()
            .collect::<Vec<_>>();
        let to = bottom.read(cx).active_pane().clone();
        let mut index = self.session_terminals.merged.len();
        for view in views {
            move_item(&from, &to, view.entity_id(), index, false, window, cx);
            self.session_terminals
                .merged
                .push((thread_id, view.downgrade()));
            index += 1;
        }
        self.mark_merged_tabs(&bottom_panes, cx);
        cx.notify();
    }

    /// Sets the merged terminals apart from the bottom dock's own tabs.
    fn mark_merged_tabs(&self, bottom_panes: &[Entity<Pane>], cx: &mut App) {
        let merged = self
            .session_terminals
            .merged
            .iter()
            .filter_map(|(_, view)| Some(view.upgrade()?.entity_id()))
            .collect::<HashSet<_>>();
        for pane in bottom_panes {
            pane.update(cx, |pane, cx| {
                pane.set_leading_tab_group(merged.clone(), cx)
            });
        }
    }

    /// Exits a session, asking first when one of its terminals is running
    /// something: exiting closes them.
    pub fn exit_thread_asking(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let running = self
            .session_terminals
            .panes
            .get(&thread_id)
            .map(|pane| {
                pane.read(cx)
                    .items_of_type::<TerminalView>()
                    .filter_map(|view| {
                        let terminal = view.read(cx).terminal().read(cx);
                        (!terminal.shell_in_foreground()).then(|| {
                            terminal
                                .foreground_process_command_name()
                                .unwrap_or_else(|| terminal.title(true))
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if running.is_empty() {
            self.exit_thread(thread_id, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Exit agent session?",
            Some(&format!(
                "Its terminals still running {} will be closed.",
                running.join(", ")
            )),
            &["Exit", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update_in(cx, |this, window, cx| {
                    this.exit_thread(thread_id, window, cx)
                })
                .log_err();
            }
        })
        .detach();
    }

    fn thread_exists(&self, thread_id: ThreadId, cx: &App) -> bool {
        self.active_thread_id(cx) == Some(thread_id)
            || self.retained_threads.contains_key(&thread_id)
            || self
                .draft_thread
                .as_ref()
                .is_some_and(|draft| draft.read(cx).thread_id == thread_id)
            // Until the records load, no session is known to be gone.
            || ThreadMetadataStore::try_global(cx).is_none_or(|store| {
                let store = store.read(cx);
                !store.is_loaded() || store.entry(thread_id).is_some()
            })
    }

    /// Drops an exited session's terminals; merged ones stay in the bottom
    /// dock, which saves them from now on.
    pub(super) fn forget_session_terminals(&mut self, thread_id: ThreadId, cx: &mut App) {
        self.session_terminals.panes.remove(&thread_id);
        self.session_terminals.subscriptions.remove(&thread_id);
        self.session_terminals.hidden.remove(&thread_id);
        self.session_terminals
            .merged
            .retain(|(merged_thread, view)| {
                if *merged_thread != thread_id {
                    return true;
                }
                if let Some(view) = view.upgrade() {
                    view.update(cx, |view, _| view.set_saved_by_owner(false));
                }
                false
            });
    }

    pub(super) fn render_session_terminals(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let thread_id = self.active_thread_id(cx)?;
        if self.session_terminals.hidden.contains(&thread_id) {
            return None;
        }
        let pane = self.session_terminals.panes.get(&thread_id)?;
        if pane.read(cx).items_len() == 0 {
            return None;
        }
        let height = self.session_terminals.height.unwrap_or(px(240.));
        Some(
            v_flex()
                .relative()
                .flex_none()
                .w_full()
                .h(height)
                .border_t_1()
                .border_color(cx.theme().colors().border)
                .on_action(cx.listener(|this, _: &workspace::NewTerminal, window, cx| {
                    this.new_session_terminal(window, cx);
                }))
                .child(pane.clone())
                .child(
                    div()
                        .id("session-terminals-divider")
                        .absolute()
                        .top(px(-3.))
                        .left_0()
                        .right_0()
                        .h(px(6.))
                        .cursor_row_resize()
                        .occlude()
                        .on_drag(DraggedSessionTerminalsDivider, |divider, _, _, cx| {
                            cx.stop_propagation();
                            cx.new(|_| divider.clone())
                        }),
                )
                .into_any_element(),
        )
    }

    /// Resizes the session's terminals while their divider is dragged; the
    /// event's bounds are the panel's.
    pub(super) fn resize_session_terminals(
        &mut self,
        event: &DragMoveEvent<DraggedSessionTerminalsDivider>,
        cx: &mut Context<Self>,
    ) {
        let bounds = event.bounds;
        let min_height = px(80.);
        let max_height = (bounds.size.height - px(120.)).max(min_height);
        let height = bounds.bottom() - event.event.position.y;
        self.session_terminals.height = Some(height.clamp(min_height, max_height));
        self.serialize(cx);
        cx.notify();
    }

    pub fn session_terminal_views(&self, cx: &App) -> Vec<Entity<TerminalView>> {
        self.session_terminals
            .panes
            .values()
            .flat_map(|pane| pane.read(cx).items_of_type::<TerminalView>())
            .collect()
    }

    /// The pane holding a session's terminal, while it is under its session.
    pub fn session_terminal_pane_of(
        &self,
        view: &Entity<TerminalView>,
        cx: &App,
    ) -> Option<Entity<Pane>> {
        self.session_terminal_owner(view, cx)
            .and_then(|thread_id| self.session_terminals.panes.get(&thread_id).cloned())
    }

    /// The session a terminal sits under.
    pub fn session_terminal_owner(
        &self,
        view: &Entity<TerminalView>,
        cx: &App,
    ) -> Option<ThreadId> {
        self.session_terminals
            .panes
            .iter()
            .find(|(_, pane)| pane.read(cx).index_for_item(view).is_some())
            .map(|(thread_id, _)| *thread_id)
    }

    /// Shows a terminal's session if it is in memory, then shows and focuses
    /// the terminal. Returns false for a session that must be loaded first.
    pub fn reveal_session_terminal(
        &mut self,
        view: &Entity<TerminalView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(thread_id) = self.session_terminal_owner(view, cx) else {
            return false;
        };
        if self.active_thread_id(cx) != Some(thread_id)
            && !self.show_thread_in_memory(thread_id, false, window, cx)
        {
            return false;
        }
        let Some(pane) = self.session_terminals.panes.get(&thread_id).cloned() else {
            return false;
        };
        self.session_terminals.hidden.remove(&thread_id);
        // While wide, the terminal moves into the bottom dock: focus it there.
        self.sync_wide_terminals(window, cx);
        let mut panes = vec![pane];
        if self.session_terminals.wide
            && let Some(workspace) = self.workspace.upgrade()
            && let Some(bottom) = workspace.read(cx).panel::<TerminalPanel>(cx)
        {
            workspace.update(cx, |workspace, cx| {
                workspace.open_panel::<TerminalPanel>(window, cx)
            });
            panes.extend(bottom.read(cx).panes().into_iter().cloned());
        }
        for pane in panes {
            pane.update(cx, |pane, cx| {
                if let Some(index) = pane.index_for_item(view) {
                    pane.activate_item(index, true, true, window, cx);
                }
            });
        }
        cx.notify();
        true
    }

    pub(super) fn serialized_session_terminals(&self, cx: &App) -> Vec<SerializedSessionTerminals> {
        let mut threads = HashMap::<ThreadId, Vec<Option<PathBuf>>>::default();
        let working_directory =
            |view: &Entity<TerminalView>| view.read(cx).terminal().read(cx).working_directory();
        for (thread_id, view) in &self.session_terminals.merged {
            if let Some(view) = view.upgrade() {
                threads
                    .entry(*thread_id)
                    .or_default()
                    .push(working_directory(&view));
            }
        }
        for (thread_id, pane) in &self.session_terminals.panes {
            for view in pane.read(cx).items_of_type::<TerminalView>() {
                threads
                    .entry(*thread_id)
                    .or_default()
                    .push(working_directory(&view));
            }
        }
        threads
            .into_iter()
            .map(
                |(thread_id, working_directories)| SerializedSessionTerminals {
                    thread_id,
                    hidden: self.session_terminals.hidden.contains(&thread_id),
                    working_directories,
                },
            )
            .collect()
    }
}
