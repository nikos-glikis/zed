//! The session bar: a user-managed list of sessions that replaces the threads sidebar.
//!
//! A session is a workspace with an identity of its own (its database ID), so
//! several sessions can share a folder and a session keeps its tabs, terminals
//! and agents when its folder changes. Requirements:
//! `fork/2026-12-13-session-bar-requirements.md`.

use std::collections::{HashMap, HashSet};

use anyhow::Context as _;
use chrono::{DateTime, Local, TimeZone, Utc};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use agent_settings::{AgentSettings, THREADS_LIST_MAX_WIDTH, THREADS_LIST_MIN_WIDTH};
use agent_ui::agent_connection_store::{codex_lock, is_locked};
use agent_ui::thread_metadata_store::{ThreadMetadata, ThreadMetadataStore};
use agent_ui::threads_archive_view::{ThreadsArchiveView, ThreadsArchiveViewEvent};
use agent_ui::{
    AgentPanel, AgentThreadSource, TerminalId, TerminalPlace, ThreadId, ThreadImportModal,
};
use editor::Editor;
use gpui::{
    App, ClipboardItem, Context, Decorations, DismissEvent, Div, Entity, EntityId, ExternalPaths,
    FocusHandle, Focusable, Global, Pixels, PromptLevel, Render, SharedString, Stateful,
    Subscription, Task, WeakEntity, Window, px,
};
use platform_title_bar::{SidebarWindowControls, TitleBarSettings, apply_title_bar_insets};
use project::{AgentRegistryStore, Project, ProjectPath};
use serde::{Deserialize, Serialize};
use settings::Settings as _;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use theme::{ActiveTheme, CLIENT_SIDE_DECORATION_ROUNDING};
use ui::utils::platform_title_bar_height;
use ui::{
    AgentThreadStatus, ButtonLike, ContextMenu, KeyBinding, PopoverMenu, Tab, ThreadItem, Tooltip,
    prelude::*, right_click_menu,
};
use util::{ResultExt as _, paths::PathExt as _};
use workspace::{
    CloseWindow, DraggedPanelItem, DraggedSelection, DraggedTab, FocusWorkspaceSidebar,
    MultiWorkspace, MultiWorkspaceEvent, OpenOptions, OpenVisible, RemovalIntent, SaveIntent,
    Sidebar as WorkspaceSidebar, SidebarEvent, SidebarSide, ToggleWorkspaceSidebar, Workspace,
    WorkspaceId, notifications::DetachAndPromptErr as _, sidebar_side_context_menu,
};

use crate::{Sidebar, all_thread_infos_for_workspace};

/// A space being dragged to another place or label in the bar.
#[derive(Clone)]
struct DraggedSession {
    workspace_id: WorkspaceId,
    name: SharedString,
    /// In the by-label view, the label it was dragged from (`Some(None)`: from
    /// the spaces with none). `None` in the all-spaces view, where dragging
    /// only reorders.
    from: Option<Option<u64>>,
}

impl Render for DraggedSession {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().colors().element_selected)
            .child(Label::new(self.name.clone()).size(LabelSize::Small))
    }
}

/// An agent session being dragged: before another to reorder, or onto
/// another space to move it there.
#[derive(Clone)]
struct DraggedAgent {
    key: AgentKey,
    workspace_id: WorkspaceId,
    title: SharedString,
}

impl Render for DraggedAgent {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().colors().element_selected)
            .child(Label::new(self.title.clone()).size(LabelSize::Small))
    }
}

/// A space's file row being dragged: between rows to put it there, onto an
/// agent session or terminal to give it the file, onto a space to list it
/// there too.
#[derive(Clone)]
struct DraggedFile {
    path: PathBuf,
    name: SharedString,
}

impl Render for DraggedFile {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().colors().element_selected)
            .child(Label::new(self.name.clone()).size(LabelSize::Small))
    }
}

/// The app's dock badge: what each window's session bar counts, added up.
#[derive(Default)]
struct AppBadge {
    bars: HashMap<EntityId, (usize, bool)>,
    shown: (usize, bool),
}

impl Global for AppBadge {}

impl AppBadge {
    /// Records a bar's count (`None` when it closes) and updates the badge
    /// when the total changed.
    fn set(bar: EntityId, badge: Option<(usize, bool)>, cx: &mut App) {
        let state = cx.default_global::<Self>();
        match badge {
            Some(badge) => state.bars.insert(bar, badge),
            None => state.bars.remove(&bar),
        };
        let total = state
            .bars
            .values()
            .fold((0, false), |(count, urgent), (bar_count, bar_urgent)| {
                (count + bar_count, urgent || *bar_urgent)
            });
        if total != state.shown {
            state.shown = total;
            cx.set_app_badge(total.0, total.1);
        }
    }
}

/// What a terminal dropped on the bar does: a terminal row, a tab from the
/// editor area or the terminal dock, or the agent panel's own terminal.
#[derive(Clone)]
enum TerminalDrop {
    /// Onto an agent session: under it.
    Under(ThreadId),
    /// Between rows, or onto the space (`None`: last): the agent panel's
    /// own entry, in that place.
    Place(Option<AgentPin>),
}

/// Where a terminal moves from its row's menu.
#[derive(Clone, Copy)]
enum TerminalMove {
    /// The agent panel's own entry, shown in place of a session.
    Panel,
    /// Under an agent session, small below it.
    Under(ThreadId),
    /// A tab in the editor area.
    Editor,
    /// Under its session, filling the agent panel.
    Large,
}

/// An agent being dragged in the "Which agent?" list, to put it before another.
#[derive(Clone)]
struct DraggedAgentProfile(project::AgentId);

impl Render for DraggedAgentProfile {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded_sm()
            .bg(cx.theme().colors().element_selected)
            .child(Label::new(self.0.0.clone()).size(LabelSize::Small))
    }
}

/// The two ways the bar shows spaces.
#[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
enum LabelView {
    /// Under each of their labels, the unlabeled ones first.
    ByLabel,
    /// One flat list, each space with its labels as chips, filtered by a label.
    #[default]
    AllSpaces,
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    workspace_id: WorkspaceId,
    name: String,
    /// The folders the session showed when it was last loaded, for display.
    #[serde(default)]
    folder: String,
    /// Its labels, in the order it got them.
    #[serde(default)]
    labels: Vec<u64>,
    /// Before labels a space had one group: read once, into `labels`.
    #[serde(default, skip_serializing)]
    group: Option<u64>,
    /// Files dropped on it, listed under it: a click opens one in it.
    #[serde(default)]
    files: Vec<PathBuf>,
    /// Put away under the bar's "hidden spaces" line, still running.
    #[serde(default)]
    hidden: bool,
    /// Shows only its own line, not what is in it.
    #[serde(default)]
    minimized: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct SessionGroup {
    id: u64,
    name: String,
    #[serde(default)]
    collapsed: bool,
    /// Its color, as an index into the theme's player colors; else its ID.
    #[serde(default)]
    color: Option<u32>,
}

/// What a pin remembers an agent by, so it survives a restart: a thread by its
/// ID, an agent CLI by its conversation, or by its terminal until it has one.
/// What the "New" wizard starts.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
enum NewWhat {
    Agent,
    Terminal,
    Session,
    Group,
}

/// The wizard's steps: what, which agent, where, then a new session's or
/// group's details.
#[derive(Clone, Copy, PartialEq)]
enum NewStep {
    What,
    Agent,
    Where,
    Details,
}

/// The "New" wizard, shown in place of the session list, one question at a
/// time, each choice explained.
struct NewForm {
    step: NewStep,
    what: NewWhat,
    agent: Option<agent_ui::Agent>,
    /// The session an agent or terminal starts in, or `None` for a new one.
    session: Option<WorkspaceId>,
    /// A new session's folders; at first the active session's.
    folders: Vec<PathBuf>,
    /// A new session's group.
    group: Option<u64>,
    /// A new session's or group's name.
    name: Entity<Editor>,
    /// Started from a space's menu: it runs in that space, without asking where.
    in_space: bool,
    /// The highlighted row of the step's list.
    selected: usize,
}

/// A choice in a step's list.
#[derive(Clone)]
enum NewPick {
    What(NewWhat),
    Agent(agent_ui::Agent),
    /// A session, or `None` for a new one.
    Session(Option<WorkspaceId>),
}

struct NewRow {
    pick: NewPick,
    icon: IconName,
    label: SharedString,
    detail: Option<SharedString>,
    /// A space row's number and labels, shown as in the bar's list.
    space: Option<(usize, Vec<u64>)>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum AgentPin {
    Thread(ThreadId),
    Conversation(String),
    /// A terminal of a space, by its lasting ID.
    Terminal(WorkspaceId, uuid::Uuid),
    /// A file listed under a space, which takes its place among the space's
    /// agent sessions.
    File(WorkspaceId, PathBuf),
}

/// A row under a space: an agent session, by its index in `agents`, a file,
/// by its index in the space's `files`, or a terminal, by its index in
/// `terminals`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum SpaceRow {
    Agent(usize),
    File(usize),
    Terminal(usize),
}

#[derive(Default, Serialize, Deserialize)]
struct SerializedSessionBar {
    #[serde(default)]
    width: Option<f32>,
    #[serde(default)]
    sessions: Vec<Session>,
    #[serde(default)]
    groups: Vec<SessionGroup>,
    #[serde(default)]
    pinned_agents: Vec<AgentPin>,
    #[serde(default)]
    hidden_agents: Vec<AgentPin>,
    #[serde(default)]
    view: ViewFilter,
    #[serde(default)]
    search: SearchOptions,
    #[serde(default)]
    label_view: LabelView,
    #[serde(default)]
    new_what: Option<NewWhat>,
    #[serde(default)]
    new_agent: Option<agent_ui::Agent>,
    /// Agent sessions in the order they were dragged into.
    #[serde(default)]
    agent_order: Vec<AgentPin>,
    #[serde(default)]
    recent_agents: Vec<AgentPin>,
    #[serde(default)]
    last_active: Vec<(AgentPin, DateTime<Utc>)>,
}

/// What the bar always leaves out, until changed.
#[derive(Clone, Default, Serialize, Deserialize)]
struct ViewFilter {
    /// Agent profiles whose agents the bar hides.
    #[serde(default)]
    hidden_profiles: Vec<String>,
    /// Hides terminals that run no agent.
    #[serde(default)]
    hide_terminals: bool,
}

/// How the search box matches, from its options menu.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct SearchOptions {
    /// Profiles the search leaves out; `None` follows the view filter.
    hidden_profiles: Option<Vec<String>>,
    /// Group, session, thread and terminal names.
    titles: bool,
    /// Session and thread folders.
    folders: bool,
    conversation_ids: bool,
    /// Searches the sessions.
    sessions: bool,
    /// Searches History, showing matches as "Other threads".
    history: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            hidden_profiles: None,
            titles: true,
            folders: true,
            conversation_ids: true,
            sessions: true,
            history: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RenameTarget {
    Session(WorkspaceId),
    Group(u64),
    /// A terminal, by its view's entity.
    Terminal(EntityId),
    /// An agent panel thread, in the list its menu was opened from.
    Thread(ThreadId, &'static str),
}

/// Something on screen: an agent, or a space.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Looked {
    Agent(AgentKey),
    Space(WorkspaceId),
}

/// Identifies an agent across refreshes.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum AgentKey {
    /// An agent CLI in a terminal, by the terminal view's entity.
    Terminal(EntityId),
    /// A native or external agent thread in the agent panel.
    Thread(ThreadId),
}

impl AgentEntry {
    fn pin(&self) -> AgentPin {
        match (self.key, &self.conversation) {
            (AgentKey::Thread(thread_id), _) => AgentPin::Thread(thread_id),
            (AgentKey::Terminal(_), Some(conversation)) => {
                AgentPin::Conversation(conversation.to_string())
            }
            (AgentKey::Terminal(_), None) => {
                AgentPin::Terminal(self.workspace_id, self.lasting_id.unwrap_or_default())
            }
        }
    }
}

/// A terminal of a loaded session that runs no agent, listed under the session.
#[derive(Clone)]
struct TerminalEntry {
    view: Entity<TerminalView>,
    lasting_id: uuid::Uuid,
    /// The agent session it is docked under, in the agent panel.
    under: Option<ThreadId>,
    workspace: WeakEntity<Workspace>,
    workspace_id: WorkspaceId,
    title: SharedString,
    /// Runs something other than its shell.
    busy: bool,
    target: AgentTarget,
}

/// Where an agent lives, to focus it.
#[derive(Clone)]
enum AgentTarget {
    /// A terminal in the center or in the terminal dock.
    Terminal(Entity<TerminalView>),
    AgentPanelTerminal(TerminalId),
    Thread(ThreadId),
}

/// One agent of a loaded session, for the agents list.
#[derive(Clone)]
struct AgentEntry {
    key: AgentKey,
    workspace: WeakEntity<Workspace>,
    workspace_id: WorkspaceId,
    /// The workspace's folders, shown when it is not a session.
    folder: SharedString,
    /// Where the agent works, in full: a thread's folders, a terminal's
    /// current directory.
    dir: SharedString,
    title: SharedString,
    agent: SharedString,
    /// The agent's conversation, once it has one: opening it again goes here.
    conversation: Option<SharedString>,
    /// A terminal agent's folders from its own environment (`CODEX_HOME`, …),
    /// which tell its login.
    agent_dirs: Vec<(String, String)>,
    status: AgentThreadStatus,
    target: AgentTarget,
    /// A terminal agent's terminal's lasting ID.
    lasting_id: Option<uuid::Uuid>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct LiveStatus {
    status: AgentThreadStatus,
    bell: bool,
}

pub struct SessionBar {
    multi_workspace: WeakEntity<MultiWorkspace>,
    focus_handle: FocusHandle,
    width: Option<Pixels>,
    sessions: Vec<Session>,
    groups: Vec<SessionGroup>,
    /// Sessions with a terminal bell the user hasn't looked at yet.
    attention: HashSet<WorkspaceId>,
    /// Sessions with a terminal bell at the last refresh.
    belled: HashSet<WorkspaceId>,
    hovered: Option<WorkspaceId>,
    hovered_group: Option<u64>,
    rename_editor: Entity<Editor>,
    rename_target: Option<RenameTarget>,
    filter_editor: Entity<Editor>,
    /// The search box is showing.
    search_open: bool,
    /// The search's words, lowercased: the bar shows only what matches them.
    filter: String,
    view: ViewFilter,
    search: SearchOptions,
    /// Agents of the loaded sessions, from the last refresh.
    agents: Vec<AgentEntry>,
    /// Terminals of the loaded sessions that run no agent, from the last refresh.
    terminals: Vec<TerminalEntry>,
    /// Agents in the order they first appeared, so the list never reshuffles.
    agents_order: Vec<AgentKey>,
    /// Agent sessions in the order they were dragged into; others follow,
    /// in the order they first appeared.
    agent_order: Vec<AgentPin>,
    /// Agent sessions the user was last in, latest first: the order of the
    /// agents list.
    recent_agents: Vec<AgentPin>,
    /// When each agent last worked, the latest last. Zed's own `updated_at` of
    /// a thread also changes when it is only opened.
    last_active: Vec<(AgentPin, DateTime<Utc>)>,
    /// Agents whose own record of when they last worked was read.
    records_read: HashSet<AgentKey>,
    /// Agents that were running at the last refresh.
    agents_running: HashSet<AgentKey>,
    /// Agents that finished or need input while not being looked at.
    agents_attention: HashSet<AgentKey>,
    /// Agents whose current error was looked at.
    errors_seen: HashSet<AgentKey>,
    /// What was on screen, with the window focused, at the last tick.
    looked_at: HashSet<Looked>,
    /// Terminal agents that finished since the last OS notification check.
    agents_finished: Vec<AgentKey>,
    /// The agent or terminal last focused (a terminal by its view, like a
    /// terminal agent): highlighted when its session is active.
    selected_agent: Option<AgentKey>,
    /// Pinned agents come first in the lists, and closing one asks first.
    pinned_agents: Vec<AgentPin>,
    /// Agent sessions put away under their space's "hidden" line, still
    /// running. One that needs the user comes back.
    hidden_agents: Vec<AgentPin>,
    /// Spaces whose "hidden" line is unfolded.
    unfolded_hidden: HashSet<WorkspaceId>,
    /// The "hidden spaces" line is unfolded.
    hidden_spaces_unfolded: bool,
    /// The agents list's "hidden" line is unfolded.
    hidden_agents_unfolded: bool,
    /// Thread history, shown in place of the session list while open.
    history: Option<(Entity<ThreadsArchiveView>, Subscription)>,
    /// A thread picked in history, waiting for the user to choose its session.
    thread_to_place: Option<ThreadMetadata>,
    /// A warning that an agent outside Zed has the thread to place open.
    thread_open_outside: Option<SharedString>,
    new_form: Option<NewForm>,
    label_view: LabelView,
    /// In the all-spaces view, the labels picked: only spaces with any of
    /// them show. Empty shows all.
    label_filter: Vec<u64>,
    /// In the all-spaces view: only pinned agents show, in the spaces that
    /// have some.
    pinned_only: bool,
    /// A right-click menu is open: rows show no tooltip, which would cover it.
    menu_open: bool,
    /// What and which agent the wizard last started, highlighted first next time.
    new_what: Option<NewWhat>,
    new_agent: Option<agent_ui::Agent>,
    _refresh_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl SessionBar {
    pub fn new(
        multi_workspace: Entity<MultiWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rename_editor = cx.new(|cx| Editor::single_line(window, cx));
        let filter_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search spaces and agent sessions…", window, cx);
            editor
        });
        let bar = cx.entity_id();
        let subscriptions = vec![
            cx.on_release(move |_, cx| AppBadge::set(bar, None, cx)),
            cx.subscribe(
                &filter_editor,
                |this, editor, event: &editor::EditorEvent, cx| {
                    if let editor::EditorEvent::BufferEdited = event {
                        this.filter = editor.read(cx).text(cx).trim().to_lowercase();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &multi_workspace,
                window,
                |this, _, event: &MultiWorkspaceEvent, _window, cx| match event {
                    MultiWorkspaceEvent::ActiveWorkspaceChanged { .. }
                    | MultiWorkspaceEvent::WorkspaceAdded(_) => {
                        this.refresh(cx);
                    }
                    MultiWorkspaceEvent::WorkspaceRemoved(_)
                    | MultiWorkspaceEvent::ProjectGroupsChanged => cx.notify(),
                },
            ),
            cx.subscribe_in(
                &rename_editor,
                window,
                |this, _, event: &editor::EditorEvent, window, cx| {
                    if let editor::EditorEvent::Blurred = event {
                        this.finish_rename(window, cx);
                    }
                },
            ),
        ];

        let refresh_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let refreshed = this.update_in(cx, |this, window, cx| {
                    this.refresh(cx);
                    this.mark_seen(window, cx);
                    this.notify_finished_agents(window, cx);
                    AppBadge::set(cx.entity_id(), Some(this.badge()), cx);
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });

        let mut this = Self {
            multi_workspace: multi_workspace.downgrade(),
            focus_handle: cx.focus_handle(),
            width: None,
            sessions: Vec::new(),
            groups: Vec::new(),
            attention: HashSet::default(),
            belled: HashSet::default(),
            hovered: None,
            hovered_group: None,
            rename_editor,
            rename_target: None,
            filter_editor,
            search_open: false,
            filter: String::new(),
            view: ViewFilter::default(),
            search: SearchOptions::default(),
            agents: Vec::new(),
            terminals: Vec::new(),
            agents_order: Vec::new(),
            agent_order: Vec::new(),
            recent_agents: Vec::new(),
            last_active: Vec::new(),
            records_read: HashSet::default(),
            agents_running: HashSet::default(),
            agents_attention: HashSet::default(),
            errors_seen: HashSet::default(),
            looked_at: HashSet::default(),
            agents_finished: Vec::new(),
            selected_agent: None,
            pinned_agents: Vec::new(),
            hidden_agents: Vec::new(),
            unfolded_hidden: HashSet::default(),
            hidden_spaces_unfolded: false,
            hidden_agents_unfolded: false,
            history: None,
            thread_to_place: None,
            thread_open_outside: None,
            new_form: None,
            label_view: LabelView::default(),
            label_filter: Vec::new(),
            pinned_only: false,
            menu_open: false,
            new_what: None,
            new_agent: None,
            _refresh_task: refresh_task,
            _subscriptions: subscriptions,
        };
        this.refresh(cx);
        this
    }

    fn active_workspace_id(&self, cx: &App) -> Option<WorkspaceId> {
        self.multi_workspace
            .upgrade()?
            .read(cx)
            .workspace()
            .read(cx)
            .database_id()
    }

    fn loaded_workspace(&self, workspace_id: WorkspaceId, cx: &App) -> Option<Entity<Workspace>> {
        self.multi_workspace
            .upgrade()?
            .read(cx)
            .workspace_for_id(workspace_id, cx)
    }

    /// Spaces in the order the bar numbers them: the unlabeled first, then
    /// each label's; a space with several labels where it first appears.
    /// Hidden ones come last.
    fn display_order(&self) -> Vec<WorkspaceId> {
        let mut order = self
            .sessions
            .iter()
            .filter(|session| self.effective_group(session).is_none())
            .map(|session| session.workspace_id)
            .collect::<Vec<_>>();
        for group in &self.groups {
            for session in &self.sessions {
                if session.labels.contains(&group.id) && !order.contains(&session.workspace_id) {
                    order.push(session.workspace_id);
                }
            }
        }
        order.sort_by_key(|workspace_id| self.space_hidden(*workspace_id));
        order
    }

    /// A space's labels that still exist, in the bar's label order.
    fn space_labels(&self, session: &Session) -> Vec<&SessionGroup> {
        self.groups
            .iter()
            .filter(|group| session.labels.contains(&group.id))
            .collect()
    }

    fn label_color(group: &SessionGroup, cx: &App) -> gpui::Hsla {
        cx.theme()
            .players()
            .color_for_participant(group.color.unwrap_or(group.id as u32))
            .cursor
    }

    /// A label's color, as a dot.
    fn label_dot(group: &SessionGroup, cx: &App) -> Div {
        div()
            .flex_none()
            .size_2()
            .rounded_full()
            .bg(Self::label_color(group, cx))
    }

    /// A label as a small colored chip.
    fn label_chip(group: &SessionGroup, cx: &App) -> Div {
        let color = Self::label_color(group, cx);
        div()
            .flex_none()
            .px_1()
            .rounded_sm()
            .border_1()
            .border_color(color.opacity(0.6))
            .bg(color.opacity(0.12))
            .child(Label::new(group.name.clone()).size(LabelSize::Small))
    }

    fn toggle_label_view(&mut self, cx: &mut Context<Self>) {
        self.label_view = match self.label_view {
            LabelView::ByLabel => LabelView::AllSpaces,
            LabelView::AllSpaces => LabelView::ByLabel,
        };
        self.label_filter.clear();
        self.pinned_only = false;
        self.serialize(cx);
    }

    /// Gives a label the next color.
    fn next_label_color(&mut self, group_id: u64, cx: &mut Context<Self>) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.color = Some(group.color.unwrap_or(group.id as u32) + 1);
            self.serialize(cx);
        }
    }

    fn session(&self, workspace_id: WorkspaceId) -> Option<&Session> {
        self.sessions
            .iter()
            .find(|session| session.workspace_id == workspace_id)
    }

    fn session_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut Session> {
        self.sessions
            .iter_mut()
            .find(|session| session.workspace_id == workspace_id)
    }

    /// Loads every saved session at startup, so all of them come back with
    /// their terminals and agents, not only the active one.
    fn restore_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let workspace_ids = self
            .sessions
            .iter()
            .map(|session| session.workspace_id)
            .collect::<Vec<_>>();
        multi_workspace.update(cx, |multi_workspace, cx| {
            for workspace_id in workspace_ids {
                if multi_workspace.workspace_for_id(workspace_id, cx).is_none() {
                    multi_workspace
                        .restore_session(workspace_id, window, cx)
                        .detach_and_log_err(cx);
                }
            }
        });
    }

    fn serialize(&mut self, cx: &mut Context<Self>) {
        cx.emit(SidebarEvent::SerializeNeeded);
        cx.notify();
    }

    /// Adds loaded workspaces that are not sessions yet, updates folder names
    /// and status badges.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let multi_workspace = multi_workspace.read(cx);
        let active_id = multi_workspace.workspace().read(cx).database_id();
        let workspaces = multi_workspace.workspaces().cloned().collect::<Vec<_>>();

        let mut changed = false;
        let mut agents = Vec::new();
        let mut terminals = Vec::new();
        for workspace in &workspaces {
            let Some(workspace_id) = workspace.read(cx).database_id() else {
                continue;
            };
            agents.extend(session_agents(
                workspace,
                workspace_id,
                active_id == Some(workspace_id),
                cx,
            ));
            terminals.extend(session_shells(workspace, workspace_id, cx));
            let folder = folder_label(workspace, cx);
            match self.session_mut(workspace_id) {
                Some(session) => {
                    if !folder.is_empty() && session.folder != folder {
                        session.folder = folder;
                        changed = true;
                    }
                }
                // Only a workspace the user switched to becomes a session.
                // Workspaces opened in the background, such as worktrees an
                // agent creates, do not; their agents are still listed.
                None if Some(workspace_id) != active_id => {}
                None => {
                    let name = self.unique_name(if folder.is_empty() { "Space" } else { &folder });
                    self.sessions.push(Session {
                        workspace_id,
                        name,
                        folder,
                        labels: Vec::new(),
                        group: None,
                        files: Vec::new(),
                        hidden: false,
                        minimized: false,
                    });
                    changed = true;
                }
            }

            // Finished agents mark their own rows, and their space through them.
            let bell = live_status(workspace, cx).bell;
            if bell && self.belled.insert(workspace_id) {
                self.attention.insert(workspace_id);
                if Some(workspace_id) != active_id {
                    changed |= self.set_space_hidden(workspace_id, false);
                }
            }
            if !bell {
                self.belled.remove(&workspace_id);
            }
        }

        changed |= self.track_agents(&agents);
        self.read_agent_records(&agents, cx);
        self.agents = agents;
        self.terminals = terminals;

        if changed {
            self.serialize(cx);
        } else {
            cx.notify();
        }
    }

    /// Notes that an agent worked at `at`, unless it did later too. Whether that
    /// is new.
    fn note_active(&mut self, pin: AgentPin, at: DateTime<Utc>) -> bool {
        if self
            .last_active
            .iter()
            .any(|(other, last)| *other == pin && *last >= at)
        {
            return false;
        }
        self.last_active.retain(|(other, _)| *other != pin);
        self.last_active.push((pin, at));
        self.last_active.sort_by_key(|(_, at)| *at);
        // Closed ones stay a while, as they may be opened again.
        let excess = self.last_active.len().saturating_sub(500);
        self.last_active.drain(..excess);
        true
    }

    /// Reads when agents last worked from their own records, once for each: they
    /// may have worked before this was noted, or outside Zed.
    fn read_agent_records(&mut self, agents: &[AgentEntry], cx: &mut Context<Self>) {
        for agent in agents {
            let Some(conversation) = &agent.conversation else {
                continue;
            };
            if !self.records_read.insert(agent.key) {
                continue;
            }
            let pin = agent.pin();
            let time = agent_ui::agent_connection_store::last_message_time(
                &agent.agent,
                &agent.agent_dirs,
                conversation,
                cx,
            );
            cx.spawn(async move |this, cx| {
                if let Some(at) = time.await {
                    this.update(cx, |this, cx| {
                        if this.note_active(pin, at) {
                            this.serialize(cx);
                        }
                    })
                    .ok();
                }
            })
            .detach();
        }
    }

    /// Notes what changed in the agents since the last refresh: which
    /// finished (they want the user's attention, and a finished terminal
    /// agent an OS notification), and pins of terminal agents that now have a
    /// conversation. Notes when they worked. A hidden one that finished or needs the user, while not
    /// on screen, shows again. Whether anything saved changed.
    fn track_agents(&mut self, agents: &[AgentEntry]) -> bool {
        let mut changed = false;
        for agent in agents {
            let is_running = agent.status == AgentThreadStatus::Running;
            let was_running = if is_running {
                !self.agents_running.insert(agent.key)
            } else {
                self.agents_running.remove(&agent.key)
            };
            // Its start and its end, not every second in between.
            if was_running != is_running {
                changed |= self.note_active(agent.pin(), Utc::now());
            }
            if (was_running && !is_running)
                || agent.status == AgentThreadStatus::WaitingForConfirmation
            {
                self.agents_attention.insert(agent.key);
            }
            let started_to_need_user = matches!(
                agent.status,
                AgentThreadStatus::WaitingForConfirmation | AgentThreadStatus::Error
            ) && self
                .agent(agent.key)
                .is_some_and(|before| before.status != agent.status);
            if ((was_running && !is_running) || started_to_need_user)
                && !self.looked_at.contains(&Looked::Agent(agent.key))
            {
                changed |= self.set_agent_hidden(&agent.pin(), false);
                changed |= self.set_space_hidden(agent.workspace_id, false);
            }
            // The agent panel notifies for its own threads and terminals.
            if was_running && !is_running && matches!(agent.target, AgentTarget::Terminal(_)) {
                self.agents_finished.push(agent.key);
            }
        }
        self.agents_running
            .retain(|key| agents.iter().any(|agent| agent.key == *key));
        self.agents_attention
            .retain(|key| agents.iter().any(|agent| agent.key == *key));
        self.errors_seen.retain(|key| {
            agents
                .iter()
                .any(|agent| agent.key == *key && agent.status == AgentThreadStatus::Error)
        });
        self.agents_order
            .retain(|key| agents.iter().any(|agent| agent.key == *key));
        for agent in agents {
            if !self.agents_order.contains(&agent.key) {
                self.agents_order.push(agent.key);
            }
        }
        // A pinned or hidden agent CLI that now has a conversation stays so by it.
        for agent in agents {
            if let (AgentKey::Terminal(_), Some(conversation), Some(lasting_id)) =
                (agent.key, &agent.conversation, agent.lasting_id)
            {
                let by_terminal = AgentPin::Terminal(agent.workspace_id, lasting_id);
                for pin in self
                    .pinned_agents
                    .iter_mut()
                    .chain(&mut self.hidden_agents)
                    .chain(&mut self.recent_agents)
                    .chain(self.last_active.iter_mut().map(|(pin, _)| pin))
                    .filter(|pin| **pin == by_terminal)
                {
                    *pin = AgentPin::Conversation(conversation.to_string());
                    changed = true;
                }
            }
        }
        changed
    }

    fn unique_name(&self, base: &str) -> String {
        let taken = |name: &str| self.sessions.iter().any(|session| session.name == name);
        if !taken(base) {
            return base.to_string();
        }
        (2..)
            .map(|n| format!("{base} {n}"))
            .find(|name| !taken(name))
            .unwrap_or_else(|| base.to_string())
    }

    fn activate_session_id(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        multi_workspace
            .update(cx, |multi_workspace, cx| {
                multi_workspace.open_session(workspace_id, window, cx)
            })
            .detach_and_prompt_err("Failed to open space", window, cx, |_, _, _| None);
        cx.notify();
    }

    /// A click on a space's line goes to it; on the space the user is already
    /// in, it minimizes or expands it. Coming from another window counts as
    /// going to it, and so does a double click.
    fn click_space(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_there = self.active_workspace_id(cx) == Some(workspace_id)
            && self.looked_at.contains(&Looked::Space(workspace_id));
        if already_there && !self.searching() && !self.pinned_only {
            self.toggle_minimized(workspace_id, cx);
        } else {
            self.activate_session_id(workspace_id, window, cx);
        }
    }

    /// Creates a session after the active one, on `paths` or the active
    /// session's folders. Without a `name`, starts renaming it.
    fn create_session(
        &mut self,
        group: Option<u64>,
        paths: Option<Vec<std::path::PathBuf>>,
        name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<Entity<Workspace>>> {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return Task::ready(Err(anyhow::anyhow!("the window was closed")));
        };
        let previous = self.active_workspace_id(cx);
        let task = multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.new_session(paths, window, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let workspace = task.await?;
            this.update_in(cx, |this, window, cx| {
                this.refresh(cx);
                let Some(workspace_id) = workspace.read(cx).database_id() else {
                    return;
                };
                let Some(index) = this
                    .sessions
                    .iter()
                    .position(|session| session.workspace_id == workspace_id)
                else {
                    return;
                };
                let mut session = this.sessions.remove(index);
                session.labels = group.into_iter().collect();
                let insert_at = previous
                    .filter(|previous| group.is_none() || previous_group(this, *previous) == group)
                    .and_then(|previous| {
                        this.sessions
                            .iter()
                            .position(|session| session.workspace_id == previous)
                    })
                    .map_or(this.sessions.len(), |index| index + 1);
                if let Some(name) = &name {
                    session.name = this.unique_name(name);
                }
                this.sessions.insert(insert_at, session);
                this.serialize(cx);
                if name.is_none() {
                    this.start_rename(RenameTarget::Session(workspace_id), window, cx);
                }
            })?;
            Ok(workspace)
        })
    }

    /// Closes a session, after asking when it has pinned agents.
    fn close_session(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pinned = self
            .agents
            .iter()
            .filter(|agent| agent.workspace_id == workspace_id && self.is_pinned(agent))
            .collect::<Vec<_>>();
        if pinned.is_empty() {
            self.close_session_now(workspace_id, window, cx);
            return;
        }
        let name = self
            .session(workspace_id)
            .map(|session| session.name.clone())
            .unwrap_or_default();
        let titles = pinned
            .iter()
            .map(|agent| agent.title.as_ref())
            .collect::<Vec<_>>()
            .join(", ");
        let pins = pinned.iter().map(|agent| agent.pin()).collect::<Vec<_>>();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Close space \u{201c}{name}\u{201d}?"),
            Some(&format!("Its pinned agents stop too: {titles}.")),
            &["Close Space", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update_in(cx, |this, window, cx| {
                    this.pinned_agents.retain(|pin| !pins.contains(pin));
                    this.close_session_now(workspace_id, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn close_session_now(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let Some(workspace) = self.loaded_workspace(workspace_id, cx) else {
            self.remove_session(workspace_id, cx);
            return;
        };
        let order = self.display_order();
        let index = order.iter().position(|id| *id == workspace_id);
        // A hidden space only when no other is left.
        let neighbor = index.and_then(|index| {
            let next = order.get(index + 1);
            next.filter(|next| !self.space_hidden(**next))
                .or_else(|| index.checked_sub(1).and_then(|index| order.get(index)))
                .or(next)
                .copied()
        });
        let is_active = self.active_workspace_id(cx) == Some(workspace_id);
        if is_active && neighbor.is_none() {
            // A window always shows a session: the last one cannot be closed.
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            if is_active && let Some(neighbor) = neighbor {
                multi_workspace
                    .update_in(cx, |multi_workspace, window, cx| {
                        multi_workspace.open_session(neighbor, window, cx)
                    })?
                    .await?;
            }
            let removed = multi_workspace
                .update_in(cx, |multi_workspace, window, cx| {
                    multi_workspace.remove([workspace], RemovalIntent::CloseProject, window, cx)
                })?
                .await?;
            if removed {
                this.update(cx, |this, cx| this.remove_session(workspace_id, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_prompt_err("Failed to close space", window, cx, |_, _, _| None);
    }

    fn remove_session(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        self.sessions
            .retain(|session| session.workspace_id != workspace_id);
        self.attention.remove(&workspace_id);
        self.belled.remove(&workspace_id);
        self.serialize(cx);
    }

    /// Moves a session one place up or down among the sessions shown with it.
    fn move_session(&mut self, workspace_id: WorkspaceId, up: bool, cx: &mut Context<Self>) {
        let Some(index) = self
            .sessions
            .iter()
            .position(|session| session.workspace_id == workspace_id)
        else {
            return;
        };
        let section = |session: &Session| (session.hidden, self.effective_group(session));
        let own_section = section(&self.sessions[index]);
        let swap_with = if up {
            self.sessions[..index]
                .iter()
                .rposition(|session| section(session) == own_section)
        } else {
            self.sessions[index + 1..]
                .iter()
                .position(|session| section(session) == own_section)
                .map(|offset| index + 1 + offset)
        };
        if let Some(other) = swap_with {
            self.sessions.swap(index, other);
            self.serialize(cx);
        }
    }

    /// The label a space is first shown under: `None` if it has none left.
    fn effective_group(&self, session: &Session) -> Option<u64> {
        self.space_labels(session).first().map(|group| group.id)
    }

    /// Gives a space a label, or takes it away.
    fn toggle_space_label(
        &mut self,
        workspace_id: WorkspaceId,
        label: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.session_mut(workspace_id) {
            match session.labels.iter().position(|id| *id == label) {
                Some(index) => {
                    session.labels.remove(index);
                }
                None => session.labels.push(label),
            }
            self.serialize(cx);
        }
    }

    /// Every label, with whether the space has it. Empty for a workspace that
    /// isn't a space.
    fn label_choices(&self, workspace_id: WorkspaceId) -> Vec<(u64, String, bool)> {
        let Some(session) = self.session(workspace_id) else {
            return Vec::new();
        };
        self.groups
            .iter()
            .map(|group| {
                (
                    group.id,
                    group.name.clone(),
                    session.labels.contains(&group.id),
                )
            })
            .collect()
    }

    fn delete_group(&mut self, group_id: u64, cx: &mut Context<Self>) {
        self.groups.retain(|group| group.id != group_id);
        self.label_filter.retain(|label| *label != group_id);
        for session in &mut self.sessions {
            session.labels.retain(|label| *label != group_id);
        }
        self.serialize(cx);
    }

    fn move_group(&mut self, group_id: u64, up: bool, cx: &mut Context<Self>) {
        let Some(index) = self.groups.iter().position(|group| group.id == group_id) else {
            return;
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            Some(index + 1).filter(|other| *other < self.groups.len())
        };
        if let Some(other) = other {
            self.groups.swap(index, other);
            self.serialize(cx);
        }
    }

    fn toggle_group(&mut self, group_id: u64, cx: &mut Context<Self>) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
            group.collapsed = !group.collapsed;
            self.serialize(cx);
        }
    }

    fn start_rename(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let name = match target {
            RenameTarget::Session(workspace_id) => {
                self.session(workspace_id).map(|s| s.name.clone())
            }
            RenameTarget::Group(group_id) => self
                .groups
                .iter()
                .find(|group| group.id == group_id)
                .map(|group| group.name.clone()),
            RenameTarget::Terminal(entity) => self
                .terminals
                .iter()
                .find(|terminal| terminal.view.entity_id() == entity)
                .map(|terminal| terminal.title.to_string()),
            RenameTarget::Thread(thread_id, _) => self
                .agent(AgentKey::Thread(thread_id))
                .map(|agent| agent.title.to_string()),
        };
        let Some(name) = name else {
            return;
        };
        // The rename box shows in the row, so what folds it away unfolds.
        let agent = match target {
            RenameTarget::Thread(thread_id, _) => self.agent(AgentKey::Thread(thread_id)),
            _ => None,
        };
        let hidden_in = agent
            .filter(|agent| self.is_hidden(agent))
            .map(|agent| agent.workspace_id);
        let row_in = match target {
            RenameTarget::Terminal(entity) => self
                .terminals
                .iter()
                .find(|terminal| terminal.view.entity_id() == entity)
                .map(|terminal| terminal.workspace_id),
            _ => agent.map(|agent| agent.workspace_id),
        };
        let space = match target {
            RenameTarget::Session(workspace_id) => Some(workspace_id),
            _ => row_in,
        };
        if let Some(space) = row_in
            && self.minimized(space)
        {
            self.toggle_minimized(space, cx);
        }
        self.unfolded_hidden.extend(hidden_in);
        self.hidden_spaces_unfolded |= space.is_some_and(|space| self.space_hidden(space));
        self.rename_target = Some(target);
        self.rename_editor.update(cx, |editor, cx| {
            editor.set_text(name, window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    fn finish_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.rename_target.take() else {
            return;
        };
        let name = self.rename_editor.read(cx).text(cx).trim().to_string();
        if !name.is_empty() {
            match target {
                RenameTarget::Session(workspace_id) => {
                    if let Some(session) = self.session_mut(workspace_id) {
                        session.name = name;
                    }
                }
                RenameTarget::Group(group_id) => {
                    if let Some(group) = self.groups.iter_mut().find(|group| group.id == group_id) {
                        group.name = name;
                    }
                }
                // The terminal keeps the name as its tab title.
                RenameTarget::Terminal(entity) => {
                    if let Some(terminal) = self
                        .terminals
                        .iter_mut()
                        .find(|terminal| terminal.view.entity_id() == entity)
                    {
                        terminal.title = name.clone().into();
                        terminal
                            .view
                            .update(cx, |view, cx| view.set_custom_title(Some(name), cx));
                    }
                }
                // The agent keeps the name too, when it can.
                RenameTarget::Thread(thread_id, _) => {
                    let workspace = self
                        .agent(AgentKey::Thread(thread_id))
                        .and_then(|agent| agent.workspace.upgrade());
                    if let Some(panel) =
                        workspace.and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                    {
                        panel.update(cx, |panel, cx| {
                            panel.rename_thread(thread_id, name.into(), window, cx)
                        });
                    }
                }
            }
        }
        if self.rename_editor.read(cx).is_focused(window) {
            self.focus_handle.focus(window, cx);
        }
        self.serialize(cx);
    }

    fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_target.take().is_some() {
            self.focus_handle.focus(window, cx);
            cx.notify();
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_target.is_some() {
            self.finish_rename(window, cx);
        } else if self.new_form.is_some() {
            self.confirm_new(window, cx);
        } else if self.filter_editor.read(cx).is_focused(window) {
            self.open_first_match(window, cx);
        }
    }

    fn cancel(&mut self, _: &menu::Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_target.is_some() {
            self.cancel_rename(window, cx);
        } else if self.new_form.is_some() {
            self.new_back(window, cx);
        } else if !self.filter.is_empty() {
            self.clear_filter(window, cx);
        } else if self.search_open {
            self.toggle_search(window, cx);
        }
    }

    fn clear_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text("", window, cx));
        self.filter.clear();
        cx.notify();
    }

    /// Shows the search box and focuses it, or hides and clears it.
    fn toggle_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = !self.search_open;
        if self.search_open {
            self.filter_editor.focus_handle(cx).focus(window, cx);
        } else {
            self.clear_filter(window, cx);
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    fn searching(&self) -> bool {
        !self.filter.is_empty()
    }

    /// The profiles left out: the search's own while searching, if it has them.
    fn hidden_profiles(&self) -> &[String] {
        match &self.search.hidden_profiles {
            Some(hidden) if self.searching() => hidden,
            _ => &self.view.hidden_profiles,
        }
    }

    fn profile_hidden(&self, profile: &str) -> bool {
        self.hidden_profiles()
            .iter()
            .any(|hidden| hidden == profile)
    }

    /// Every agent profile the bar or History has, for the filter menus.
    fn profiles(&self, cx: &App) -> Vec<String> {
        let mut profiles = self
            .agents
            .iter()
            .map(|agent| agent.agent.to_string())
            .collect::<Vec<_>>();
        if let Some(store) = ThreadMetadataStore::try_global(cx) {
            profiles.extend(
                store
                    .read(cx)
                    .entries()
                    .filter(|thread| !thread.is_draft())
                    .map(|thread| thread.agent_id.0.to_string()),
            );
        }
        profiles.sort_unstable();
        profiles.dedup();
        profiles
    }

    /// Whether a row of a session matches the search: its text and its
    /// session's together contain every word, so "work review" finds the review
    /// thread of the work session. The search options pick which text counts;
    /// the profile always does.
    fn row_matches(
        &self,
        workspace_id: WorkspaceId,
        titles: &[&str],
        profile: &str,
        conversation: Option<&str>,
    ) -> bool {
        let options = &self.search;
        let mut text = vec![profile];
        if let Some(session) = self.session(workspace_id) {
            if options.titles {
                text.extend(
                    self.space_labels(session)
                        .into_iter()
                        .map(|group| group.name.as_str()),
                );
                text.push(&session.name);
            }
            if options.folders {
                text.push(&session.folder);
            }
        }
        if options.titles {
            text.extend(titles);
        }
        if options.conversation_ids {
            text.extend(conversation);
        }
        matches_filter(&self.filter, &text.join(" "))
    }

    fn shows_agent(&self, agent: &AgentEntry) -> bool {
        !self.profile_hidden(&agent.agent)
            && (!self.pinned_only || self.is_pinned(agent))
            && (!self.searching()
                || self.search.sessions
                    && self.row_matches(
                        agent.workspace_id,
                        &[&agent.title],
                        &agent.agent,
                        agent.conversation.as_deref(),
                    ))
    }

    fn shows_terminal(&self, terminal: &TerminalEntry) -> bool {
        !self.view.hide_terminals
            && !self.pinned_only
            && (!self.searching()
                || self.search.sessions
                    && self.row_matches(terminal.workspace_id, &[&terminal.title], "", None))
    }

    fn shows_file(&self, workspace_id: WorkspaceId, path: &Path) -> bool {
        !self.pinned_only
            && (!self.searching()
                || self.search.sessions
                    && self.row_matches(workspace_id, &[&path.to_string_lossy()], "", None))
    }

    /// Every session shows, unless searching: then those that, or one of whose
    /// agents, terminals or files, match.
    fn shows_session(&self, workspace_id: WorkspaceId) -> bool {
        if !self.searching() {
            return true;
        }
        self.search.sessions
            && (self.row_matches(workspace_id, &[], "", None)
                || self
                    .agents
                    .iter()
                    .any(|agent| agent.workspace_id == workspace_id && self.shows_agent(agent))
                || self.terminals.iter().any(|terminal| {
                    terminal.workspace_id == workspace_id && self.shows_terminal(terminal)
                })
                || self.session(workspace_id).is_some_and(|session| {
                    session
                        .files
                        .iter()
                        .any(|path| self.shows_file(workspace_id, path))
                }))
    }

    /// Whether the all-spaces view lists a space: it has a picked label (if
    /// any is picked), a pinned agent (with the Pinned chip), and matches the
    /// search.
    fn listed_in_all_spaces(&self, session: &Session) -> bool {
        let workspace_id = session.workspace_id;
        let has_picked_label = self.label_filter.is_empty()
            || self
                .label_filter
                .iter()
                .any(|label| session.labels.contains(label));
        let has_pinned = !self.pinned_only
            || self
                .agents
                .iter()
                .any(|agent| agent.workspace_id == workspace_id && self.shows_agent(agent));
        has_picked_label && has_pinned && self.shows_session(workspace_id)
    }

    /// While searching: threads in History that match and aren't open in a
    /// session, latest first.
    fn other_threads(&self, cx: &App) -> Vec<ThreadMetadata> {
        let Some(store) = ThreadMetadataStore::try_global(cx) else {
            return Vec::new();
        };
        if !self.searching() || !self.search.history {
            return Vec::new();
        }
        let options = &self.search;
        let mut threads = store
            .read(cx)
            .entries()
            .filter(|thread| !thread.is_draft() && !self.profile_hidden(&thread.agent_id.0))
            .filter(|thread| self.open_agent_index(thread).is_none())
            .filter(|thread| {
                let mut text = vec![thread.agent_id.0.to_string()];
                if options.titles {
                    text.push(thread.display_title().to_string());
                }
                if options.folders {
                    text.extend(
                        thread
                            .folder_paths()
                            .paths()
                            .iter()
                            .map(|path| path.to_string_lossy().into_owned()),
                    );
                }
                if options.conversation_ids {
                    text.extend(thread.session_id.as_ref().map(|id| id.0.to_string()));
                }
                matches_filter(&self.filter, &text.join(" "))
            })
            .cloned()
            .collect::<Vec<_>>();
        threads.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        threads
    }

    /// Enter in the filter opens the first match: an agent, else a terminal,
    /// else a session, else a thread from History. The filter clears.
    fn open_first_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filter.is_empty() {
            return;
        }
        let agent = self
            .sorted_agents()
            .into_iter()
            .find(|(_, agent)| self.shows_agent(agent))
            .map(|(index, _)| index);
        let terminal = self
            .terminals
            .iter()
            .position(|terminal| self.shows_terminal(terminal));
        let session = self
            .display_order()
            .into_iter()
            .find(|workspace_id| self.shows_session(*workspace_id));
        let thread = self.other_threads(cx).into_iter().next();
        self.toggle_search(window, cx);
        if let Some(index) = agent {
            self.activate_agent(index, window, cx);
        } else if let Some(index) = terminal {
            self.activate_terminal(index, window, cx);
        } else if let Some(workspace_id) = session {
            self.activate_session_id(workspace_id, window, cx);
        } else if let Some(thread) = thread {
            self.pick_thread(thread, cx);
        }
    }

    /// Asks which session to open a History thread in (see `place_thread`).
    fn pick_thread(&mut self, thread: ThreadMetadata, cx: &mut Context<Self>) {
        self.thread_open_outside = None;
        self.check_open_outside(&thread, cx);
        self.thread_to_place = Some(thread);
        cx.notify();
    }

    /// Drops a dragged space before another, or at the end (`before: None`).
    /// In the by-label view it also moves from the label it was dragged from
    /// to `to` (`Some(None)`: no label); with `add`, it keeps that label too.
    fn drop_session(
        &mut self,
        dragged: &DraggedSession,
        before: Option<WorkspaceId>,
        to: Option<Option<u64>>,
        add: bool,
        cx: &mut Context<Self>,
    ) {
        let workspace_id = dragged.workspace_id;
        if before == Some(workspace_id) && to == dragged.from {
            return;
        }
        let Some(index) = self
            .sessions
            .iter()
            .position(|session| session.workspace_id == workspace_id)
        else {
            return;
        };
        let mut session = self.sessions.remove(index);
        if let (Some(from), Some(to)) = (dragged.from, to)
            && from != to
        {
            // The new label takes the old one's place, so a move keeps the
            // space where it first appears.
            let place = from
                .filter(|_| !add)
                .and_then(|from| session.labels.iter().position(|id| *id == from));
            if let Some(place) = place {
                session.labels.remove(place);
            }
            if let Some(to) = to
                && !session.labels.contains(&to)
            {
                let place = place.unwrap_or(session.labels.len());
                session.labels.insert(place.min(session.labels.len()), to);
            }
        }
        let insert_at = before
            .and_then(|before| {
                self.sessions
                    .iter()
                    .position(|session| session.workspace_id == before)
            })
            .unwrap_or(self.sessions.len());
        self.sessions.insert(insert_at, session);
        self.serialize(cx);
    }

    fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.thread_to_place = None;
        self.new_form = None;
        if self.history.take().is_some() {
            cx.notify();
            return;
        }
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        let Some(agent_panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
            return;
        };
        let agent_server_store = workspace
            .read(cx)
            .project()
            .read(cx)
            .agent_server_store()
            .downgrade();
        let connection_store = agent_panel.read(cx).connection_store().downgrade();
        let history = cx.new(|cx| {
            ThreadsArchiveView::new(
                workspace.downgrade(),
                connection_store,
                agent_server_store,
                window,
                cx,
            )
        });
        let subscription = cx.subscribe_in(
            &history,
            window,
            |this, _, event: &ThreadsArchiveViewEvent, window, cx| match event {
                ThreadsArchiveViewEvent::Close | ThreadsArchiveViewEvent::NewThread => {
                    this.history = None;
                    cx.notify();
                }
                ThreadsArchiveViewEvent::Activate { thread } => {
                    // A thread already open in a session, as a thread or in a terminal,
                    // is shown there: a second copy would split the conversation.
                    if let Some(index) = this.open_agent_index(thread) {
                        if let Some((history, _)) = this.history.take() {
                            history.update(cx, |history, cx| {
                                history.clear_restoring(&thread.thread_id, cx)
                            });
                        }
                        this.activate_agent(index, window, cx);
                        cx.notify();
                        return;
                    }
                    this.thread_to_place = Some(thread.clone());
                    this.thread_open_outside = None;
                    this.check_open_outside(thread, cx);
                    cx.notify();
                }
                ThreadsArchiveViewEvent::Import => this.show_import_modal(window, cx),
                ThreadsArchiveViewEvent::CancelRestore { .. } => {}
            },
        );
        history.update(cx, |history, cx| history.focus_filter_editor(window, cx));
        self.history = Some((history, subscription));
        cx.notify();
    }

    /// The agent of a loaded session that has this thread's conversation open.
    fn open_agent_index(&self, thread: &ThreadMetadata) -> Option<usize> {
        let conversation = thread.session_id.as_ref().map(|id| id.0.as_ref());
        self.agents.iter().position(|agent| match agent.key {
            AgentKey::Thread(thread_id) if thread_id == thread.thread_id => true,
            _ => conversation.is_some() && agent.conversation.as_deref() == conversation,
        })
    }

    /// Looks for an agent outside Zed that has the thread's conversation open,
    /// to warn before opening a second copy.
    fn check_open_outside(&mut self, thread: &ThreadMetadata, cx: &mut Context<Self>) {
        let Some(conversation) = thread.session_id.as_ref().map(|id| id.0.to_string()) else {
            return;
        };
        let thread_id = thread.thread_id;
        // Where the thread's agent keeps its conversations: its `CODEX_HOME` or
        // `CLAUDE_CONFIG_DIR`, else the CLI's default.
        let agent = thread.agent_id.0.as_ref();
        let home = util::paths::home_dir();
        let folder = |name: &str, default: &str| {
            agent_ui::agent_connection_store::agent_folder(agent, &[], name, cx)
                .unwrap_or_else(|| home.join(default))
        };
        let (codex_home, claude_dir) = match agent_ui::agent_logo(&thread.agent_id, cx) {
            Some(IconName::AiOpenAi) => (Some(folder("CODEX_HOME", ".codex")), None),
            Some(IconName::AiClaude) => (None, Some(folder("CLAUDE_CONFIG_DIR", ".claude"))),
            _ => return,
        };
        let search =
            cx.background_spawn(
                async move { open_outside_zed(&conversation, codex_home, claude_dir) },
            );
        cx.spawn(async move |this, cx| {
            let warning = search.await;
            this.update(cx, |this, cx| {
                if this
                    .thread_to_place
                    .as_ref()
                    .is_some_and(|thread| thread.thread_id == thread_id)
                {
                    this.thread_open_outside = warning.map(Into::into);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the thread picked in history in a session's agent panel: the
    /// given session, or a new one on the thread's folders named after it.
    /// The agent keeps working in the thread's own folders.
    fn place_thread(
        &mut self,
        target: Option<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(thread) = self.thread_to_place.take() else {
            return;
        };
        self.history = None;
        if self.search_open {
            self.toggle_search(window, cx);
        }
        // Opened again, it shows, even if it was closed while hidden.
        if self.set_agent_hidden(&AgentPin::Thread(thread.thread_id), false) {
            self.serialize(cx);
        }
        cx.notify();
        let store = ThreadMetadataStore::global(cx);
        let archived_worktrees = if thread.archived {
            store
                .read(cx)
                .get_archived_worktrees_for_thread(thread.thread_id, cx)
        } else {
            Task::ready(Ok(Vec::new()))
        };
        cx.spawn_in(window, async move |this, cx| {
            // An archived thread's worktrees were removed when it was archived:
            // re-create them, so the thread opens on existing folders.
            let mut path_replacements = Vec::new();
            for row in &archived_worktrees.await? {
                let restored_path = agent_ui::thread_worktree_archive::restore_worktree_via_git(
                    row,
                    thread.remote_connection.as_ref(),
                    &mut *cx,
                )
                .await
                .context("Failed to restore the thread's worktree")?;
                agent_ui::thread_worktree_archive::cleanup_archived_worktree_record(
                    row,
                    thread.remote_connection.as_ref(),
                    &mut *cx,
                )
                .await;
                path_replacements.push((row.worktree_path.clone(), restored_path));
            }
            let thread = cx.update(|_, cx| {
                store.update(cx, |store, cx| {
                    if !path_replacements.is_empty() {
                        store.update_restored_worktree_paths(
                            thread.thread_id,
                            &path_replacements,
                            cx,
                        );
                    }
                    if thread.archived {
                        store.unarchive(thread.thread_id, cx);
                    }
                });
                store
                    .read(cx)
                    .entry(thread.thread_id)
                    .cloned()
                    .unwrap_or(thread)
            })?;

            let open_session = this.update_in(cx, |this, window, cx| match target {
                Some(workspace_id) => match this.multi_workspace.upgrade() {
                    Some(multi_workspace) => multi_workspace.update(cx, |multi_workspace, cx| {
                        multi_workspace.open_session(workspace_id, window, cx)
                    }),
                    None => Task::ready(Err(anyhow::anyhow!("the window was closed"))),
                },
                None => {
                    let paths = thread.folder_paths().paths().to_vec();
                    let name = thread
                        .title
                        .clone()
                        .unwrap_or_else(|| "Thread".into())
                        .to_string();
                    let paths = Some(paths).filter(|paths| !paths.is_empty());
                    this.create_session(None, paths, Some(name), window, cx)
                }
            })?;
            let workspace = open_session.await?;
            cx.update(|window, cx| {
                Sidebar::load_agent_thread_in_workspace(&workspace, &thread, true, window, cx);
            })
        })
        .detach_and_prompt_err(
            "Failed to open the agent session",
            window,
            cx,
            |_, _, _| None,
        );
    }

    /// Zed's agent and the external agents, as the agent panel's new-thread
    /// menu has them, with their names and logos.
    fn agent_choices(&self, cx: &App) -> Vec<(agent_ui::Agent, SharedString, IconName)> {
        let mut choices = vec![(
            agent_ui::Agent::NativeAgent,
            SharedString::from("Zed Agent"),
            IconName::ZedAgent,
        )];
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return choices;
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        let store = workspace
            .read(cx)
            .project()
            .read(cx)
            .agent_server_store()
            .read(cx);
        let registry = AgentRegistryStore::try_global(cx);
        let registry = registry.as_ref().map(|registry| registry.read(cx));
        let mut agents = store
            .external_agents()
            .map(|id| {
                let name = store
                    .agent_display_name(id)
                    .or_else(|| {
                        registry
                            .and_then(|registry| registry.agent(id))
                            .map(|entry| entry.name().clone())
                    })
                    .unwrap_or_else(|| id.0.clone());
                (id.clone(), name, agent_logo(&id.0, cx))
            })
            .collect::<Vec<_>>();
        agents.sort_by_key(|(_, name, _)| name.to_lowercase());
        agent_ui::agent_order::sort_agents(&mut agents, |(id, _, _)| id, cx);
        choices.extend(
            agents
                .into_iter()
                .map(|(id, name, icon)| (id.into(), name, icon)),
        );
        choices
    }

    /// Opens the "New" wizard at its first step, or straight at a new
    /// session's details (in `group`) when `what` is given.
    fn open_new_form(
        &mut self,
        what: Option<NewWhat>,
        group: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let folders = self
            .multi_workspace
            .upgrade()
            .map(|multi_workspace| {
                multi_workspace
                    .read(cx)
                    .workspace()
                    .read(cx)
                    .root_paths(cx)
                    .iter()
                    .map(|path| path.to_path_buf())
                    .collect()
            })
            .unwrap_or_default();
        self.history = None;
        self.thread_to_place = None;
        self.new_form = Some(NewForm {
            step: NewStep::What,
            what: what.or(self.new_what).unwrap_or(NewWhat::Agent),
            agent: self.new_agent.clone(),
            session: self.active_workspace_id(cx),
            folders,
            group,
            name: cx.new(|cx| Editor::single_line(window, cx)),
            in_space: false,
            selected: 0,
        });
        let step = if what.is_some() {
            NewStep::Details
        } else {
            NewStep::What
        };
        self.new_go(step, window, cx);
    }

    /// Starts an agent or a terminal in a space: a terminal at once, an agent
    /// after choosing which.
    fn new_in_space(
        &mut self,
        what: NewWhat,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_new_form(Some(what), None, window, cx);
        let Some(form) = &mut self.new_form else {
            return;
        };
        form.session = Some(workspace_id);
        form.in_space = true;
        match what {
            NewWhat::Agent => self.new_go(NewStep::Agent, window, cx),
            _ => self.submit_new(window, cx),
        }
    }

    /// Switches to the space and opens a terminal in its editor area, in the
    /// space's folder, as `workspace: new center terminal` does.
    fn new_center_terminal(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let open_session = multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.open_session(workspace_id, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let workspace = open_session.await?;
            cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    TerminalView::deploy(
                        workspace,
                        &workspace::NewCenterTerminal::default(),
                        window,
                        cx,
                    )
                })
            })
        })
        .detach_and_prompt_err("Failed to open the terminal", window, cx, |_, _, _| None);
    }

    /// Shows a step, with its likeliest choice highlighted: what and which
    /// agent were started last, the session you're on.
    fn new_go(&mut self, step: NewStep, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.new_form else {
            return;
        };
        form.step = step;
        let (what, agent, session) = (form.what, form.agent.clone(), form.session);
        let rows = self.new_rows(cx);
        let selected = rows
            .iter()
            .position(|row| match &row.pick {
                NewPick::What(candidate) => *candidate == what,
                NewPick::Agent(candidate) => Some(candidate) == agent.as_ref(),
                NewPick::Session(candidate) => *candidate == session,
            })
            // No agent picked before: the first external one.
            .unwrap_or(if step == NewStep::Agent && rows.len() > 1 {
                1
            } else {
                0
            });
        let Some(form) = &mut self.new_form else {
            return;
        };
        form.selected = selected;
        if step == NewStep::Details {
            let placeholder = match form.what {
                NewWhat::Group => "Label name".to_string(),
                _ => form
                    .folders
                    .first()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Space name".to_string()),
            };
            let name = form.name.clone();
            name.update(cx, |editor, cx| {
                editor.set_placeholder_text(&placeholder, window, cx)
            });
            name.focus_handle(cx).focus(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    /// The choices of the current step.
    fn new_rows(&self, cx: &App) -> Vec<NewRow> {
        let Some(form) = &self.new_form else {
            return Vec::new();
        };
        let row = |pick, icon, label: &str, detail: &str| NewRow {
            pick,
            icon,
            label: label.to_string().into(),
            detail: Some(detail.to_string().into()),
            space: None,
        };
        match form.step {
            NewStep::What => vec![
                row(
                    NewPick::What(NewWhat::Agent),
                    IconName::ZedAgent,
                    "Agent session",
                    "A conversation with an AI agent: Claude, Codex, OpenCode…",
                ),
                row(
                    NewPick::What(NewWhat::Session),
                    IconName::Plus,
                    "Space",
                    "A place for one piece of work: its own folder, open tabs, agent sessions and terminals.",
                ),
                row(
                    NewPick::What(NewWhat::Group),
                    IconName::Folder,
                    "Label",
                    "A name you put on spaces to sort them, like \"work\" or \"personal\". A space can have several.",
                ),
                row(
                    NewPick::What(NewWhat::Terminal),
                    IconName::Terminal,
                    "Terminal",
                    "A shell in a folder.",
                ),
            ],
            NewStep::Agent => self
                .agent_choices(cx)
                .into_iter()
                .map(|(agent, name, icon)| NewRow {
                    pick: NewPick::Agent(agent),
                    icon,
                    label: name,
                    detail: None,
                    space: None,
                })
                .collect(),
            NewStep::Where => {
                let mut rows = self
                    .display_order()
                    .into_iter()
                    .enumerate()
                    .filter_map(|(number, workspace_id)| {
                        let session = self.session(workspace_id)?;
                        // The full paths, to check where it will work.
                        let folder = self
                            .loaded_workspace(workspace_id, cx)
                            .map(|workspace| {
                                let paths = workspace.read(cx).root_paths(cx);
                                paths_label(
                                    &paths
                                        .iter()
                                        .map(|path| path.to_path_buf())
                                        .collect::<Vec<_>>(),
                                )
                            })
                            .filter(|paths| !paths.is_empty())
                            .unwrap_or_else(|| session.folder.clone());
                        Some(NewRow {
                            pick: NewPick::Session(Some(workspace_id)),
                            icon: IconName::Screen,
                            label: session.name.clone().into(),
                            detail: Some(folder.into())
                                .filter(|folder: &SharedString| !folder.is_empty()),
                            space: Some((number, session.labels.clone())),
                        })
                    })
                    .collect::<Vec<_>>();
                rows.push(row(
                    NewPick::Session(None),
                    IconName::Plus,
                    "New space…",
                    "Pick its folder, name and label next.",
                ));
                rows
            }
            NewStep::Details => Vec::new(),
        }
    }

    /// Takes the highlighted choice, or makes what the details describe.
    fn confirm_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_form else {
            return;
        };
        if form.step == NewStep::Details {
            self.submit_new(window, cx);
        } else {
            let selected = form.selected;
            self.new_pick(selected, window, cx);
        }
    }

    fn new_pick(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.new_rows(cx).into_iter().nth(index) else {
            return;
        };
        let Some(form) = &mut self.new_form else {
            return;
        };
        let next = match row.pick {
            NewPick::What(what) => {
                form.what = what;
                match what {
                    NewWhat::Agent => NewStep::Agent,
                    NewWhat::Terminal => NewStep::Where,
                    NewWhat::Session | NewWhat::Group => NewStep::Details,
                }
            }
            NewPick::Agent(agent) => {
                form.agent = Some(agent);
                if form.in_space {
                    self.submit_new(window, cx);
                    return;
                }
                NewStep::Where
            }
            NewPick::Session(Some(workspace_id)) => {
                form.session = Some(workspace_id);
                self.submit_new(window, cx);
                return;
            }
            NewPick::Session(None) => {
                form.session = None;
                NewStep::Details
            }
        };
        self.new_go(next, window, cx);
    }

    /// One step back; from the first, closes the wizard.
    fn new_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.new_form else {
            return;
        };
        let previous = match (form.step, form.what) {
            (NewStep::What, _) => None,
            (NewStep::Agent, _) if form.in_space => None,
            (NewStep::Agent, _) => Some(NewStep::What),
            (NewStep::Where, NewWhat::Agent) => Some(NewStep::Agent),
            (NewStep::Where, _) => Some(NewStep::What),
            (NewStep::Details, NewWhat::Agent | NewWhat::Terminal) => Some(NewStep::Where),
            (NewStep::Details, _) => Some(NewStep::What),
        };
        match previous {
            Some(step) => self.new_go(step, window, cx),
            None => {
                self.new_form = None;
                self.focus_handle.focus(window, cx);
                cx.notify();
            }
        }
    }

    fn new_select(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.new_rows(cx).len() as isize;
        if let Some(form) = &mut self.new_form
            && count > 0
        {
            form.selected = (form.selected as isize + step).rem_euclid(count) as usize;
            cx.notify();
        }
    }

    /// Asks for a new session's folder.
    /// "Change…": Zed's project picker, where a project or folder sets the
    /// new space's folder instead of opening it.
    fn render_new_folder_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let multi_workspace = self.multi_workspace.clone();
        PopoverMenu::new("session-bar-new-folder-menu")
            .menu(move |window, cx| {
                let multi_workspace = multi_workspace.upgrade()?;
                let (workspace, groups) = {
                    let multi_workspace = multi_workspace.read(cx);
                    (
                        multi_workspace.workspace().downgrade(),
                        multi_workspace.project_group_keys(),
                    )
                };
                let this = this.clone();
                Some(recent_projects::RecentProjects::pick_folders(
                    workspace,
                    groups,
                    move |paths, window, cx| {
                        this.update(cx, |this, cx| {
                            if let Some(form) = &mut this.new_form {
                                form.folders = paths;
                                // The name's placeholder follows the folder.
                                this.new_go(NewStep::Details, window, cx);
                            }
                        })
                        .ok();
                    },
                    window,
                    cx,
                ))
            })
            .trigger(
                Button::new("session-bar-new-folder", "Change…")
                    .style(ButtonStyle::Subtle)
                    .label_size(LabelSize::Small),
            )
            .anchor(gpui::Anchor::TopRight)
    }

    /// Makes what the wizard describes, and closes it.
    fn submit_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = self.new_form.take() else {
            return;
        };
        cx.notify();
        let typed = form.name.read(cx).text(cx).trim().to_string();
        let folder_name = form
            .folders
            .first()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let name = Some(typed).filter(|name| !name.is_empty());
        match form.what {
            NewWhat::Agent | NewWhat::Terminal => {
                self.new_what = Some(form.what);
                let agent = match form.what {
                    NewWhat::Agent => {
                        let agent = form.agent.unwrap_or_default();
                        self.new_agent = Some(agent.clone());
                        Some(agent)
                    }
                    _ => None,
                };
                self.serialize(cx);
                let open_session = match form.session {
                    Some(workspace_id) => match self.multi_workspace.upgrade() {
                        Some(multi_workspace) => {
                            multi_workspace.update(cx, |multi_workspace, cx| {
                                multi_workspace.open_session(workspace_id, window, cx)
                            })
                        }
                        None => return,
                    },
                    None => self.create_session(
                        form.group,
                        Some(form.folders),
                        Some(name.or(folder_name).unwrap_or_else(|| "Space".to_string())),
                        window,
                        cx,
                    ),
                };
                cx.spawn_in(window, async move |_, cx| {
                    let workspace = open_session.await?;
                    cx.update(|window, cx| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.focus_panel::<AgentPanel>(window, cx);
                            let Some(panel) = workspace.panel::<AgentPanel>(cx) else {
                                return;
                            };
                            panel.update(cx, |panel, cx| match agent {
                                Some(agent) => panel.new_agent_thread(agent, window, cx),
                                None => panel.new_terminal(
                                    Some(workspace),
                                    AgentThreadSource::AgentPanel,
                                    window,
                                    cx,
                                ),
                            });
                        })
                    })
                })
                .detach_and_prompt_err(
                    "Failed to start the agent",
                    window,
                    cx,
                    |_, _, _| None,
                );
            }
            NewWhat::Session => {
                let name = name.or(folder_name).unwrap_or_else(|| "Space".to_string());
                self.create_session(form.group, Some(form.folders), Some(name), window, cx)
                    .detach_and_prompt_err("Failed to create space", window, cx, |_, _, _| None);
            }
            NewWhat::Group => {
                let id = self
                    .groups
                    .iter()
                    .map(|group| group.id)
                    .max()
                    .map_or(1, |id| id + 1);
                let taken = |name: &str| self.groups.iter().any(|group| group.name == name);
                let name = name
                    .or_else(|| {
                        (1..)
                            .map(|n| format!("Label {n}"))
                            .find(|name| !taken(name))
                    })
                    .unwrap_or_default();
                self.groups.push(SessionGroup {
                    id,
                    name,
                    collapsed: false,
                    color: None,
                });
                self.serialize(cx);
                self.focus_handle.focus(window, cx);
            }
        }
    }

    /// The "New" wizard: the choices so far, the question with what it means,
    /// then its choices (↑↓ and Enter) or, last, a new session's or group's
    /// details. Esc goes back a step.
    fn render_new_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = &self.new_form else {
            return div().into_any_element();
        };
        let what_label = match form.what {
            NewWhat::Agent => "Agent session",
            NewWhat::Terminal => "Terminal",
            NewWhat::Session => "Space",
            NewWhat::Group => "Label",
        };
        let agent_name = form.agent.as_ref().and_then(|picked| {
            self.agent_choices(cx)
                .into_iter()
                .find(|(agent, _, _)| agent == picked)
                .map(|(_, name, _)| name)
        });
        let mut trail = vec![SharedString::from("New")];
        if form.step != NewStep::What {
            trail.push(what_label.into());
        }
        if matches!(form.step, NewStep::Where | NewStep::Details) && form.what == NewWhat::Agent {
            trail.extend(agent_name);
        }
        if form.step == NewStep::Details && matches!(form.what, NewWhat::Agent | NewWhat::Terminal)
        {
            trail.push("New space".into());
        }
        let (title, explanation) = match (form.step, form.what) {
            (NewStep::What, _) => ("What do you want to start?", None),
            (NewStep::Agent, _) => ("Which agent?", Some("Each has its own login and settings.")),
            (NewStep::Where, _) => (
                "Where should it work?",
                Some("In a space: it starts in the space's folder and is listed under it."),
            ),
            (NewStep::Details, NewWhat::Group) => (
                "New label",
                Some("Put it on spaces: right-click a space, or drag it onto the label."),
            ),
            (NewStep::Details, _) => (
                "New space",
                Some("A space keeps its own folder, open tabs, agent sessions and terminals."),
            ),
        };
        let colors = cx.theme().colors();
        let (selected_bg, hover_bg, border) = (
            colors.element_hover,
            colors.ghost_element_hover,
            colors.border_variant,
        );
        let mut rows: Vec<AnyElement> = Vec::new();
        // The external agents as listed, for moving one among them.
        let listed_agents = self
            .agent_choices(cx)
            .into_iter()
            .filter_map(|(agent, _, _)| match agent {
                agent_ui::Agent::Custom { id } => Some(id),
                _ => None,
            })
            .collect::<Vec<_>>();
        for (index, row) in self.new_rows(cx).into_iter().enumerate() {
            let movable_agent = match &row.pick {
                NewPick::Agent(agent_ui::Agent::Custom { id }) if form.step == NewStep::Agent => {
                    Some(id.clone())
                }
                _ => None,
            };
            let (icon, title) = match &row.space {
                Some((number, labels)) => (
                    Label::new((number + 1).to_string())
                        .color(Color::Muted)
                        .into_any_element(),
                    h_flex()
                        .min_w_0()
                        .gap_1p5()
                        .child(Label::new(row.label).truncate())
                        .children(
                            self.groups
                                .iter()
                                .filter(|group| labels.contains(&group.id))
                                .map(|group| Self::label_chip(group, cx)),
                        )
                        .into_any_element(),
                ),
                None => (
                    Icon::new(row.icon)
                        .size(IconSize::Small)
                        .color(Color::Muted)
                        .into_any_element(),
                    Label::new(row.label).into_any_element(),
                ),
            };
            let row = h_flex()
                .id(("session-bar-new-row", index))
                .items_start()
                .gap_2()
                .px_2()
                .py_1()
                .rounded_sm()
                .cursor_pointer()
                .when(index == form.selected, |row| row.bg(selected_bg))
                .hover(|style| style.bg(hover_bg))
                .child(div().pt_0p5().w_4().flex().justify_center().child(icon))
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .child(title)
                        .children(row.detail.map(|detail| {
                            Label::new(detail)
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                        })),
                )
                .on_click(cx.listener(move |this, _, window, cx| this.new_pick(index, window, cx)));
            let Some(agent) = movable_agent else {
                rows.push(row.into_any_element());
                continue;
            };
            let border_focused = cx.theme().colors().border_focused;
            let row = row
                .on_drag(DraggedAgentProfile(agent.clone()), |dragged, _, _, cx| {
                    cx.new(|_| dragged.clone())
                })
                .drag_over::<DraggedAgentProfile>(move |style, _, _, _| {
                    style.border_t_2().border_color(border_focused)
                })
                .on_drop({
                    let (target, listed) = (agent.clone(), listed_agents.clone());
                    cx.listener(move |_, dragged: &DraggedAgentProfile, _, cx| {
                        agent_ui::agent_order::place_agent_before(&dragged.0, &target, &listed, cx);
                        cx.notify();
                    })
                });
            let this = cx.weak_entity();
            let listed = listed_agents.clone();
            rows.push(
                right_click_menu(("session-bar-new-agent-menu", index))
                    .trigger(move |_, _, _| row)
                    .menu(move |window, cx| {
                        let (this, agent, listed) = (this.clone(), agent.clone(), listed.clone());
                        track_menu(this.clone(), window, cx, move |menu, _, _| {
                            let entry = |up: bool| {
                                let (this, agent, listed) =
                                    (this.clone(), agent.clone(), listed.clone());
                                move |_: &mut Window, cx: &mut App| {
                                    agent_ui::agent_order::move_agent(&agent, up, &listed, cx);
                                    this.update(cx, |_, cx| cx.notify()).ok();
                                }
                            };
                            menu.entry("Move Up", None, entry(true)).entry(
                                "Move Down",
                                None,
                                entry(false),
                            )
                        })
                    })
                    .into_any_element(),
            );
        }
        let details = form.step == NewStep::Details;
        let field = |label: &'static str| {
            div()
                .pt_2()
                .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
        };
        let folders = form
            .folders
            .iter()
            .map(|path| path.compact().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        let submit_label = if matches!(form.what, NewWhat::Agent | NewWhat::Terminal) {
            "Start"
        } else {
            "Create"
        };
        v_flex()
            .id("session-bar-new")
            .flex_1()
            .p_2()
            .gap_1()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        IconButton::new("session-bar-new-back", IconName::ArrowLeft)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::text(if form.step == NewStep::What {
                                "Close"
                            } else {
                                "Back"
                            }))
                            .on_click(cx.listener(|this, _, window, cx| this.new_back(window, cx))),
                    )
                    .child(
                        Label::new(trail.join(" › "))
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
            )
            .child(
                div()
                    .pt_1()
                    .child(Label::new(title).weight(gpui::FontWeight::SEMIBOLD)),
            )
            .children(explanation.map(|explanation| {
                Label::new(explanation)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            }))
            .child(div().pt_1().child(v_flex().gap_px().children(rows)))
            .when(details, |panel| {
                panel
                    .child(field("Name"))
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(border)
                            .child(form.name.clone()),
                    )
                    .when(form.what != NewWhat::Group, |panel| {
                        panel
                            .child(field("Folder"))
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(Label::new(folders).truncate()),
                                    )
                                    .child(self.render_new_folder_picker(cx)),
                            )
                            .child(field("Label"))
                            .child(self.render_new_group_picker(form, cx))
                    })
                    .child(
                        h_flex().pt_3().justify_end().child(
                            Button::new("session-bar-new-submit", submit_label)
                                .style(ButtonStyle::Filled)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.submit_new(window, cx)),
                                ),
                        ),
                    )
            })
            .into_any_element()
    }

    /// A new session's group, none by default.
    fn render_new_group_picker(&self, form: &NewForm, cx: &mut Context<Self>) -> impl IntoElement {
        let groups = self
            .groups
            .iter()
            .map(|group| (group.id, SharedString::from(group.name.clone())))
            .collect::<Vec<_>>();
        let label = form
            .group
            .and_then(|picked| groups.iter().find(|(id, _)| *id == picked))
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| "No label".into());
        let this = cx.weak_entity();
        PopoverMenu::new("session-bar-new-group")
            .full_width(true)
            .trigger(
                ButtonLike::new("session-bar-new-group-button")
                    .style(ButtonStyle::Outlined)
                    .full_width()
                    .child(
                        h_flex()
                            .w_full()
                            .px_1()
                            .gap_1p5()
                            .text_left()
                            .child(
                                Icon::new(IconName::Folder)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(div().flex_1().min_w_0().child(Label::new(label).truncate()))
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                    ),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                let groups = groups.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let pick = |group: Option<u64>| {
                        let this = this.clone();
                        move |_: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| {
                                if let Some(form) = &mut this.new_form {
                                    form.group = group;
                                    cx.notify();
                                }
                            })
                            .ok();
                        }
                    };
                    menu = menu.entry("No label", None, pick(None));
                    for (id, name) in groups.clone() {
                        menu = menu.entry(name, None, pick(Some(id)));
                    }
                    menu
                }))
            })
    }

    /// The open sessions as rows to pick from, in bar order under their
    /// group's name, with their folders.
    fn render_session_choices(
        &self,
        id: &'static str,
        on_pick: impl Fn(&mut Self, WorkspaceId, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let mut choices = Vec::new();
        let mut current_group = None;
        for (number, workspace_id) in self.display_order().into_iter().enumerate() {
            let Some(session) = self.session(workspace_id) else {
                continue;
            };
            let group = self.effective_group(session);
            if group != current_group {
                current_group = group;
                let group_name = self
                    .groups
                    .iter()
                    .find(|candidate| Some(candidate.id) == group)
                    .map(|group| group.name.clone());
                choices.extend(
                    group_name
                        .map(|name| {
                            h_flex()
                                .px_2()
                                .pt_1()
                                .gap_1()
                                .child(
                                    Icon::new(IconName::Folder)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(name)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                        })
                        .map(IntoElement::into_any_element),
                );
            }
            let row_indent = if group.is_some() { px(14.) } else { px(0.) };
            // The full paths, to check where the agent will work; the folder
            // names for a session not loaded yet.
            let folder = self
                .loaded_workspace(workspace_id, cx)
                .map(|workspace| {
                    workspace
                        .read(cx)
                        .root_paths(cx)
                        .iter()
                        .map(|path| path.compact().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|paths| !paths.is_empty())
                .unwrap_or_else(|| session.folder.clone());
            choices.push(
                placement_option((id, number).into(), cx)
                    .pl(px(8.) + row_indent)
                    .child(
                        Label::new((number + 1).to_string())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(Label::new(session.name.clone()).truncate())
                            .when(!folder.is_empty(), |row| {
                                row.child(
                                    Label::new(folder)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                )
                            }),
                    )
                    .child(
                        div().visible_on_hover("place-thread-option").child(
                            Icon::new(IconName::ArrowRight)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .on_click(cx.listener({
                        let on_pick = on_pick.clone();
                        move |this, _, window, cx| on_pick(this, workspace_id, window, cx)
                    }))
                    .into_any_element(),
            );
        }
        choices
    }

    fn render_thread_placement(
        &self,
        thread: &ThreadMetadata,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let title = thread.title.clone().unwrap_or_else(|| "Thread".into());
        let folders = thread
            .folder_paths()
            .paths()
            .iter()
            .filter_map(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(", ");
        let thread_card = v_flex()
            .mx_2()
            .p_2()
            .gap_0p5()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .bg(colors.element_background)
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        Icon::new(IconName::Thread)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(title)
                            .weight(gpui::FontWeight::SEMIBOLD)
                            .truncate(),
                    ),
            )
            .child(
                Label::new(if folders.is_empty() {
                    thread.agent_id.0.to_string()
                } else {
                    format!("{} · keeps working in {folders}", thread.agent_id.0)
                })
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(),
            );

        let list = v_flex()
            .id("session-bar-place-thread")
            .flex_1()
            .py_2()
            .px_1()
            .overflow_y_scroll()
            .child(
                div().px_2().pb_2().child(
                    Label::new("Where should this agent session open?")
                        .weight(gpui::FontWeight::SEMIBOLD),
                ),
            )
            .child(thread_card)
            .when_some(self.thread_open_outside.clone(), |list, warning| {
                list.child(
                    h_flex()
                        .mx_2()
                        .mt_2()
                        .p_2()
                        .gap_1p5()
                        .items_start()
                        .rounded_md()
                        .bg(cx.theme().status().warning_background)
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(warning).size(LabelSize::Small)),
                        ),
                )
            })
            .child(placement_section("Existing space"))
            .children(self.render_session_choices(
                "place-thread-session",
                |this, workspace_id, window, cx| this.place_thread(Some(workspace_id), window, cx),
                cx,
            ));
        list.child(placement_section("Or"))
            .child(
                placement_option("place-thread-new".into(), cx)
                    .child(
                        Icon::new(IconName::Plus)
                            .size(IconSize::Small)
                            .color(Color::Accent),
                    )
                    .child(
                        v_flex().min_w_0().child(Label::new("New space")).child(
                            Label::new("Named after the agent session")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .on_click(
                        cx.listener(|this, _, window, cx| this.place_thread(None, window, cx)),
                    ),
            )
            .child(
                h_flex().px_2().pt_3().justify_end().child(
                    Button::new("place-thread-cancel", "Cancel")
                        .style(ButtonStyle::Subtle)
                        .on_click(cx.listener(|this, _, _, cx| {
                            // History marks a picked thread as restoring and ignores
                            // clicks on it until cleared.
                            if let (Some(thread), Some((history, _))) =
                                (this.thread_to_place.take(), &this.history)
                            {
                                history.update(cx, |history, cx| {
                                    history.clear_restoring(&thread.thread_id, cx)
                                });
                            }
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    fn show_import_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let Some(agent_registry_store) = AgentRegistryStore::try_global(cx) else {
            return;
        };
        let workspace = multi_workspace.read(cx).workspace().clone();
        let agent_server_store = workspace
            .read(cx)
            .project()
            .read(cx)
            .agent_server_store()
            .clone();
        let workspace_handle = workspace.downgrade();
        let multi_workspace = self.multi_workspace.clone();
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, |window, cx| {
                ThreadImportModal::new(
                    agent_server_store,
                    agent_registry_store,
                    workspace_handle,
                    multi_workspace,
                    window,
                    cx,
                )
            });
        });
    }

    fn agent(&self, key: AgentKey) -> Option<&AgentEntry> {
        self.agents.iter().find(|agent| agent.key == key)
    }

    fn is_pinned(&self, agent: &AgentEntry) -> bool {
        self.pinned_agents.contains(&agent.pin())
    }

    fn toggle_agent_pin(&mut self, key: AgentKey, cx: &mut Context<Self>) {
        let Some(pin) = self.agent(key).map(AgentEntry::pin) else {
            return;
        };
        if let Some(index) = self.pinned_agents.iter().position(|pinned| *pinned == pin) {
            self.pinned_agents.remove(index);
        } else {
            self.pinned_agents.push(pin);
        }
        self.serialize(cx);
    }

    fn is_hidden(&self, agent: &AgentEntry) -> bool {
        self.hidden_agents.contains(&agent.pin())
    }

    fn space_hidden(&self, workspace_id: WorkspaceId) -> bool {
        self.session(workspace_id)
            .is_some_and(|session| session.hidden)
    }

    /// Hides or shows an agent session; whether that changed anything.
    fn set_agent_hidden(&mut self, pin: &AgentPin, hidden: bool) -> bool {
        let was_hidden = self.hidden_agents.contains(pin);
        if hidden && !was_hidden {
            self.hidden_agents.push(pin.clone());
        } else if !hidden {
            self.hidden_agents.retain(|other| other != pin);
        }
        was_hidden != hidden
    }

    /// Hides or shows a space; whether that changed anything.
    fn set_space_hidden(&mut self, workspace_id: WorkspaceId, hidden: bool) -> bool {
        let Some(session) = self.session_mut(workspace_id) else {
            return false;
        };
        if session.hidden == hidden {
            return false;
        }
        session.hidden = hidden;
        // Among the hidden ones it takes one line, until expanded there.
        session.minimized = hidden;
        true
    }

    fn toggle_agent_hidden(&mut self, key: AgentKey, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(key) else {
            return;
        };
        let (pin, hide) = (agent.pin(), !self.is_hidden(agent));
        self.set_agent_hidden(&pin, hide);
        if hide {
            // Nothing out of sight keeps marking its space.
            self.agents_attention.remove(&key);
        }
        self.serialize(cx);
    }

    fn toggle_space_hidden(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        self.set_space_hidden(workspace_id, !self.space_hidden(workspace_id));
        self.serialize(cx);
    }

    /// Whether a space shows only its own line. A search, and the Pinned chip,
    /// show what they find in it.
    fn minimized(&self, workspace_id: WorkspaceId) -> bool {
        !self.searching()
            && !self.pinned_only
            && self
                .session(workspace_id)
                .is_some_and(|session| session.minimized)
    }

    fn toggle_minimized(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        if let Some(session) = self.session_mut(workspace_id) {
            session.minimized = !session.minimized;
            self.serialize(cx);
        }
    }

    /// Exits an agent panel thread: stops it and closes it, keeping it in
    /// History. A pinned one asks first, and loses its pin.
    fn exit_agent(&mut self, key: AgentKey, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(key) else {
            return;
        };
        let (AgentKey::Thread(thread_id), Some(workspace)) = (agent.key, agent.workspace.upgrade())
        else {
            return;
        };
        let exit = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            this.pinned_agents
                .retain(|pin| *pin != AgentPin::Thread(thread_id));
            this.set_agent_hidden(&AgentPin::Thread(thread_id), false);
            this.serialize(cx);
            if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.exit_thread_asking(thread_id, window, cx)
                });
            }
        };
        if !self.is_pinned(agent) {
            exit(self, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Exit pinned agent \u{201c}{}\u{201d}?", agent.title),
            Some("It stays in History."),
            &["Exit Thread", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update_in(cx, |this, window, cx| exit(this, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Forks an agent panel thread into a new one in its session, which it shows.
    fn fork_agent(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let key = AgentKey::Thread(thread_id);
        let Some(index) = self.agents.iter().position(|agent| agent.key == key) else {
            return;
        };
        let Some(workspace) = self.agents[index].workspace.upgrade() else {
            return;
        };
        self.activate_agent(index, window, cx);
        if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
            panel.update(cx, |panel, cx| panel.fork_thread(thread_id, window, cx));
        }
    }

    /// Empties an agent panel thread, once confirmed, and shows it: its old
    /// conversation is deleted.
    fn start_agent_fresh(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = AgentKey::Thread(thread_id);
        let Some(agent) = self.agent(key) else {
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Start \u{201c}{}\u{201d} fresh?", agent.title),
            Some(
                "Its conversation is deleted from disk, which can't be undone. \
                 The agent session stays, empty, with its name and place.",
            ),
            &["Delete and Start Fresh", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let Some(index) = this.agents.iter().position(|agent| agent.key == key) else {
                    return;
                };
                let Some(panel) = this.agents[index]
                    .workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                else {
                    return;
                };
                panel.update(cx, |panel, cx| panel.start_fresh(thread_id, window, cx));
                this.activate_agent(index, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Deletes an agent panel thread and its conversation for good, once
    /// confirmed. Enter cancels: there is no way back.
    fn delete_agent(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        let key = AgentKey::Thread(thread_id);
        let Some(agent) = self.agent(key) else {
            return;
        };
        let working = if agent.status == AgentThreadStatus::Running {
            "It is still working. "
        } else {
            ""
        };
        let answer = window.prompt(
            PromptLevel::Critical,
            &format!("Delete \u{201c}{}\u{201d} for good?", agent.title),
            Some(&format!(
                "{working}Delete means delete: the whole conversation is erased from disk. \
                 It won't be in History or in the agent's own list of sessions, and this \
                 can't be undone.\n\nThe agent stops and its terminals close. Files it \
                 changed stay as they are.",
            )),
            &["Cancel", "Delete Forever"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() != Some(1) {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let Some(panel) = this
                    .agent(key)
                    .and_then(|agent| agent.workspace.upgrade())
                    .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                else {
                    return;
                };
                let pin = AgentPin::Thread(thread_id);
                this.pinned_agents.retain(|other| *other != pin);
                this.set_agent_hidden(&pin, false);
                this.serialize(cx);
                panel.update(cx, |panel, cx| panel.delete_thread(thread_id, window, cx));
            })
            .ok();
        })
        .detach();
    }

    /// The menu of an agent row: pin or hide it, or undo that; copy its session ID; rename,
    /// fork, empty, exit or delete a thread; its space's labels.
    fn agent_menu(
        &self,
        id: (&'static str, usize),
        key: AgentKey,
        row: impl IntoElement + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pinned = self.agent(key).is_some_and(|agent| self.is_pinned(agent));
        let hidden = self.agent(key).is_some_and(|agent| self.is_hidden(agent));
        let conversation = self.agent(key).and_then(|agent| agent.conversation.clone());
        let workspace_id = self.agent(key).map(|agent| agent.workspace_id);
        let labels = workspace_id.map_or_else(Vec::new, |id| self.label_choices(id));
        // An agent running in a terminal moves like a terminal.
        let terminal = self
            .agent(key)
            .and_then(|agent| self.agent_terminal_view(agent, cx));
        let this = cx.weak_entity();
        right_click_menu(id)
            .trigger(move |_, _, _| row)
            .menu(move |window, cx| {
                let this = this.clone();
                let labels = labels.clone();
                let conversation = conversation.clone();
                let moves = terminal
                    .clone()
                    .zip(workspace_id)
                    .map(|(view, workspace_id)| {
                        let moves = this
                            .upgrade()
                            .map(|bar| bar.read(cx).terminal_moves(workspace_id, &view, cx))
                            .unwrap_or_default();
                        (view, workspace_id, moves)
                    });
                track_menu(this.clone(), window, cx, move |menu, _, _| {
                    let (pin_this, hide_this) = (this.clone(), this.clone());
                    let mut menu = menu
                        .entry(if pinned { "Unpin" } else { "Pin" }, None, move |_, cx| {
                            pin_this
                                .update(cx, |this, cx| this.toggle_agent_pin(key, cx))
                                .ok();
                        })
                        .entry(
                            if hidden { "Unhide" } else { "Hide" },
                            None,
                            move |_, cx| {
                                hide_this
                                    .update(cx, |this, cx| this.toggle_agent_hidden(key, cx))
                                    .ok();
                            },
                        );
                    let has_conversation = conversation.is_some();
                    if let Some(conversation) = conversation {
                        menu = menu.entry("Copy Session ID", None, move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                conversation.to_string(),
                            ))
                        });
                    }
                    if let AgentKey::Thread(thread_id) = key {
                        let rename_this = this.clone();
                        let fork_this = this.clone();
                        let fresh_this = this.clone();
                        let exit_this = this.clone();
                        let delete_this = this.clone();
                        menu = menu
                            .entry("Rename", None, move |window, cx| {
                                rename_this
                                    .update(cx, |this, cx| {
                                        this.start_rename(
                                            RenameTarget::Thread(thread_id, id.0),
                                            window,
                                            cx,
                                        )
                                    })
                                    .ok();
                            })
                            .entry("Fork", None, move |window, cx| {
                                fork_this
                                    .update(cx, |this, cx| this.fork_agent(thread_id, window, cx))
                                    .ok();
                            })
                            .when(has_conversation, |menu| {
                                menu.entry("Start Fresh\u{2026}", None, move |window, cx| {
                                    fresh_this
                                        .update(cx, |this, cx| {
                                            this.start_agent_fresh(thread_id, window, cx)
                                        })
                                        .ok();
                                })
                            })
                            .entry("Exit Thread", None, move |window, cx| {
                                exit_this
                                    .update(cx, |this, cx| this.exit_agent(key, window, cx))
                                    .ok();
                            })
                            .when(has_conversation, |menu| {
                                menu.entry("Delete\u{2026}", None, move |window, cx| {
                                    delete_this
                                        .update(cx, |this, cx| {
                                            this.delete_agent(thread_id, window, cx)
                                        })
                                        .ok();
                                })
                            });
                    }
                    if let Some((view, workspace_id, moves)) = moves {
                        menu = with_terminal_moves(menu, &this, workspace_id, &view, moves);
                    }
                    match workspace_id {
                        Some(workspace_id) => {
                            with_space_labels(menu, "Space Labels", &this, workspace_id, &labels)
                        }
                        None => menu,
                    }
                })
            })
            .into_any_element()
    }

    /// An agent row's name, or the rename box while it is renamed from `list`.
    fn agent_label(&self, agent: &AgentEntry, list: &str, name: SharedString) -> AnyElement {
        let renaming = match (self.rename_target, agent.key) {
            (Some(RenameTarget::Thread(target, target_list)), AgentKey::Thread(thread_id)) => {
                target == thread_id && target_list == list
            }
            _ => false,
        };
        if renaming {
            // The row's spacer after the name gets nothing: the box takes the width.
            div()
                .w_full()
                .min_w_0()
                .child(self.rename_editor.clone())
                .into_any_element()
        } else {
            Label::new(name)
                .size(LabelSize::Small)
                .truncate()
                .into_any_element()
        }
    }

    /// An agent row's tooltip: its profile and login, where it works, and when
    /// it last did.
    fn agent_tooltip(
        &self,
        agent: &AgentEntry,
        title: SharedString,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + use<> {
        let profile = agent.agent.clone();
        let (dirs, dir) = (agent.agent_dirs.clone(), agent.dir.clone());
        let working = agent.status == AgentThreadStatus::Running;
        let pin = agent.pin();
        let last_active = self
            .last_active
            .iter()
            .find(|(other, _)| *other == pin)
            .map(|(_, at)| *at);
        move |_, cx| {
            let mut meta = with_dir(profile_meta(&profile, &dirs, cx), &dir);
            if working {
                meta = format!("{meta}\nWorking now").into();
            } else if let Some(at) = last_active {
                let ago = time_ago(at.with_timezone(&Local), Local::now());
                meta = format!("{meta}\nLast active {ago}").into();
            }
            Tooltip::with_meta(title.clone(), None, meta, cx)
        }
    }

    fn pin_icon(&self, agent: &AgentEntry) -> Option<Icon> {
        self.is_pinned(agent).then(|| {
            Icon::new(IconName::Pin)
                .size(IconSize::XSmall)
                .color(Color::Muted)
        })
    }

    /// The × that exits an agent panel thread, or closes an agent's terminal,
    /// shown while the row is hovered.
    fn exit_agent_button(
        &self,
        index: usize,
        group: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let key = self.agents.get(index)?.key;
        let tooltip = match key {
            AgentKey::Thread(_) => "Exit Thread",
            AgentKey::Terminal(_) => "Close Terminal",
        };
        Some(
            div().visible_on_hover(group).child(
                IconButton::new((group, index), IconName::Close)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text(tooltip))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        match key {
                            AgentKey::Thread(_) => this.exit_agent(key, window, cx),
                            AgentKey::Terminal(entity) => this.close_terminal(entity, window, cx),
                        }
                    })),
            ),
        )
    }

    fn activate_agent(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agents.get(index).cloned() else {
            return;
        };
        let (Some(multi_workspace), Some(workspace)) =
            (self.multi_workspace.upgrade(), agent.workspace.upgrade())
        else {
            return;
        };
        self.selected_agent = Some(agent.key);
        self.note_used(agent.key, cx);
        self.focus_target(&multi_workspace, workspace, agent.target, window, cx);
    }

    /// Closes a terminal row's terminal as its tab's × would: one running
    /// something asks first.
    fn close_terminal(&mut self, entity: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self
            .terminals
            .iter()
            .find(|terminal| terminal.view.entity_id() == entity)
            .cloned()
        else {
            return;
        };
        let Some(workspace) = terminal.workspace.upgrade() else {
            return;
        };
        let workspace = workspace.read(cx);
        match terminal.target {
            AgentTarget::AgentPanelTerminal(terminal_id) => {
                if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                    panel.update(cx, |panel, cx| {
                        panel.close_terminal(terminal_id, window, cx)
                    });
                }
            }
            AgentTarget::Terminal(view) => {
                // In the center or in the terminal dock.
                let mut panes = workspace.panes().to_vec();
                if let Some(panel) = workspace.panel::<TerminalPanel>(cx) {
                    panes.extend(panel.read(cx).panes().into_iter().cloned());
                }
                if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                    panes.extend(panel.read(cx).session_terminal_pane_of(&view, cx));
                }
                if let Some(pane) = panes
                    .into_iter()
                    .find(|pane| pane.read(cx).index_for_item(&view).is_some())
                {
                    pane.update(cx, |pane, cx| {
                        pane.close_item_by_id(entity, SaveIntent::Close, window, cx)
                            .detach_and_log_err(cx)
                    });
                }
            }
            AgentTarget::Thread(_) => {}
        }
    }

    fn activate_terminal(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.terminals.get(index).cloned() else {
            return;
        };
        let (Some(multi_workspace), Some(workspace)) =
            (self.multi_workspace.upgrade(), terminal.workspace.upgrade())
        else {
            return;
        };
        self.selected_agent = Some(AgentKey::Terminal(terminal.view.entity_id()));
        self.focus_target(&multi_workspace, workspace, terminal.target, window, cx);
    }

    /// Switches to the session and focuses the agent or terminal.
    fn focus_target(
        &mut self,
        multi_workspace: &Entity<MultiWorkspace>,
        workspace: Entity<Workspace>,
        target: AgentTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.activate(workspace.clone(), None, window, cx);
        });
        // Focus after the session switch has moved focus to the session.
        cx.defer_in(window, move |_, window, cx| match target {
            AgentTarget::Terminal(terminal_view)
                if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx)
                    && let Some(thread_id) =
                        panel.read(cx).session_terminal_owner(&terminal_view, cx) =>
            {
                // A terminal under an agent session: show that session first.
                workspace.update(cx, |workspace, cx| {
                    workspace.open_panel::<AgentPanel>(window, cx)
                });
                let revealed = panel.update(cx, |panel, cx| {
                    panel.reveal_session_terminal(&terminal_view, window, cx)
                });
                if !revealed
                    && let Some(metadata) = ThreadMetadataStore::global(cx)
                        .read(cx)
                        .entry(thread_id)
                        .cloned()
                {
                    Sidebar::load_agent_thread_in_workspace(
                        &workspace, &metadata, false, window, cx,
                    );
                    panel.update(cx, |panel, cx| {
                        panel.reveal_session_terminal(&terminal_view, window, cx)
                    });
                }
            }
            AgentTarget::Terminal(terminal_view) => workspace.update(cx, |workspace, cx| {
                if workspace.activate_item(&terminal_view, true, true, window, cx) {
                    return;
                }
                let Some(panel) = workspace.panel::<TerminalPanel>(cx) else {
                    return;
                };
                workspace.focus_panel::<TerminalPanel>(window, cx);
                let panes = panel
                    .read(cx)
                    .panes()
                    .into_iter()
                    .cloned()
                    .collect::<Vec<_>>();
                for pane in panes {
                    let index = pane.read(cx).index_for_item(&terminal_view);
                    if let Some(index) = index {
                        pane.update(cx, |pane, cx| {
                            pane.activate_item(index, true, true, window, cx)
                        });
                    }
                }
            }),
            AgentTarget::AgentPanelTerminal(terminal_id) => {
                workspace.update(cx, |workspace, cx| {
                    workspace.focus_panel::<AgentPanel>(window, cx);
                    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                        panel.update(cx, |panel, cx| {
                            panel.activate_terminal(terminal_id, true, window, cx)
                        });
                    }
                });
            }
            AgentTarget::Thread(thread_id) => {
                let metadata = ThreadMetadataStore::global(cx)
                    .read(cx)
                    .entry(thread_id)
                    .cloned();
                if let Some(metadata) = metadata {
                    Sidebar::load_agent_thread_in_workspace(
                        &workspace, &metadata, true, window, cx,
                    );
                }
            }
        });
        cx.notify();
    }

    /// Posts an OS notification for each terminal agent that finished while
    /// the user was not looking at it. Clicking it focuses the agent.
    fn notify_finished_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.agents_finished.is_empty() {
            return;
        }
        let finished = std::mem::take(&mut self.agents_finished);
        if AgentSettings::get_global(cx).notify_when_agent_waiting
            == settings::NotifyWhenAgentWaiting::Never
        {
            return;
        }
        let window_handle = window.window_handle();
        for key in finished {
            let Some(agent) = self.agents.iter().find(|agent| agent.key == key) else {
                continue;
            };
            let AgentTarget::Terminal(terminal_view) = &agent.target else {
                continue;
            };
            if window.is_window_active()
                && terminal_view.focus_handle(cx).contains_focused(window, cx)
            {
                continue;
            }
            let session_name = self
                .session(agent.workspace_id)
                .map(|session| session.name.clone())
                .unwrap_or_else(|| agent.folder.to_string());
            let this = cx.weak_entity();
            agent_ui::system_notifications::request_attention(window);
            agent_ui::system_notifications::show(
                cx,
                agent_ui::system_notifications::NotificationTag::new(format!(
                    "session-bar-agent-{:?}",
                    terminal_view.entity_id()
                )),
                agent.title.clone(),
                format!("{} finished · {session_name}", agent.agent).into(),
                move |cx| {
                    cx.activate(true);
                    window_handle
                        .update(cx, |_, window, cx| {
                            window.activate_window();
                            this.update(cx, |this, cx| {
                                let index = this.agents.iter().position(|agent| agent.key == key);
                                if let Some(index) = index {
                                    this.activate_agent(index, window, cx);
                                }
                            })
                        })
                        .ok();
                },
            );
        }
    }

    /// Clears the marks of what has been on screen, with the window focused,
    /// for two ticks in a row: a glance while switching doesn't count.
    /// The agent the user is in, for as long, counts as used.
    fn mark_seen(&mut self, window: &Window, cx: &mut Context<Self>) {
        let looking = self.on_screen(window, cx);
        if let Some(key) = self.selected_agent
            && looking.contains(&Looked::Agent(key))
            && self.looked_at.contains(&Looked::Agent(key))
        {
            self.note_used(key, cx);
        }
        for looked in looking.intersection(&self.looked_at) {
            match looked {
                Looked::Agent(key) => {
                    if self
                        .agent(*key)
                        .is_some_and(|agent| agent.status == AgentThreadStatus::Error)
                    {
                        self.errors_seen.insert(*key);
                    }
                    self.agents_attention.remove(key)
                }
                Looked::Space(workspace_id) => self.attention.remove(workspace_id),
            };
        }
        self.looked_at = looking;
    }

    /// Puts an agent session first among the recently used.
    fn note_used(&mut self, key: AgentKey, cx: &mut Context<Self>) {
        let Some(pin) = self.agent(key).map(AgentEntry::pin) else {
            return;
        };
        if self.recent_agents.first() == Some(&pin) {
            return;
        }
        self.recent_agents.retain(|other| *other != pin);
        self.recent_agents.insert(0, pin);
        // Closed ones stay a while, as they may be opened again.
        self.recent_agents.truncate(200);
        self.serialize(cx);
    }

    /// The active space and the agents showing, when the window is focused.
    /// Also selects the focused agent.
    fn on_screen(&mut self, window: &Window, cx: &App) -> HashSet<Looked> {
        let mut looking = HashSet::default();
        let Some(active_workspace) = self
            .multi_workspace
            .upgrade()
            .map(|multi_workspace| multi_workspace.read(cx).workspace().clone())
        else {
            return looking;
        };
        let window_active = window.is_window_active();
        if window_active && let Some(workspace_id) = active_workspace.read(cx).database_id() {
            looking.insert(Looked::Space(workspace_id));
        }
        let panel_visible = AgentPanel::is_visible(&active_workspace, cx);
        let agent_panel = active_workspace.read(cx).panel::<AgentPanel>(cx);
        let active_thread = agent_panel
            .as_ref()
            .and_then(|panel| panel.read(cx).active_thread_id(cx));
        let agent_panel_focused = agent_panel
            .as_ref()
            .is_some_and(|panel| panel.focus_handle(cx).contains_focused(window, cx));
        let active_panel_terminal = agent_panel
            .as_ref()
            .and_then(|panel| panel.read(cx).active_terminal_id());
        for agent in &self.agents {
            let in_panel = panel_visible && agent.workspace == active_workspace.downgrade();
            let (showing, focused) = match &agent.target {
                AgentTarget::Terminal(terminal_view) => {
                    let focused = terminal_view.focus_handle(cx).contains_focused(window, cx);
                    (focused, focused)
                }
                AgentTarget::AgentPanelTerminal(terminal_id) => {
                    let showing = in_panel && active_panel_terminal == Some(*terminal_id);
                    (showing, showing && agent_panel_focused)
                }
                AgentTarget::Thread(thread_id) => {
                    let showing = in_panel && active_thread == Some(*thread_id);
                    (showing, showing && agent_panel_focused)
                }
            };
            if window_active && showing {
                looking.insert(Looked::Agent(agent.key));
            }
            if focused {
                self.selected_agent = Some(agent.key);
            }
        }
        for terminal in &self.terminals {
            let focused = match &terminal.target {
                AgentTarget::Terminal(terminal_view) => {
                    terminal_view.focus_handle(cx).contains_focused(window, cx)
                }
                AgentTarget::AgentPanelTerminal(terminal_id) => {
                    terminal.workspace == active_workspace.downgrade()
                        && agent_panel_focused
                        && active_panel_terminal == Some(*terminal_id)
                }
                AgentTarget::Thread(_) => false,
            };
            if focused {
                self.selected_agent = Some(AgentKey::Terminal(terminal.view.entity_id()));
            }
        }
        looking
    }

    /// A space wants a look: a terminal of it rang, or an agent of it
    /// finished or needs input unseen.
    fn space_attention(&self, workspace_id: WorkspaceId) -> bool {
        self.attention.contains(&workspace_id)
            || self.agents.iter().any(|agent| {
                agent.workspace_id == workspace_id && self.agents_attention.contains(&agent.key)
            })
    }

    /// Agents that need the user, in the order `ctrl-alt-u` goes through
    /// them: waiting ones and unseen errors first, then those that finished unseen.
    fn agents_wanting_attention(&self) -> Vec<(usize, &AgentEntry)> {
        let urgent = |agent: &AgentEntry| match agent.status {
            AgentThreadStatus::WaitingForConfirmation => true,
            AgentThreadStatus::Error => !self.errors_seen.contains(&agent.key),
            _ => false,
        };
        let mut wanting = self
            .sorted_agents()
            .into_iter()
            .filter(|(_, agent)| urgent(agent) || self.agents_attention.contains(&agent.key))
            .collect::<Vec<_>>();
        wanting.sort_by_key(|(_, agent)| !urgent(agent));
        wanting
    }

    /// For the app's dock icon: how many agents need the user, and whether one
    /// waits for input.
    fn badge(&self) -> (usize, bool) {
        let wanting = self.agents_wanting_attention();
        let waiting = wanting
            .iter()
            .any(|(_, agent)| agent.status == AgentThreadStatus::WaitingForConfirmation);
        (wanting.len(), waiting)
    }

    /// Goes to the next agent that needs the user, cycling.
    fn activate_next_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanting = self.agents_wanting_attention();
        let current = wanting
            .iter()
            .position(|(_, agent)| Some(agent.key) == self.selected_agent);
        let next = current.map_or(0, |current| (current + 1) % wanting.len());
        if let Some(index) = wanting.get(next).map(|(index, _)| *index) {
            self.activate_agent(index, window, cx);
        }
    }

    /// Agents with their index in `self.agents`: pinned ones first, then in
    /// session order, then as dragged, then in the order they first appeared.
    fn sorted_agents(&self) -> Vec<(usize, &AgentEntry)> {
        let order = self.display_order();
        let mut agents = self.agents.iter().enumerate().collect::<Vec<_>>();
        agents.sort_by_key(|(_, agent)| {
            let session = order.iter().position(|id| *id == agent.workspace_id);
            let arranged = self.agent_order.iter().position(|pin| *pin == agent.pin());
            let first_seen = self.agents_order.iter().position(|key| *key == agent.key);
            (
                !self.is_pinned(agent),
                session.unwrap_or(usize::MAX),
                arranged.unwrap_or(usize::MAX),
                first_seen.unwrap_or(usize::MAX),
            )
        });
        agents
    }

    /// Agents as the agents list has them: pinned ones first, then the last
    /// used first. Those not used since this order is kept follow, the last
    /// updated first.
    fn agents_by_use(&self, cx: &App) -> Vec<(usize, &AgentEntry)> {
        let store = ThreadMetadataStore::try_global(cx);
        let mut agents = self.sorted_agents();
        agents.sort_by_cached_key(|(_, agent)| {
            let pin = agent.pin();
            let used = self.recent_agents.iter().position(|other| *other == pin);
            let updated = match agent.key {
                AgentKey::Thread(thread_id) => store
                    .as_ref()
                    .and_then(|store| store.read(cx).entry(thread_id))
                    .map(|thread| thread.updated_at),
                AgentKey::Terminal(_) => None,
            };
            (
                !self.is_pinned(agent),
                used.unwrap_or(usize::MAX),
                std::cmp::Reverse(updated),
            )
        });
        agents
    }

    /// Makes an agent row draggable, a place to drop another before it, one
    /// to drop files on for the agent, and for a panel session, one to drop a
    /// terminal on to put it under the session. Without `reorders`, as in the
    /// agents list, which has its own order, no agent drops on it.
    fn agent_drag_and_drop(
        &self,
        row: Stateful<Div>,
        agent: &AgentEntry,
        reorders: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dragged = DraggedAgent {
            key: agent.key,
            workspace_id: agent.workspace_id,
            title: agent.title.clone(),
        };
        let (key, workspace_id) = (agent.key, agent.workspace_id);
        let target = agent.pin();
        let border_focused = cx.theme().colors().border_focused;
        let terminal_drop = match key {
            AgentKey::Thread(thread_id) => Some((workspace_id, TerminalDrop::Under(thread_id))),
            AgentKey::Terminal(_) => None,
        };
        let row = self.file_drops(
            row,
            false,
            terminal_drop,
            move |this, paths, window, cx| this.give_files_to_agent(key, paths, window, cx),
            cx,
        );
        row.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .when(reorders, |row| {
                row.drag_over::<DraggedAgent>(move |style, _, _, _| {
                    style.border_t_2().border_color(border_focused)
                })
                .on_drop(cx.listener(
                    move |this, dragged: &DraggedAgent, window, cx| {
                        // Not also onto the space around it.
                        cx.stop_propagation();
                        this.drop_agent(dragged, workspace_id, Some(target.clone()), window, cx)
                    },
                ))
            })
    }

    /// An agent session dropped on a space's row: into another space it moves
    /// there; on its own nothing changes.
    fn drop_agent_on_space(
        &mut self,
        dragged: &DraggedAgent,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if dragged.workspace_id != workspace_id {
            self.drop_agent(dragged, workspace_id, None, window, cx);
        }
    }

    /// Drops a dragged agent session before `before`, an agent session or file
    /// of the space, or after its other rows; into another space it moves there.
    fn drop_agent(
        &mut self,
        dragged: &DraggedAgent,
        workspace_id: WorkspaceId,
        before: Option<AgentPin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dragged_pin) = self.agent(dragged.key).map(AgentEntry::pin) else {
            return;
        };
        if dragged.workspace_id == workspace_id {
            if before.as_ref() == Some(&dragged_pin) {
                return;
            }
        } else if matches!(dragged.key, AgentKey::Thread(_)) {
            self.move_agent_to_space(dragged.key, workspace_id, window, cx);
        } else {
            // An agent in a terminal moves with its terminal.
            let view = self
                .agent(dragged.key)
                .and_then(|agent| self.agent_terminal_view(agent, cx));
            if let Some(view) = view {
                self.drop_terminal(view, workspace_id, TerminalDrop::Place(before), window, cx);
            }
            return;
        }
        self.arrange(workspace_id, dragged_pin, before, cx);
    }

    /// A space's agent sessions, files and terminals in the order they show:
    /// the agents as `sorted_agents` has them, each file and terminal before
    /// the first row arranged after it, those never arranged last.
    fn space_rows(&self, session: &Session) -> Vec<SpaceRow> {
        let arranged = |pin: &AgentPin| self.agent_order.iter().position(|other| other == pin);
        let mut rows = self
            .sorted_agents()
            .into_iter()
            .filter(|(_, agent)| agent.workspace_id == session.workspace_id)
            .map(|(index, _)| SpaceRow::Agent(index))
            .collect::<Vec<_>>();
        let owner_row = |rows: &[SpaceRow], index: usize| {
            let owner = self.terminals[index].under?;
            rows.iter().position(|row| {
                matches!(row, SpaceRow::Agent(agent) if self.agents[*agent].key == AgentKey::Thread(owner))
            })
        };
        // Terminals under a listed agent session go below it, the rest take
        // their places.
        let (docked, placed): (Vec<_>, Vec<_>) = self
            .terminals
            .iter()
            .enumerate()
            .filter(|(_, terminal)| terminal.workspace_id == session.workspace_id)
            .map(|(index, _)| index)
            .partition(|index| owner_row(&rows, *index).is_some());
        let others = (0..session.files.len())
            .map(SpaceRow::File)
            .chain(placed.into_iter().map(SpaceRow::Terminal));
        for other in others.collect::<Vec<_>>() {
            let at = arranged(&self.row_pin(session, other)).and_then(|other_at| {
                rows.iter().position(|row| {
                    arranged(&self.row_pin(session, *row)).is_none_or(|row_at| row_at > other_at)
                })
            });
            rows.insert(at.unwrap_or(rows.len()), other);
        }
        for index in docked {
            let Some(mut at) = owner_row(&rows, index) else {
                continue;
            };
            at += 1;
            // After the ones already under it.
            while matches!(rows.get(at), Some(SpaceRow::Terminal(other)) if self.terminals[*other].under == self.terminals[index].under)
            {
                at += 1;
            }
            rows.insert(at, SpaceRow::Terminal(index));
        }
        rows
    }

    fn row_pin(&self, session: &Session, row: SpaceRow) -> AgentPin {
        match row {
            SpaceRow::Agent(index) => self.agents[index].pin(),
            SpaceRow::File(index) => {
                AgentPin::File(session.workspace_id, session.files[index].clone())
            }
            SpaceRow::Terminal(index) => {
                AgentPin::Terminal(session.workspace_id, self.terminals[index].lasting_id)
            }
        }
    }

    /// Puts `pin`, an agent session or file, before `before` among the
    /// space's rows, or after them; every row of the space gets its place.
    fn arrange(
        &mut self,
        workspace_id: WorkspaceId,
        pin: AgentPin,
        before: Option<AgentPin>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session(workspace_id) else {
            return;
        };
        let mut order = self
            .space_rows(session)
            .into_iter()
            .map(|row| self.row_pin(session, row))
            .filter(|row| *row != pin)
            .collect::<Vec<_>>();
        let at = before
            .and_then(|before| order.iter().position(|row| *row == before))
            .unwrap_or(order.len());
        order.insert(at, pin);
        // The places of the space's closed terminals go too.
        self.agent_order.retain(|pin| {
            !order.contains(pin)
                && !matches!(pin, AgentPin::Terminal(space, _) if *space == workspace_id)
        });
        self.agent_order.extend(order);
        self.serialize(cx);
    }

    /// Puts a listed file before `before` in a space, listing it there first
    /// if it is from another space.
    fn place_file(
        &mut self,
        path: PathBuf,
        workspace_id: WorkspaceId,
        before: Option<AgentPin>,
        cx: &mut Context<Self>,
    ) {
        self.add_files(workspace_id, vec![path.clone()], cx);
        self.arrange(workspace_id, AgentPin::File(workspace_id, path), before, cx);
    }

    /// Moves an agent panel session to another space: it closes in its own
    /// and opens in that one, asking first while it is working.
    fn move_agent_to_space(
        &mut self,
        key: AgentKey,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let AgentKey::Thread(thread_id) = key else {
            return;
        };
        let Some(source) = self.agent(key).and_then(|agent| agent.workspace.upgrade()) else {
            return;
        };
        let Some(metadata) = ThreadMetadataStore::global(cx)
            .read(cx)
            .entry(thread_id)
            .cloned()
        else {
            return;
        };
        let title = self
            .agent(key)
            .map(|agent| agent.title.clone())
            .unwrap_or_default();
        let running = self.agents_running.contains(&key);
        let move_it = move |window: &mut Window, cx: &mut Context<Self>| {
            if let Some(panel) = source.read(cx).panel::<AgentPanel>(cx) {
                panel.update(cx, |panel, cx| panel.exit_thread(thread_id, window, cx));
            }
            let lock = metadata.session_id.as_ref().and_then(|conversation| {
                codex_lock(&metadata.agent_id, conversation.0.as_ref(), cx)
            });
            let metadata = metadata.clone();
            cx.spawn_in(window, async move |this, cx| {
                // Codex opens it only after the closed one has let it go. One that
                // doesn't says so in the new space.
                if let Some(lock) = lock {
                    for _ in 0..100 {
                        if !is_locked(&lock) {
                            break;
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                    }
                }
                this.update_in(cx, |this, window, cx| {
                    this.thread_to_place = Some(metadata);
                    this.place_thread(Some(workspace_id), window, cx);
                })
                .ok();
            })
            .detach();
        };
        if !running {
            move_it(window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Move \u{201c}{title}\u{201d} while it works?"),
            Some("Moving it stops what it is doing now; the conversation is kept."),
            &["Move", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await.ok() == Some(0) {
                this.update_in(cx, |_, window, cx| move_it(window, cx)).ok();
            }
        })
        .detach();
    }

    /// Lets files be dropped on `row` from the project panel, a tab, the
    /// system's file manager or a space's file row; `dropped` gets them in
    /// full, without folders. With `terminal`, a terminal of that space
    /// dropped there (its row, its tab, or the agent panel's own) moves as it
    /// says. While one is dragged over, `row` is tinted, or with `as_line`
    /// shows a line at its bottom.
    fn file_drops(
        &self,
        row: Stateful<Div>,
        as_line: bool,
        terminal: Option<(WorkspaceId, TerminalDrop)>,
        dropped: impl Fn(&mut Self, Vec<PathBuf>, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let tab_terminal = terminal.clone();
        let dropped = Rc::new(dropped);
        let (on_tab, on_selection, on_file) = (dropped.clone(), dropped.clone(), dropped.clone());
        let colors = cx.theme().colors();
        let (line, tint) = (colors.border_focused, colors.drop_target_background);
        let over = move |style: gpui::StyleRefinement| {
            if as_line {
                style.border_b_2().border_color(line)
            } else {
                style.bg(tint)
            }
        };
        row.drag_over::<ExternalPaths>(move |style, _, _, _| over(style))
            .drag_over::<DraggedTab>(move |style, _, _, _| over(style))
            .drag_over::<DraggedSelection>(move |style, _, _, _| over(style))
            .drag_over::<DraggedFile>(move |style, _, _, _| over(style))
            .on_drop(cx.listener(move |this, file: &DraggedFile, window, cx| {
                cx.stop_propagation();
                on_file(this, vec![file.path.clone()], window, cx);
            }))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                dropped(this, files_only(paths.paths().to_vec()), window, cx);
            }))
            .on_drop(cx.listener(move |this, tab: &DraggedTab, window, cx| {
                cx.stop_propagation();
                if let Some(view) = tab.item.act_as::<TerminalView>(cx) {
                    if let Some((workspace_id, drop)) = tab_terminal.clone() {
                        this.drop_terminal(view, workspace_id, drop, window, cx);
                    }
                    return;
                }
                let paths =
                    this.dragged_files(|_, cx| tab.item.project_path(cx).into_iter().collect(), cx);
                on_tab(this, paths, window, cx);
            }))
            .on_drop(
                cx.listener(move |this, selection: &DraggedSelection, window, cx| {
                    cx.stop_propagation();
                    let paths = this.dragged_files(
                        |project, cx| {
                            selection
                                .items()
                                .filter_map(|item| project.path_for_entry(item.entry_id, cx))
                                .collect()
                        },
                        cx,
                    );
                    on_selection(this, paths, window, cx);
                }),
            )
            .when_some(terminal, |row, (workspace_id, drop)| {
                row.drag_over::<DraggedPanelItem>(move |style, _, _, _| over(style))
                    .on_drop(
                        cx.listener(move |this, dragged: &DraggedPanelItem, window, cx| {
                            cx.stop_propagation();
                            if let Some(view) = dragged.item.act_as::<TerminalView>(cx) {
                                this.drop_terminal(view, workspace_id, drop.clone(), window, cx);
                            }
                        }),
                    )
            })
    }

    /// Files dragged from the active space, its project panel or a tab, in
    /// full and without folders; `paths` picks them in its project.
    fn dragged_files(
        &self,
        paths: impl FnOnce(&Project, &App) -> Vec<ProjectPath>,
        cx: &App,
    ) -> Vec<PathBuf> {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return Vec::new();
        };
        let project = multi_workspace
            .read(cx)
            .workspace()
            .read(cx)
            .project()
            .read(cx);
        paths(project, cx)
            .iter()
            .filter(|path| {
                project
                    .entry_for_path(path, cx)
                    .is_some_and(|entry| entry.is_file())
            })
            .filter_map(|path| project.absolute_path(path, cx))
            .collect()
    }

    /// Lists dropped files under a space, each once.
    fn add_files(
        &mut self,
        workspace_id: WorkspaceId,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(workspace_id) else {
            return;
        };
        for path in paths {
            if !session.files.contains(&path) {
                session.files.push(path);
            }
        }
        self.serialize(cx);
    }

    /// Takes a file off a space's list; the file itself stays.
    fn remove_file(&mut self, workspace_id: WorkspaceId, path: &Path, cx: &mut Context<Self>) {
        if let Some(session) = self.session_mut(workspace_id) {
            session.files.retain(|file| file != path);
        }
        let pin = AgentPin::File(workspace_id, path.to_path_buf());
        self.agent_order.retain(|arranged| *arranged != pin);
        self.serialize(cx);
    }

    fn agent_panel(&self, workspace_id: WorkspaceId, cx: &App) -> Option<Entity<AgentPanel>> {
        self.loaded_workspace(workspace_id, cx)?
            .read(cx)
            .panel::<AgentPanel>(cx)
    }

    /// A terminal agent's terminal.
    fn agent_terminal_view(&self, agent: &AgentEntry, cx: &App) -> Option<Entity<TerminalView>> {
        match &agent.target {
            AgentTarget::Terminal(view) => Some(view.clone()),
            AgentTarget::AgentPanelTerminal(terminal_id) => self
                .agent_panel(agent.workspace_id, cx)?
                .read(cx)
                .terminal_views()
                .find(|(id, _)| id == terminal_id)
                .map(|(_, view)| view.clone()),
            AgentTarget::Thread(_) => None,
        }
    }

    /// The moves a terminal's menu offers, from where it is now.
    fn terminal_moves(
        &self,
        workspace_id: WorkspaceId,
        view: &Entity<TerminalView>,
        cx: &App,
    ) -> Vec<(SharedString, TerminalMove)> {
        let Some(panel) = self.agent_panel(workspace_id, cx) else {
            return Vec::new();
        };
        let place = panel.read(cx).terminal_place(view, cx);
        let mut moves = Vec::new();
        if matches!(place, TerminalPlace::Under(_)) {
            moves.push(("Show Large".into(), TerminalMove::Large));
        }
        if place != TerminalPlace::Panel {
            moves.push(("Move to Agent Panel".into(), TerminalMove::Panel));
        }
        for agent in &self.agents {
            if let AgentKey::Thread(thread_id) = agent.key
                && agent.workspace_id == workspace_id
                && place != TerminalPlace::Under(thread_id)
            {
                moves.push((agent.title.clone(), TerminalMove::Under(thread_id)));
            }
        }
        if place != TerminalPlace::Elsewhere {
            moves.push(("Move to Editor".into(), TerminalMove::Editor));
        }
        moves
    }

    /// Moves a terminal within its space; the space and the terminal show,
    /// except after a move to the editor.
    fn move_terminal(
        &mut self,
        workspace_id: WorkspaceId,
        view: Entity<TerminalView>,
        to: TerminalMove,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(multi_workspace), Some(workspace)) = (
            self.multi_workspace.upgrade(),
            self.loaded_workspace(workspace_id, cx),
        ) else {
            return;
        };
        let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
            return;
        };
        match to {
            TerminalMove::Panel => {
                multi_workspace.update(cx, |multi_workspace, cx| {
                    multi_workspace.activate(workspace.clone(), None, window, cx);
                });
                workspace.update(cx, |workspace, cx| {
                    workspace.open_panel::<AgentPanel>(window, cx)
                });
                panel.update(cx, |panel, cx| {
                    panel.move_terminal_to_panel(view, window, cx)
                });
            }
            TerminalMove::Editor => {
                panel.update(cx, |panel, cx| {
                    panel.move_terminal_to_editor(view, window, cx)
                });
            }
            TerminalMove::Under(thread_id) => {
                panel.update(cx, |panel, cx| {
                    panel.move_terminal_under(view.clone(), thread_id, window, cx)
                });
                self.focus_target(
                    &multi_workspace,
                    workspace,
                    AgentTarget::Terminal(view),
                    window,
                    cx,
                );
            }
            TerminalMove::Large => {
                self.focus_target(
                    &multi_workspace,
                    workspace,
                    AgentTarget::Terminal(view.clone()),
                    window,
                    cx,
                );
                // After the switch to it, which `focus_target` defers.
                cx.defer_in(window, move |_, window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.show_session_terminal_large(&view, window, cx)
                    });
                });
            }
        }
        cx.notify();
    }

    /// A terminal row dragged like the agent panel's own terminal: to the
    /// editor area or the terminal dock, which take it from where it is, or
    /// within the bar.
    fn terminal_drag(terminal: &TerminalEntry) -> DraggedPanelItem {
        let (view, workspace) = (terminal.view.clone(), terminal.workspace.clone());
        DraggedPanelItem {
            item: Box::new(view.clone()),
            take: Rc::new(move |window, cx| {
                let panel = workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx));
                if let Some(panel) = panel {
                    panel.update(cx, |panel, cx| {
                        panel.release_terminal_view(view.clone(), window, cx)
                    });
                }
            }),
        }
    }

    /// The space a terminal is in, plain or running an agent.
    fn terminal_space(&self, view: &Entity<TerminalView>) -> Option<WorkspaceId> {
        let entity = view.entity_id();
        self.terminals
            .iter()
            .find(|terminal| terminal.view.entity_id() == entity)
            .map(|terminal| terminal.workspace_id)
            .or_else(|| {
                self.agents.iter().find_map(|agent| {
                    (agent.key == AgentKey::Terminal(entity)).then_some(agent.workspace_id)
                })
            })
    }

    /// A terminal dropped on the bar: under an agent session, or the agent
    /// panel's own entry in a place, in its space or another one.
    fn drop_terminal(
        &mut self,
        view: Entity<TerminalView>,
        workspace_id: WorkspaceId,
        drop: TerminalDrop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(from) = self.terminal_space(&view) else {
            return;
        };
        // Only into a space that is open, to take it.
        if self.agent_panel(workspace_id, cx).is_none() {
            return;
        }
        if from != workspace_id {
            // Taken out of its space first, from wherever it is there.
            let Some(panel) = self.agent_panel(from, cx) else {
                return;
            };
            panel.update(cx, |panel, cx| {
                panel.release_terminal_view(view.clone(), window, cx)
            });
        }
        match drop {
            TerminalDrop::Under(thread_id) => self.move_terminal(
                workspace_id,
                view,
                TerminalMove::Under(thread_id),
                window,
                cx,
            ),
            TerminalDrop::Place(before) => {
                let pin = AgentPin::Terminal(workspace_id, view.read(cx).lasting_id());
                self.move_terminal(workspace_id, view, TerminalMove::Panel, window, cx);
                self.arrange(workspace_id, pin, before, cx);
            }
        }
    }

    /// Switches to a space and shows one of its files in its agent panel.
    fn open_file_in_panel(
        &mut self,
        workspace_id: WorkspaceId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        self.selected_agent = None;
        let open_session = multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.open_session(workspace_id, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let workspace = open_session.await?;
            let panel = workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_panel::<AgentPanel>(window, cx);
                workspace.panel::<AgentPanel>(cx)
            })?;
            let panel = panel.context("The space has no agent panel")?;
            panel
                .update_in(cx, |panel, window, cx| {
                    panel.open_file(path, true, window, cx)
                })?
                .await
        })
        .detach_and_prompt_err("Failed to open the file", window, cx, |_, _, _| None);
        cx.notify();
    }

    /// Takes a file off a space's list, closing it in the agent panel first,
    /// which asks to save unsaved edits.
    fn remove_file_asking(
        &mut self,
        workspace_id: WorkspaceId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.agent_panel(workspace_id, cx) else {
            self.remove_file(workspace_id, &path, cx);
            return;
        };
        let close = panel.update(cx, |panel, cx| panel.close_file(path.clone(), window, cx));
        cx.spawn_in(window, async move |this, cx| {
            if close.await? {
                this.update(cx, |this, cx| this.remove_file(workspace_id, &path, cx))?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Switches to a space and opens one of its files in its editor.
    fn open_file(
        &mut self,
        workspace_id: WorkspaceId,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(multi_workspace) = self.multi_workspace.upgrade() else {
            return;
        };
        let open_session = multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.open_session(workspace_id, window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let workspace = open_session.await?;
            let options = OpenOptions {
                visible: Some(OpenVisible::None),
                focus: Some(true),
                ..OpenOptions::default()
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(path, options, window, cx)
                })?
                .await?;
            anyhow::Ok(())
        })
        .detach_and_prompt_err("Failed to open the file", window, cx, |_, _, _| None);
    }

    /// Switches to an agent session and hands it dropped files.
    fn give_files_to_agent(
        &mut self,
        key: AgentKey,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.agents.iter().position(|agent| agent.key == key) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        let agent = self.agents[index].clone();
        self.activate_agent(index, window, cx);
        Self::hand_over_files(agent.workspace, agent.target, paths, window, cx);
    }

    /// Switches to a terminal and types in the paths of dropped files.
    fn give_files_to_terminal(
        &mut self,
        index: usize,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(terminal) = self.terminals.get(index).cloned() else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        self.activate_terminal(index, window, cx);
        Self::hand_over_files(terminal.workspace, terminal.target, paths, window, cx);
    }

    /// After the switch to it, which `focus_target` defers: a terminal gets the
    /// paths typed in, an agent panel session the files in its message.
    fn hand_over_files(
        workspace: WeakEntity<Workspace>,
        target: AgentTarget,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.defer_in(window, move |_, window, cx| match target {
            AgentTarget::Terminal(terminal_view) => terminal_view
                .update(cx, |terminal_view, cx| {
                    terminal_view.add_paths_to_terminal(&paths, window, cx)
                }),
            AgentTarget::AgentPanelTerminal(_) | AgentTarget::Thread(_) => {
                if let Some(panel) = workspace
                    .upgrade()
                    .and_then(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                {
                    panel.update(cx, |panel, cx| panel.add_dropped_paths(&paths, window, cx));
                }
            }
        });
    }

    /// The selected agent or terminal is outlined and tinted in the accent color (its
    /// text stays normal), so it does not look like the active session's grey block.
    /// Others get a clear outline, to keep rows the same size.
    fn selection_style(row: Stateful<Div>, selected: bool, cx: &App) -> Stateful<Div> {
        let accent = cx.theme().colors().text_accent;
        row.border_1()
            .border_color(if selected {
                accent.opacity(0.7)
            } else {
                gpui::transparent_black()
            })
            .when(selected, |row| row.bg(accent.opacity(0.12)))
    }

    fn is_selected(&self, key: AgentKey, workspace_id: WorkspaceId, cx: &App) -> bool {
        self.selected_agent == Some(key) && self.active_workspace_id(cx) == Some(workspace_id)
    }

    fn is_agent_selected(&self, agent: &AgentEntry, cx: &App) -> bool {
        self.is_selected(agent.key, agent.workspace_id, cx)
    }

    /// The agent's logo, tinted by its status: what it is and what it does.
    fn agent_icon(&self, agent: &AgentEntry, cx: &App) -> Icon {
        Icon::new(agent_logo(&agent.agent, cx))
            .size(IconSize::XSmall)
            .color(self.agent_color(agent))
    }

    fn agent_color(&self, agent: &AgentEntry) -> Color {
        match agent.status {
            AgentThreadStatus::WaitingForConfirmation | AgentThreadStatus::Error => Color::Error,
            AgentThreadStatus::Running => Color::Warning,
            _ if self.agents_attention.contains(&agent.key) => Color::Accent,
            _ => Color::Muted,
        }
    }

    /// One compact row per agent of this session, shown under the session.
    /// A space's agent sessions, files and terminals, in their order, with a
    /// gap where two meet; then a line that unfolds the hidden agent sessions,
    /// with their terminals. A search finds those in their places.
    fn render_session_rows(&self, session: &Session, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let workspace_id = session.workspace_id;
        if self.minimized(workspace_id) {
            return Vec::new();
        }
        let (hidden, rows): (Vec<_>, Vec<_>) = self
            .space_rows(session)
            .into_iter()
            .filter(|row| match *row {
                SpaceRow::Agent(index) => self.shows_agent(&self.agents[index]),
                SpaceRow::File(index) => self.shows_file(workspace_id, &session.files[index]),
                SpaceRow::Terminal(index) => self.shows_terminal(&self.terminals[index]),
            })
            .partition(|row| !self.searching() && self.row_hidden(*row));
        let render_row = |row: SpaceRow, cx: &mut Context<Self>| match row {
            SpaceRow::Agent(index) => self.render_session_agent(index, &self.agents[index], cx),
            SpaceRow::File(index) => {
                self.render_session_file(workspace_id, index, &session.files[index], cx)
            }
            SpaceRow::Terminal(index) => self.render_session_terminal(index, cx),
        };
        let pin_at = |position: usize| rows.get(position).map(|row| self.row_pin(session, *row));
        let mut elements = vec![self.render_row_gap(workspace_id, 0, pin_at(0), cx)];
        for (position, row) in rows.iter().enumerate() {
            elements.push(render_row(*row, cx));
            let next = position + 1;
            elements.push(self.render_row_gap(workspace_id, next, pin_at(next), cx));
        }
        let hidden_agents = hidden
            .iter()
            .filter_map(|row| match *row {
                SpaceRow::Agent(index) => Some(&self.agents[index]),
                _ => None,
            })
            .collect::<Vec<_>>();
        if !hidden_agents.is_empty() {
            let unfolded = self.unfolded_hidden.contains(&workspace_id);
            let holds_selected = hidden_agents
                .iter()
                .any(|agent| self.is_agent_selected(agent, cx));
            elements.push(
                Self::hidden_line(
                    SharedString::from(format!("hidden-agents-{}", i64::from(workspace_id))),
                    format!("{} hidden", hidden_agents.len()),
                    unfolded,
                    holds_selected,
                    cx,
                )
                .pl_6()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.unfolded_hidden.remove(&workspace_id) {
                        this.unfolded_hidden.insert(workspace_id);
                    }
                    cx.notify();
                }))
                .into_any_element(),
            );
            if unfolded {
                elements.extend(hidden.iter().map(|row| render_row(*row, cx)));
            }
        }
        elements
    }

    /// A hidden agent session, or a terminal under one.
    fn row_hidden(&self, row: SpaceRow) -> bool {
        match row {
            SpaceRow::Agent(index) => self.is_hidden(&self.agents[index]),
            SpaceRow::Terminal(index) => self.terminals[index]
                .under
                .and_then(|owner| self.agent(AgentKey::Thread(owner)))
                .is_some_and(|owner| self.is_hidden(owner)),
            SpaceRow::File(_) => false,
        }
    }

    /// A line that folds and unfolds what is hidden, outlined while folded
    /// over what is selected.
    fn hidden_line(
        id: SharedString,
        text: String,
        unfolded: bool,
        holds_selected: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let row = h_flex()
            .id(id)
            .gap_1p5()
            .pr_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .child(
                Icon::new(if unfolded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(IconSize::XSmall)
                .color(Color::Muted),
            )
            .child(Label::new(text).size(LabelSize::Small).color(Color::Muted));
        Self::selection_style(row, holds_selected && !unfolded, cx)
    }

    /// Where two rows of a space meet, over the bottom of the upper one:
    /// an agent session or file dropped there goes `before` the lower one
    /// (`None`: after the last), shown by a line while dragged over it.
    fn render_row_gap(
        &self,
        workspace_id: WorkspaceId,
        position: usize,
        before: Option<AgentPin>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let line = cx.theme().colors().border_focused;
        let gap_height = px(8.);
        let (agent_before, terminal_before) = (before.clone(), before.clone());
        let gap = div()
            .id((
                SharedString::from(format!("session-gap-{}", i64::from(workspace_id))),
                position,
            ))
            .h(gap_height)
            .mt(-gap_height)
            // The row under it is not also a drop target there.
            .occlude()
            .drag_over::<DraggedAgent>(move |style, _, _, _| style.border_b_2().border_color(line))
            .on_drop(
                cx.listener(move |this, dragged: &DraggedAgent, window, cx| {
                    cx.stop_propagation();
                    this.drop_agent(dragged, workspace_id, agent_before.clone(), window, cx)
                }),
            );
        self.file_drops(
            gap,
            true,
            Some((workspace_id, TerminalDrop::Place(terminal_before))),
            move |this, paths, _, cx| {
                for path in paths {
                    this.place_file(path, workspace_id, before.clone(), cx);
                }
            },
            cx,
        )
        .into_any_element()
    }

    fn render_session_agent(
        &self,
        index: usize,
        agent: &AgentEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = h_flex()
            .id(("session-agent", index))
            .group("session-agent")
            .gap_1p5()
            .pl_6()
            .pr_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .map(|row| Self::selection_style(row, self.is_agent_selected(agent, cx), cx))
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .when(!self.menu_open, |row| {
                row.tooltip(self.agent_tooltip(agent, agent.title.clone()))
            })
            .child(self.agent_icon(agent, cx))
            .children(self.pin_icon(agent))
            .child(self.agent_label(agent, "session-agent-menu", agent.title.clone()))
            .child(div().flex_1())
            .children(self.exit_agent_button(index, "session-agent", cx))
            .on_click(
                cx.listener(move |this, _, window, cx| this.activate_agent(index, window, cx)),
            );
        let row = self.agent_drag_and_drop(row, agent, true, cx);
        self.agent_menu(("session-agent-menu", index), agent.key, row, cx)
    }

    /// A terminal that runs no agent, among its space's rows. It can be
    /// dragged between rows or onto an agent session; its menu moves it.
    fn render_session_terminal(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let terminal = &self.terminals[index];
        let workspace_id = terminal.workspace_id;
        let entity = terminal.view.entity_id();
        let is_renaming = self.rename_target == Some(RenameTarget::Terminal(entity));
        let color = if terminal.busy {
            Color::Warning
        } else {
            Color::Muted
        };
        let selected = self.is_selected(AgentKey::Terminal(entity), workspace_id, cx);
        let nested = terminal.under.is_some_and(|owner| {
            self.agents
                .iter()
                .any(|agent| agent.key == AgentKey::Thread(owner))
        });
        let dragged = Self::terminal_drag(terminal);
        let row = h_flex()
            .id(("session-terminal", index))
            .group("session-terminal")
            .gap_1p5()
            // Under its agent session: one step further in.
            .map(|row| if nested { row.pl_10() } else { row.pl_6() })
            .pr_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .map(|row| Self::selection_style(row, selected, cx))
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .when(!is_renaming, |row| {
                row.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            })
            .child(
                Icon::new(IconName::Terminal)
                    .size(IconSize::XSmall)
                    .color(color),
            )
            .map(|row| {
                if is_renaming {
                    row.child(div().flex_1().child(self.rename_editor.clone()))
                } else {
                    row.child(
                        Label::new(terminal.title.clone())
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                    .child(div().flex_1())
                    .child(
                        div().visible_on_hover("session-terminal").child(
                            IconButton::new(("session-terminal-close", index), IconName::Close)
                                .icon_size(IconSize::XSmall)
                                .tooltip(Tooltip::text("Close Terminal"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_terminal(entity, window, cx);
                                })),
                        ),
                    )
                }
            })
            .on_click(
                cx.listener(move |this, _, window, cx| this.activate_terminal(index, window, cx)),
            );
        let row = self.file_drops(
            row,
            false,
            None,
            move |this, paths, window, cx| this.give_files_to_terminal(index, paths, window, cx),
            cx,
        );
        let (this, view) = (cx.weak_entity(), terminal.view.clone());
        right_click_menu(("session-terminal-menu", index))
            .trigger(move |_, _, _| row)
            .menu(move |window, cx| {
                let (this, view) = (this.clone(), view.clone());
                let moves = this
                    .upgrade()
                    .map(|bar| bar.read(cx).terminal_moves(workspace_id, &view, cx))
                    .unwrap_or_default();
                track_menu(this.clone(), window, cx, move |menu, _, _| {
                    let (rename_this, close_this) = (this.clone(), this.clone());
                    let menu = menu
                        .entry("Rename", None, move |window, cx| {
                            rename_this
                                .update(cx, |this, cx| {
                                    this.start_rename(RenameTarget::Terminal(entity), window, cx)
                                })
                                .ok();
                        })
                        .entry("Close Terminal", None, move |window, cx| {
                            close_this
                                .update(cx, |this, cx| this.close_terminal(entity, window, cx))
                                .ok();
                        });
                    with_terminal_moves(menu, &this, workspace_id, &view, moves)
                })
            })
            .into_any_element()
    }

    /// A file dropped on the space: a click opens it there. A place to drop
    /// an agent session or another listed file before it.
    fn render_session_file(
        &self,
        workspace_id: WorkspaceId,
        index: usize,
        path: &PathBuf,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_id = SharedString::from(format!("session-file-{}", i64::from(workspace_id)));
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let full_path = path.to_string_lossy().into_owned();
        let (open, remove) = (path.clone(), path.clone());
        let dragged = DraggedFile {
            path: path.clone(),
            name: name.clone().into(),
        };
        let (target, file_target) = (
            AgentPin::File(workspace_id, path.clone()),
            AgentPin::File(workspace_id, path.clone()),
        );
        let border_focused = cx.theme().colors().border_focused;
        // Outlined while shown and nothing else was focused since.
        let selected = self.selected_agent.is_none()
            && self.active_workspace_id(cx) == Some(workspace_id)
            && self
                .agent_panel(workspace_id, cx)
                .is_some_and(|panel| panel.read(cx).shown_file() == Some(path.as_path()));
        let row = h_flex()
            .id((row_id.clone(), index))
            .map(|row| Self::selection_style(row, selected, cx))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedAgent>(move |style, _, _, _| {
                style.border_t_2().border_color(border_focused)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedAgent, window, cx| {
                    cx.stop_propagation();
                    this.drop_agent(dragged, workspace_id, Some(target.clone()), window, cx)
                }),
            )
            .drag_over::<DraggedFile>(move |style, _, _, _| {
                style.border_t_2().border_color(border_focused)
            })
            .on_drop(cx.listener(move |this, file: &DraggedFile, _, cx| {
                cx.stop_propagation();
                this.place_file(
                    file.path.clone(),
                    workspace_id,
                    Some(file_target.clone()),
                    cx,
                )
            }))
            .group("session-file")
            .gap_1p5()
            .pl_6()
            .pr_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .when(!self.menu_open, |row| row.tooltip(Tooltip::text(full_path)))
            .child(
                Icon::new(IconName::File)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(Label::new(name).size(LabelSize::Small).truncate())
            .child(div().flex_1())
            .child(
                div().visible_on_hover("session-file").child(
                    IconButton::new((row_id.clone(), index), IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Remove from the space (the file stays)"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.remove_file_asking(workspace_id, remove.clone(), window, cx);
                        })),
                ),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_file_in_panel(workspace_id, open.clone(), window, cx)
            }));
        let (this, path) = (cx.weak_entity(), path.clone());
        right_click_menu((row_id.clone(), index))
            .trigger(move |_, _, _| row)
            .menu(move |window, cx| {
                let (this, path) = (this.clone(), path.clone());
                track_menu(this.clone(), window, cx, move |menu, _, _| {
                    let (open, open_in_editor, copy, external, reveal) = (
                        path.clone(),
                        path.clone(),
                        path.clone(),
                        path.clone(),
                        path.clone(),
                    );
                    let (open_this, editor_this, remove_this) =
                        (this.clone(), this.clone(), this.clone());
                    menu.entry("Open", None, move |window, cx| {
                        open_this
                            .update(cx, |this, cx| {
                                this.open_file_in_panel(workspace_id, open.clone(), window, cx)
                            })
                            .ok();
                    })
                    .entry("Open in Editor", None, move |window, cx| {
                        editor_this
                            .update(cx, |this, cx| {
                                this.open_file(workspace_id, open_in_editor.clone(), window, cx)
                            })
                            .ok();
                    })
                    .entry("Copy Path", None, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(
                            copy.to_string_lossy().into_owned(),
                        ))
                    })
                    .entry("Open in Default App", None, move |_, cx| {
                        cx.open_with_system(&external)
                    })
                    .entry(
                        ui::utils::reveal_in_file_manager_label(false),
                        None,
                        move |_, cx| cx.reveal_path(&reveal),
                    )
                    .separator()
                    .entry("Remove from Space", None, move |window, cx| {
                        remove_this
                            .update(cx, |this, cx| {
                                this.remove_file_asking(workspace_id, path.clone(), window, cx)
                            })
                            .ok();
                    })
                })
            })
            .into_any_element()
    }

    /// Whether the list of all agent sessions has it: not while it, or its
    /// space, is hidden, unless searching.
    fn listed_in_agents(&self, agent: &AgentEntry) -> bool {
        self.shows_agent(agent)
            && (self.searching()
                || !self.is_hidden(agent) && !self.space_hidden(agent.workspace_id))
    }

    fn render_agents(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (agents, hidden): (Vec<_>, Vec<_>) = self
            .agents_by_use(cx)
            .into_iter()
            .filter(|(_, agent)| self.shows_agent(agent))
            .partition(|(_, agent)| self.listed_in_agents(agent));
        let unfolded = self.hidden_agents_unfolded;
        let hidden_line = (!hidden.is_empty()).then(|| {
            let holds_selected = hidden
                .iter()
                .any(|(_, agent)| self.is_agent_selected(agent, cx));
            Self::hidden_line(
                "hidden-agents".into(),
                format!("{} hidden", hidden.len()),
                unfolded,
                holds_selected,
                cx,
            )
            .pl_2()
            .on_click(cx.listener(|this, _, _, cx| {
                this.hidden_agents_unfolded = !this.hidden_agents_unfolded;
                cx.notify();
            }))
        });

        v_flex()
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                h_flex().px_2().pt_1().child(
                    Label::new(if agents.len() == self.agents.len() {
                        format!("Agent sessions ({})", agents.len())
                    } else {
                        format!("Agent sessions ({} of {})", agents.len(), self.agents.len())
                    })
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                ),
            )
            .child(
                v_flex()
                    .id("session-bar-agents")
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .p_1()
                    .children(
                        agents
                            .iter()
                            .map(|(index, agent)| self.render_listed_agent(*index, agent, cx)),
                    )
                    .children(hidden_line)
                    .when(unfolded, |list| {
                        list.children(
                            hidden
                                .iter()
                                .map(|(index, agent)| self.render_listed_agent(*index, agent, cx)),
                        )
                    }),
            )
    }

    /// An agent session's row in the list of all of them, with its space.
    fn render_listed_agent(
        &self,
        index: usize,
        agent: &AgentEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session_name = self
            .session(agent.workspace_id)
            .map(|session| session.name.clone())
            .unwrap_or_else(|| agent.folder.to_string());
        let row = h_flex()
            .id(("session-bar-agent", index))
            .group("session-bar-agent")
            .gap_2()
            .px_2()
            .py_0p5()
            .rounded_sm()
            .cursor_pointer()
            .map(|row| Self::selection_style(row, self.is_agent_selected(agent, cx), cx))
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .when(!self.menu_open, |row| {
                let title = format!("{session_name} · {}", agent.title).into();
                row.tooltip(self.agent_tooltip(agent, title))
            })
            .child(self.agent_icon(agent, cx))
            .children(self.pin_icon(agent))
            .child(self.agent_label(
                agent,
                "session-bar-agent-menu",
                format!("{session_name} · {}", agent.title).into(),
            ))
            .child(div().flex_1())
            .children(self.exit_agent_button(index, "session-bar-agent", cx))
            .on_click(
                cx.listener(move |this, _, window, cx| this.activate_agent(index, window, cx)),
            );
        let row = self.agent_drag_and_drop(row, agent, false, cx);
        self.agent_menu(("session-bar-agent-menu", index), agent.key, row, cx)
    }

    /// The filter box over the session list.
    fn render_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .mx_2()
            .mt_1()
            .px_1p5()
            .py_0p5()
            .gap_1p5()
            .rounded_sm()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::XSmall)
                    .color(Color::Muted),
            )
            .child(div().flex_1().min_w_0().child(self.filter_editor.clone()))
            .child(self.render_search_options(cx))
            .when(!self.filter.is_empty(), |row| {
                row.child(
                    IconButton::new("session-bar-clear-filter", IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Clear Filter"))
                        .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx))),
                )
            })
    }

    /// The view filter: which agent profiles, and whether plain terminals, the
    /// bar shows. Kept until changed, across restarts.
    fn render_view_filter(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let active = !self.view.hidden_profiles.is_empty() || self.view.hide_terminals;
        PopoverMenu::new("session-bar-view-filter")
            .anchor(gpui::Anchor::TopRight)
            .trigger_with_tooltip(
                // The menu sets the button's toggle state while open, so the color
                // tells that agents are hidden.
                IconButton::new("session-bar-view-filter-button", IconName::Filter)
                    .icon_size(IconSize::Small)
                    .when(active, |button| button.icon_color(Color::Accent)),
                Tooltip::text("Show Only Some Agents' Sessions"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build_persistent(
                    window,
                    cx,
                    move |mut menu, _, cx| {
                        let Some(bar) = this.upgrade() else {
                            return menu;
                        };
                        let profiles = bar.read(cx).profiles(cx);
                        let view = bar.read(cx).view.clone();
                        menu = menu.header("Show Agents");
                        for profile in profiles {
                            let shown = !view.hidden_profiles.contains(&profile);
                            let this = this.clone();
                            menu = menu.toggleable_entry(
                                profile.clone(),
                                shown,
                                IconPosition::Start,
                                None,
                                move |_, cx| {
                                    this.update(cx, |this, cx| {
                                        toggle_profile(&mut this.view.hidden_profiles, &profile);
                                        this.serialize(cx);
                                    })
                                    .ok();
                                },
                            );
                        }
                        let this = this.clone();
                        menu.separator().toggleable_entry(
                            "Terminals",
                            !view.hide_terminals,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                this.update(cx, |this, cx| {
                                    this.view.hide_terminals = !this.view.hide_terminals;
                                    this.serialize(cx);
                                })
                                .ok();
                            },
                        )
                    },
                ))
            })
    }

    /// The search options: which profiles to search, which text matches, and
    /// whether to look in the sessions and in History. Remembered.
    fn render_search_options(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        PopoverMenu::new("session-bar-search-options")
            .anchor(gpui::Anchor::TopRight)
            .trigger_with_tooltip(
                IconButton::new("session-bar-search-options-button", IconName::Settings)
                    .icon_size(IconSize::XSmall),
                Tooltip::text("Search Options"),
            )
            .menu(move |window, cx| {
                let this = this.clone();
                Some(ContextMenu::build_persistent(
                    window,
                    cx,
                    move |mut menu, _, cx| {
                        let Some(bar) = this.upgrade() else {
                            return menu;
                        };
                        let profiles = bar.read(cx).profiles(cx);
                        let search = bar.read(cx).search.clone();
                        let view = bar.read(cx).view.clone();
                        let update = |change: fn(&mut SessionBar)| {
                            let this = this.clone();
                            move |_: &mut Window, cx: &mut App| {
                                this.update(cx, |this, cx| {
                                    change(this);
                                    this.serialize(cx);
                                })
                                .ok();
                            }
                        };
                        menu = menu.header("Search Agents").toggleable_entry(
                            "Same as the View Filter",
                            search.hidden_profiles.is_none(),
                            IconPosition::Start,
                            None,
                            update(|this| this.search.hidden_profiles = None),
                        );
                        let hidden = search
                            .hidden_profiles
                            .clone()
                            .unwrap_or_else(|| view.hidden_profiles.clone());
                        for profile in profiles {
                            let shown = !hidden.contains(&profile);
                            let this = this.clone();
                            menu = menu.toggleable_entry(
                                profile.clone(),
                                shown,
                                IconPosition::Start,
                                None,
                                move |_, cx| {
                                    this.update(cx, |this, cx| {
                                        let view = this.view.hidden_profiles.clone();
                                        let hidden =
                                            this.search.hidden_profiles.get_or_insert(view);
                                        toggle_profile(hidden, &profile);
                                        this.serialize(cx);
                                    })
                                    .ok();
                                },
                            );
                        }
                        menu.separator()
                            .header("Match In")
                            .toggleable_entry(
                                "Names and Titles",
                                search.titles,
                                IconPosition::Start,
                                None,
                                update(|this| this.search.titles = !this.search.titles),
                            )
                            .toggleable_entry(
                                "Folders",
                                search.folders,
                                IconPosition::Start,
                                None,
                                update(|this| this.search.folders = !this.search.folders),
                            )
                            .toggleable_entry(
                                "Conversation IDs",
                                search.conversation_ids,
                                IconPosition::Start,
                                None,
                                update(|this| {
                                    this.search.conversation_ids = !this.search.conversation_ids
                                }),
                            )
                            .separator()
                            .header("Look In")
                            .toggleable_entry(
                                "Open Spaces",
                                search.sessions,
                                IconPosition::Start,
                                None,
                                update(|this| this.search.sessions = !this.search.sessions),
                            )
                            .toggleable_entry(
                                "Other Agent Sessions (History)",
                                search.history,
                                IconPosition::Start,
                                None,
                                update(|this| this.search.history = !this.search.history),
                            )
                    },
                ))
            })
    }

    /// While filtering: the matching threads of History that no session has
    /// open, under their own heading. Clicking one asks which session to open it in.
    fn render_other_threads(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let threads = self.other_threads(cx);
        if !self.search.history {
            return Vec::new();
        }
        // Threads the agents have but Zed doesn't yet get in from here, as from History.
        let mut rows = vec![
            h_flex()
                .px_2()
                .pt_2()
                .pb_0p5()
                .justify_between()
                .child(
                    Label::new(format!("Other agent sessions ({})", threads.len()))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    IconButton::new("session-bar-import-threads", IconName::Download)
                        .icon_size(IconSize::XSmall)
                        .tooltip(Tooltip::text("Import Agent Sessions"))
                        .on_click(
                            cx.listener(|this, _, window, cx| this.show_import_modal(window, cx)),
                        ),
                )
                .into_any_element(),
        ];
        rows.extend(threads.into_iter().enumerate().map(|(index, thread)| {
            let folder = thread
                .folder_paths()
                .paths()
                .first()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let title = thread.display_title();
            let tooltip = SharedString::from(format!("{title} · {folder}"));
            let dir = paths_label(thread.folder_paths().paths());
            h_flex()
                .id(("session-bar-other-thread", index))
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_sm()
                .cursor_pointer()
                .hover(|style| style.bg(cx.theme().colors().element_hover))
                .tooltip({
                    let profile = SharedString::from(thread.agent_id.0.to_string());
                    move |_, cx| {
                        let meta = with_dir(profile_meta(&profile, &[], cx), &dir);
                        Tooltip::with_meta(tooltip.clone(), None, meta, cx)
                    }
                })
                .child(
                    Icon::new(agent_logo(&thread.agent_id.0, cx))
                        .size(IconSize::XSmall)
                        .color(Color::Muted),
                )
                .child(Label::new(title).size(LabelSize::Small).truncate())
                .child(div().flex_1())
                .child(
                    Label::new(folder)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .on_click(cx.listener(move |this, _, _, cx| this.pick_thread(thread.clone(), cx)))
                .into_any_element()
        }));
        rows
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let SidebarWindowControls {
            traffic_lights,
            left: left_window_controls,
            right: right_window_controls,
        } = SidebarWindowControls::new(self.side(cx), window, cx);
        let title_bar_visible = TitleBarSettings::is_title_bar_visible(window, cx);
        let header_height = if title_bar_visible {
            platform_title_bar_height(window)
        } else {
            Tab::container_height(cx)
        };
        let left_controls = left_window_controls
            .then(|| {
                platform_title_bar::render_left_window_controls(
                    cx.button_layout(),
                    Box::new(CloseWindow),
                    window,
                )
            })
            .flatten();
        let has_left_controls = left_controls.is_some();

        h_flex()
            .h(header_height)
            .map(|header| {
                if !title_bar_visible {
                    return header.mt_px();
                }
                match window.window_decorations() {
                    Decorations::Client { .. } => apply_title_bar_insets(
                        header,
                        left_window_controls,
                        right_window_controls,
                        false,
                    ),
                    Decorations::Server => header.mt_px().pb_px(),
                }
            })
            .children(left_controls)
            .map(|this| {
                if traffic_lights {
                    this.pl(px(ui::utils::TRAFFIC_LIGHT_PADDING))
                } else if !has_left_controls {
                    this.pl_2()
                } else {
                    this
                }
            })
            .when(!right_window_controls, |this| this.pr_1p5())
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border)
            .child(
                Label::new("Spaces")
                    .color(Color::Muted)
                    .size(LabelSize::Small),
            )
            // The numbers by the sessions are for these keys: the first one's, as the keymap has it.
            .when_some(
                window.highest_precedence_binding_for_action(&workspace::ActivateSession(0)),
                |this, binding| {
                    let keys = binding
                        .keystrokes()
                        .iter()
                        .map(|keystroke| keystroke.unparse(cx.platform_info().os))
                        .collect::<Vec<_>>()
                        .join(" ");
                    this.child(
                        Label::new(format!("{keys}…9 to switch"))
                            .alpha(0.85)
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                },
            )
            .child(div().flex_1())
            .child(
                IconButton::new("session-bar-search", IconName::MagnifyingGlass)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.search_open)
                    .tooltip(Tooltip::text("Search Spaces and Agent Sessions"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_search(window, cx))),
            )
            .child(
                IconButton::new(
                    "session-bar-label-view",
                    match self.label_view {
                        LabelView::ByLabel => IconName::ListTree,
                        LabelView::AllSpaces => IconName::Hash,
                    },
                )
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(match self.label_view {
                    LabelView::ByLabel => {
                        "Showing Spaces by Label: Show All Spaces with Their Labels"
                    }
                    LabelView::AllSpaces => "Showing All Spaces: Show Them by Label",
                }))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_label_view(cx))),
            )
            .child(self.render_view_filter(cx))
            .child(
                IconButton::new("session-bar-new", IconName::Plus)
                    .icon_size(IconSize::Small)
                    .toggle_state(self.new_form.is_some())
                    .tooltip(|_window, cx| {
                        Tooltip::for_action(
                            "New Agent Session, Terminal, Space or Label",
                            &workspace::NewInSessionBar,
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.new_form.take().is_some() {
                            cx.notify();
                        } else {
                            this.open_new_form(None, None, window, cx);
                        }
                    })),
            )
            .when(right_window_controls, |this| {
                this.children(platform_title_bar::render_right_window_controls(
                    cx.button_layout(),
                    Box::new(CloseWindow),
                    window,
                ))
            })
    }

    /// A space's card header. `section` is the label it is shown under in the
    /// by-label view (`Some(None)`: none), for dragging; `dots` shows its labels.
    fn render_session(
        &self,
        session: &Session,
        number: usize,
        active_id: Option<WorkspaceId>,
        section: Option<Option<u64>>,
        dots: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace_id = session.workspace_id;
        let loaded_workspace = self.loaded_workspace(workspace_id, cx);
        let notified = self.space_attention(workspace_id);
        let errored = self.agents.iter().any(|agent| {
            agent.workspace_id == workspace_id && agent.status == AgentThreadStatus::Error
        });
        // Like herdr: waiting or errored first, then finished unseen, then working.
        let status = match loaded_workspace
            .as_ref()
            .map(|workspace| live_status(workspace, cx).status)
            .unwrap_or_default()
        {
            AgentThreadStatus::Running if errored => AgentThreadStatus::Error,
            AgentThreadStatus::Running if notified => AgentThreadStatus::Completed,
            status => status,
        };
        let is_renaming = self.rename_target == Some(RenameTarget::Session(workspace_id));
        let hovered = self.hovered == Some(workspace_id);
        let minimized = self.minimized(workspace_id);
        let agent_count = self
            .agents
            .iter()
            .filter(|agent| agent.workspace_id == workspace_id)
            .count();
        let this = cx.weak_entity();

        let mut item = ThreadItem::new(("session", number), session.name.clone())
            .status(status)
            .notified(notified)
            // Minimized, it keeps its arrow in sight.
            .hovered(hovered || minimized)
            .base_bg(card_color(active_id == Some(workspace_id), cx))
            .rounded(true)
            .on_hover(cx.listener(move |this, is_hovered: &bool, _window, cx| {
                if *is_hovered {
                    this.hovered = Some(workspace_id);
                } else if this.hovered == Some(workspace_id) {
                    this.hovered = None;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.click_space(workspace_id, window, cx);
            }))
            .action_slot(
                h_flex()
                    .when(hovered, |slot| {
                        slot.child(
                            IconButton::new(("close-session", number), IconName::Close)
                                .icon_size(IconSize::Small)
                                .tooltip(Tooltip::text(
                                    "Close Space: stop its agent sessions and terminals",
                                ))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.close_session(workspace_id, window, cx);
                                })),
                        )
                    })
                    // Last, so it stays in place under the mouse when the ×
                    // appears.
                    .child(
                        ButtonLike::new(("minimize-session", number))
                            .size(ButtonSize::Compact)
                            .when(minimized && agent_count > 0, |button| {
                                button.child(
                                    Label::new(agent_count.to_string())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                )
                            })
                            .child(
                                Icon::new(if minimized {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                })
                                .size(IconSize::Small)
                                .color(Color::Muted),
                            )
                            .tooltip(Tooltip::text(if minimized {
                                "Expand Space"
                            } else {
                                "Minimize Space"
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_minimized(workspace_id, cx);
                            })),
                    ),
            );
        item = if number < 9 {
            item.icon_char((number + 1).to_string())
        } else {
            item.icon(IconName::Terminal)
        };
        if is_renaming {
            item = item.title_slot(self.rename_editor.clone());
        } else {
            // The session name is the heading for its agents below it, with its
            // folder beside it on the same line.
            item = item.title_slot(
                h_flex()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        Label::new(session.name.clone())
                            .size(LabelSize::Small)
                            .weight(gpui::FontWeight::SEMIBOLD)
                            .when(loaded_workspace.is_none(), |label| {
                                label.color(Color::Muted)
                            })
                            .truncate(),
                    )
                    .when(
                        !session.folder.is_empty() && session.folder != session.name,
                        |row| {
                            row.child(
                                Label::new(session.folder.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                        },
                    )
                    .when(dots, |row| {
                        row.children(
                            self.space_labels(session)
                                .into_iter()
                                .map(|group| Self::label_dot(group, cx)),
                        )
                    }),
            );
        }

        let groups = self.label_choices(workspace_id);
        let (hidden, is_minimized) = (session.hidden, session.minimized);
        let dragged = DraggedSession {
            workspace_id,
            name: session.name.clone().into(),
            from: section,
        };
        let border_focused = cx.theme().colors().border_focused;

        let menu = right_click_menu(("session-menu", number))
            .trigger(move |_, _, _| item)
            .menu(move |window, cx| {
                let this = this.clone();
                let groups = groups.clone();
                track_menu(this.clone(), window, cx, move |mut menu, _, _| {
                    let entry = |this: &WeakEntity<SessionBar>,
                                 f: fn(
                        &mut SessionBar,
                        WorkspaceId,
                        &mut Window,
                        &mut Context<SessionBar>,
                    )| {
                        let this = this.clone();
                        move |window: &mut Window, cx: &mut App| {
                            this.update(cx, |this, cx| f(this, workspace_id, window, cx))
                                .ok();
                        }
                    };
                    menu = menu
                        .entry(
                            "New Agent Session",
                            None,
                            entry(&this, |this, id, window, cx| {
                                this.new_in_space(NewWhat::Agent, id, window, cx)
                            }),
                        )
                        .entry(
                            "New Agent Terminal",
                            None,
                            entry(&this, |this, id, window, cx| {
                                this.new_in_space(NewWhat::Terminal, id, window, cx)
                            }),
                        )
                        .entry(
                            "New Center Terminal",
                            None,
                            entry(&this, |this, id, window, cx| {
                                this.new_center_terminal(id, window, cx)
                            }),
                        )
                        .separator()
                        .entry(
                            "Rename",
                            None,
                            entry(&this, |this, id, window, cx| {
                                this.start_rename(RenameTarget::Session(id), window, cx)
                            }),
                        )
                        .entry(
                            "Move Up",
                            None,
                            entry(&this, |this, id, _, cx| this.move_session(id, true, cx)),
                        )
                        .entry(
                            "Move Down",
                            None,
                            entry(&this, |this, id, _, cx| this.move_session(id, false, cx)),
                        );
                    menu = with_space_labels(menu, "Labels", &this, workspace_id, &groups);
                    menu.separator()
                        .entry(
                            if is_minimized {
                                "Expand Space"
                            } else {
                                "Minimize Space"
                            },
                            None,
                            entry(&this, |this, id, _, cx| this.toggle_minimized(id, cx)),
                        )
                        .entry(
                            if hidden { "Unhide Space" } else { "Hide Space" },
                            None,
                            entry(&this, |this, id, _, cx| this.toggle_space_hidden(id, cx)),
                        )
                        .entry(
                            "Close Space",
                            None,
                            entry(&this, |this, id, window, cx| {
                                this.close_session(id, window, cx)
                            }),
                        )
                })
            });

        // What runs in it: agent sessions by state, and plain terminals.
        let agents = self
            .agents
            .iter()
            .filter(|agent| agent.workspace_id == workspace_id)
            .collect::<Vec<_>>();
        let count = |status: AgentThreadStatus| {
            agents.iter().filter(|agent| agent.status == status).count()
        };
        let states = [
            (count(AgentThreadStatus::Running), "working"),
            (count(AgentThreadStatus::WaitingForConfirmation), "waiting"),
            (count(AgentThreadStatus::Error), "failed"),
        ]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, state)| format!("{n} {state}"))
        .collect::<Vec<_>>();
        let mut running = match agents.len() {
            0 => "No agent sessions".to_string(),
            1 => "1 agent session".to_string(),
            n => format!("{n} agent sessions"),
        };
        if !states.is_empty() {
            running.push_str(&format!(" ({})", states.join(", ")));
        }
        match self
            .terminals
            .iter()
            .filter(|terminal| terminal.workspace_id == workspace_id)
            .count()
        {
            0 => {}
            1 => running.push_str(" · 1 terminal"),
            n => running.push_str(&format!(" · {n} terminals")),
        }
        let folder = session.folder.clone();
        let name = SharedString::from(session.name.clone());
        let labels = self
            .space_labels(session)
            .into_iter()
            .map(|group| group.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if !labels.is_empty() {
            running.push_str(&format!("\nLabels: {labels}"));
        }
        let tooltip_workspace = loaded_workspace
            .as_ref()
            .map(|workspace| workspace.downgrade());
        let row = div()
            .id(("session-row", number))
            .when(!is_renaming && !self.menu_open, |row| {
                row.tooltip(move |_, cx| {
                    let folders = tooltip_workspace
                        .as_ref()
                        .and_then(|workspace| workspace.upgrade())
                        .map(|workspace| folder_lines(&workspace, cx))
                        .filter(|lines| !lines.is_empty())
                        .unwrap_or_else(|| vec![folder.clone()]);
                    let meta = format!("{}\n{running}", folders.join("\n"));
                    Tooltip::with_meta(name.clone(), None, meta, cx)
                })
            })
            .mt_1()
            .border_t_2()
            .border_color(gpui::transparent_black())
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedSession>(move |style, _, _, _| style.border_color(border_focused))
            .on_drop(
                cx.listener(move |this, dragged: &DraggedSession, window, cx| {
                    let add = window.modifiers().secondary(cx);
                    this.drop_session(dragged, Some(workspace_id), section, add, cx);
                }),
            )
            .drag_over::<DraggedAgent>(move |style, _, _, _| style.border_color(border_focused))
            .on_drop(
                cx.listener(move |this, dragged: &DraggedAgent, window, cx| {
                    this.drop_agent_on_space(dragged, workspace_id, window, cx)
                }),
            );
        self.file_drops(
            row,
            false,
            Some((workspace_id, TerminalDrop::Place(None))),
            move |this, paths, _, cx| this.add_files(workspace_id, paths, cx),
            cx,
        )
        .child(menu)
        .into_any_element()
    }

    /// Under a space's other labels: a line that opens it, and can be dragged
    /// to move or (with ctrl) add that label.
    fn render_space_link(
        &self,
        session: &Session,
        number: usize,
        label: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace_id = session.workspace_id;
        let first = self
            .effective_group(session)
            .and_then(|id| self.groups.iter().find(|group| group.id == id))
            .map(|group| group.name.clone())
            .unwrap_or_default();
        let dragged = DraggedSession {
            workspace_id,
            name: session.name.clone().into(),
            from: Some(Some(label)),
        };
        h_flex()
            .id(("space-link", number))
            .mx_1()
            .mb_1()
            .px_2()
            .py_0p5()
            .gap_1p5()
            .rounded_md()
            .border_1()
            .border_dashed()
            .border_color(cx.theme().colors().border_variant)
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .child(
                Label::new((number + 1).to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Label::new(session.name.clone())
                        .size(LabelSize::Small)
                        .truncate(),
                ),
            )
            .child(
                Label::new(format!("also under {first}"))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .tooltip(Tooltip::text(
                "Open this space; its card is under its first label",
            ))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.activate_session_id(workspace_id, window, cx)
            }))
            .into_any_element()
    }

    /// The all-spaces view's chips: Pinned shows only pinned agents; labels
    /// show only the spaces with any of them.
    fn render_label_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        let pinned_chip = Self::filter_chip(
            "pinned-filter".into(),
            Icon::new(IconName::Pin)
                .size(IconSize::XSmall)
                .color(Color::Muted),
            "Pinned".into(),
            cx.theme().colors().text,
            self.pinned_only,
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.pinned_only = !this.pinned_only;
            cx.notify();
        }));
        h_flex()
            .px_2()
            .pb_1()
            .gap_1()
            .flex_wrap()
            .child(pinned_chip)
            .children(self.groups.iter().map(|group| {
                let group_id = group.id;
                let picked = self.label_filter.contains(&group_id);
                Self::filter_chip(
                    ("label-filter", group_id as usize).into(),
                    Self::label_dot(group, cx),
                    group.name.clone().into(),
                    Self::label_color(group, cx),
                    picked,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    if picked {
                        this.label_filter.retain(|label| *label != group_id);
                    } else {
                        this.label_filter.push(group_id);
                    }
                    cx.notify();
                }))
            }))
            .into_any_element()
    }

    /// A chip of the all-spaces view: a faint outline when off, a bright one
    /// when on; the text never dims. None on lists everything.
    fn filter_chip(
        id: ElementId,
        icon: impl IntoElement,
        name: SharedString,
        color: gpui::Hsla,
        picked: bool,
    ) -> Stateful<Div> {
        h_flex()
            .id(id)
            .flex_none()
            .gap_1()
            .px_1()
            .rounded_sm()
            .border_1()
            .cursor_pointer()
            .border_color(color.opacity(if picked { 1. } else { 0.3 }))
            .child(icon)
            .child(Label::new(name).size(LabelSize::Small))
    }

    fn render_group_header(&self, group: &SessionGroup, cx: &mut Context<Self>) -> AnyElement {
        let group_id = group.id;
        let is_renaming = self.rename_target == Some(RenameTarget::Group(group_id));
        let this = cx.weak_entity();
        let has_attention = self.sessions.iter().any(|session| {
            session.labels.contains(&group_id) && self.space_attention(session.workspace_id)
        });

        let header = h_flex()
            .id(("session-group", group_id as usize))
            .group("session-group-header")
            .on_hover(cx.listener(move |this, is_hovered: &bool, _window, _cx| {
                if *is_hovered {
                    this.hovered_group = Some(group_id);
                } else if this.hovered_group == Some(group_id) {
                    this.hovered_group = None;
                }
            }))
            .w_full()
            .px_1()
            .py_0p5()
            .gap_1()
            .rounded_sm()
            .cursor_pointer()
            .hover(|style| style.bg(cx.theme().colors().element_hover))
            .child(
                Icon::new(if group.collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .size(IconSize::Small)
                .color(Color::Muted),
            )
            .child(Self::label_dot(group, cx))
            .map(|this| {
                if is_renaming {
                    this.child(div().flex_1().child(self.rename_editor.clone()))
                } else {
                    this.child(
                        Label::new(group.name.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .when(group.collapsed && has_attention, |this| {
                        this.child(
                            Icon::new(IconName::Circle)
                                .size(IconSize::XSmall)
                                .color(Color::Accent),
                        )
                    })
                    .child(div().flex_1())
                }
            })
            .drag_over::<DraggedSession>(|style, _, _, cx| {
                style.bg(cx.theme().colors().drop_target_background)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedSession, window, cx| {
                    let add = window.modifiers().secondary(cx);
                    this.drop_session(dragged, None, Some(Some(group_id)), add, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(group_id, cx)));

        right_click_menu(("session-group-menu", group_id as usize))
            .trigger(move |_, _, _| header)
            .menu(move |window, cx| {
                let this = this.clone();
                track_menu(this.clone(), window, cx, move |menu, _, _| {
                    let entry =
                        |f: fn(&mut SessionBar, u64, &mut Window, &mut Context<SessionBar>)| {
                            let this = this.clone();
                            move |window: &mut Window, cx: &mut App| {
                                this.update(cx, |this, cx| f(this, group_id, window, cx))
                                    .ok();
                            }
                        };
                    menu.entry(
                        "Rename Label",
                        None,
                        entry(|this, id, window, cx| {
                            this.start_rename(RenameTarget::Group(id), window, cx)
                        }),
                    )
                    .entry(
                        "Change Color",
                        None,
                        entry(|this, id, _, cx| this.next_label_color(id, cx)),
                    )
                    .entry(
                        "New Space with This Label",
                        None,
                        entry(|this, id, window, cx| {
                            this.open_new_form(Some(NewWhat::Session), Some(id), window, cx)
                        }),
                    )
                    .entry(
                        "Move Up",
                        None,
                        entry(|this, id, _, cx| this.move_group(id, true, cx)),
                    )
                    .entry(
                        "Move Down",
                        None,
                        entry(|this, id, _, cx| this.move_group(id, false, cx)),
                    )
                    .separator()
                    .entry(
                        "Delete Label (keeps its spaces)",
                        None,
                        entry(|this, id, _, cx| this.delete_group(id, cx)),
                    )
                })
            })
            .into_any_element()
    }

    /// Asks which session the agent picked from "New Agent" starts in.

    /// Starts the agent picked from "New Agent" in a session's agent panel:
    /// the given session, or a new one on a folder the user picks.

    fn render_bottom_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on_right = self.side(cx) == SidebarSide::Right;
        let history_open = self.history.is_some();
        h_flex()
            .child(
                IconButton::new("session-bar-history", IconName::Clock)
                    .icon_size(IconSize::Small)
                    .toggle_state(history_open)
                    .tooltip(Tooltip::text(if history_open {
                        "Hide History"
                    } else {
                        "History: open a past agent session in this space"
                    }))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_history(window, cx))),
            )
            .p_1()
            .gap_1()
            .when(on_right, |this| this.flex_row_reverse())
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                sidebar_side_context_menu("session-bar-toggle-menu", cx)
                    .anchor(if on_right {
                        gpui::Anchor::BottomRight
                    } else {
                        gpui::Anchor::BottomLeft
                    })
                    .attach(if on_right {
                        gpui::Anchor::TopRight
                    } else {
                        gpui::Anchor::TopLeft
                    })
                    .trigger(move |_is_active, _window, _cx| {
                        let icon = if on_right {
                            IconName::ThreadsSidebarRightOpen
                        } else {
                            IconName::ThreadsSidebarLeftOpen
                        };
                        IconButton::new("session-bar-close-toggle", icon)
                            .icon_size(IconSize::Small)
                            .tooltip(Tooltip::element(move |_window, cx| {
                                v_flex()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .justify_between()
                                            .child(Label::new("Toggle Space Bar"))
                                            .child(KeyBinding::for_action(
                                                &ToggleWorkspaceSidebar,
                                                cx,
                                            )),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .justify_between()
                                            .child(Label::new("Focus Space Bar"))
                                            .child(KeyBinding::for_action(
                                                &FocusWorkspaceSidebar,
                                                cx,
                                            )),
                                    )
                                    .into_any_element()
                            }))
                            .on_click(|_, window, cx| {
                                if let Some(multi_workspace) =
                                    window.root::<MultiWorkspace>().flatten()
                                {
                                    multi_workspace.update(cx, |multi_workspace, cx| {
                                        multi_workspace.close_sidebar(window, cx);
                                    });
                                }
                            })
                    }),
            )
    }
}

fn previous_group(bar: &SessionBar, previous: WorkspaceId) -> Option<u64> {
    bar.session(previous)
        .and_then(|session| bar.effective_group(session))
}

/// The names of the workspace's folders, as shown under the session name.
fn folder_label(workspace: &Entity<Workspace>, cx: &App) -> String {
    workspace
        .read(cx)
        .root_paths(cx)
        .iter()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The session's terminals: center tabs and terminal dock (no ID), then
/// agent panel terminals.
fn session_terminals(
    workspace: &Workspace,
    cx: &App,
) -> Vec<(Entity<TerminalView>, Option<TerminalId>)> {
    let mut terminals = workspace
        .items_of_type::<TerminalView>(cx)
        .map(|terminal| (terminal, None))
        .collect::<Vec<_>>();
    if let Some(panel) = workspace.panel::<TerminalPanel>(cx) {
        for pane in panel.read(cx).panes() {
            terminals.extend(
                pane.read(cx)
                    .items_of_type::<TerminalView>()
                    .map(|terminal| (terminal, None)),
            );
        }
    }
    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
        let panel = panel.read(cx);
        terminals.extend(
            panel
                .terminal_views()
                .map(|(id, terminal)| (terminal.clone(), Some(id))),
        );
        terminals.extend(
            panel
                .session_terminal_views(cx)
                .into_iter()
                .map(|terminal| (terminal, None)),
        );
    }
    terminals
}

/// A session card's color: the panel's, shaded, more for the active session.
fn card_color(active: bool, cx: &App) -> gpui::Hsla {
    let colors = cx.theme().colors();
    colors
        .panel_background
        .blend(colors.text.opacity(if active { 0.09 } else { 0.035 }))
}

/// The terminals of a loaded session that run no agent CLI.
fn session_shells(
    workspace: &Entity<Workspace>,
    workspace_id: WorkspaceId,
    cx: &App,
) -> Vec<TerminalEntry> {
    let panel = workspace.read(cx).panel::<AgentPanel>(cx);
    session_terminals(workspace.read(cx), cx)
        .into_iter()
        .filter(|(view, _)| terminal_agent(view, cx).is_none())
        .map(|(view, agent_panel_id)| {
            let terminal = view.read(cx).terminal().read(cx);
            let busy = !terminal.shell_in_foreground();
            let title = view
                .read(cx)
                .custom_title()
                .map(str::to_string)
                .unwrap_or_else(|| terminal.title(true));
            TerminalEntry {
                target: match agent_panel_id {
                    Some(id) => AgentTarget::AgentPanelTerminal(id),
                    None => AgentTarget::Terminal(view.clone()),
                },
                lasting_id: view.read(cx).lasting_id(),
                under: match panel
                    .as_ref()
                    .map(|panel| panel.read(cx).terminal_place(&view, cx))
                {
                    Some(TerminalPlace::Under(thread_id)) => Some(thread_id),
                    _ => None,
                },
                view,
                workspace: workspace.downgrade(),
                workspace_id,
                title: title.into(),
                busy,
            }
        })
        .collect()
}

/// The profile an agent runs as, with the account it is logged in with,
/// read on each hover so a new login shows.
/// A space's folders, one per line, each with its git branch and, for a
/// linked git worktree, the checkout it was made from.
fn folder_lines(workspace: &Entity<Workspace>, cx: &App) -> Vec<String> {
    let workspace = workspace.read(cx);
    let git_store = workspace.project().read(cx).git_store().read(cx);
    workspace
        .root_paths(cx)
        .iter()
        .map(|root| {
            let mut line = root.compact().to_string_lossy().into_owned();
            let repository = git_store
                .repositories()
                .values()
                .map(|repository| repository.read(cx))
                .filter(|repository| root.starts_with(&repository.work_directory_abs_path))
                .max_by_key(|repository| repository.work_directory_abs_path.components().count());
            if let Some(repository) = repository {
                if let Some(branch) = &repository.branch {
                    line.push_str(&format!(" · {}", branch.name()));
                }
                if repository.is_linked_worktree() {
                    // The common git dir is `<checkout>/.git`, unless the repository is bare.
                    let common = &repository.common_dir_abs_path;
                    let main = if common.file_name().is_some_and(|name| name == ".git") {
                        common.parent().unwrap_or(common)
                    } else {
                        common
                    };
                    line.push_str(&format!(
                        "\ngit worktree of {}",
                        main.compact().to_string_lossy()
                    ));
                }
            }
            line
        })
        .collect()
}

/// Folders in full, `~` for home.
fn paths_label(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.compact().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A menu's section of a space's labels, ticked when it has them: click one
/// to add or remove it. Nothing without labels.
fn with_space_labels(
    mut menu: ContextMenu,
    header: &'static str,
    this: &WeakEntity<SessionBar>,
    workspace_id: WorkspaceId,
    labels: &[(u64, String, bool)],
) -> ContextMenu {
    if labels.is_empty() {
        return menu;
    }
    menu = menu.separator().header(header);
    for (label, name, has) in labels {
        let this = this.clone();
        let label = *label;
        menu = menu.toggleable_entry(
            name.clone(),
            *has,
            IconPosition::Start,
            None,
            move |_, cx| {
                this.update(cx, |this, cx| {
                    this.toggle_space_label(workspace_id, label, cx)
                })
                .ok();
            },
        );
    }
    menu
}

/// A terminal's moves at the end of its menu, the agent sessions to put it
/// under in a submenu.
fn with_terminal_moves(
    mut menu: ContextMenu,
    this: &WeakEntity<SessionBar>,
    workspace_id: WorkspaceId,
    view: &Entity<TerminalView>,
    moves: Vec<(SharedString, TerminalMove)>,
) -> ContextMenu {
    if moves.is_empty() {
        return menu;
    }
    let entry = move |menu: ContextMenu,
                      this: WeakEntity<SessionBar>,
                      view: Entity<TerminalView>,
                      (label, to): (SharedString, TerminalMove)| {
        menu.entry(label, None, move |window, cx| {
            this.update(cx, |this, cx| {
                this.move_terminal(workspace_id, view.clone(), to, window, cx)
            })
            .ok();
        })
    };
    let (under, others): (Vec<_>, Vec<_>) = moves
        .into_iter()
        .partition(|(_, to)| matches!(to, TerminalMove::Under(_)));
    let (editor, others): (Vec<_>, Vec<_>) = others
        .into_iter()
        .partition(|(_, to)| matches!(to, TerminalMove::Editor));
    menu = menu.separator();
    for item in others {
        menu = entry(menu, this.clone(), view.clone(), item);
    }
    if !under.is_empty() {
        let (this, view) = (this.clone(), view.clone());
        menu = menu.submenu("Move Under", move |mut menu, _, _| {
            for item in under.iter().cloned() {
                menu = entry(menu, this.clone(), view.clone(), item);
            }
            menu
        });
    }
    for item in editor {
        menu = entry(menu, this.clone(), view.clone(), item);
    }
    menu
}

/// Builds a right-click menu of the bar. While it's open, rows show no
/// tooltip: one would cover it.
fn track_menu(
    this: WeakEntity<SessionBar>,
    window: &mut Window,
    cx: &mut App,
    f: impl FnOnce(ContextMenu, &mut Window, &mut Context<ContextMenu>) -> ContextMenu,
) -> Entity<ContextMenu> {
    let menu = ContextMenu::build(window, cx, f);
    let set_open = move |open: bool, cx: &mut App| {
        this.update(cx, |this, cx| {
            this.menu_open = open;
            cx.notify();
        })
        .ok();
    };
    set_open(true, cx);
    cx.subscribe(&menu, move |_, _: &DismissEvent, cx| set_open(false, cx))
        .detach();
    menu
}

/// A tooltip's details with the folder on a line of its own.
fn with_dir(meta: SharedString, dir: &str) -> SharedString {
    if dir.is_empty() {
        meta
    } else {
        format!("{meta}\n{dir}").into()
    }
}

/// How long ago, and when: "2 hours ago (today 10:42)".
fn time_ago<Tz: TimeZone>(at: DateTime<Tz>, now: DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let elapsed = now.clone() - at.clone();
    let count = |n: i64, unit: &str| match n {
        1 => format!("1 {unit} ago"),
        n => format!("{n} {unit}s ago"),
    };
    let ago = if elapsed.num_minutes() < 1 {
        "just now".to_string()
    } else if elapsed.num_hours() < 1 {
        count(elapsed.num_minutes(), "minute")
    } else if elapsed.num_days() < 1 {
        count(elapsed.num_hours(), "hour")
    } else {
        count(elapsed.num_days(), "day")
    };
    let day = match (now.date_naive() - at.date_naive()).num_days() {
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        _ => at.format("%-d %b %Y").to_string(),
    };
    format!("{ago} ({day} {})", at.format("%H:%M"))
}

fn profile_meta(profile: &SharedString, dirs: &[(String, String)], cx: &App) -> SharedString {
    match agent_ui::agent_connection_store::agent_account(profile, dirs, cx) {
        Some(account) => {
            let plan = account
                .plan
                .map(|plan| format!(" · {plan}"))
                .unwrap_or_default();
            format!("{profile} · {}{plan}", account.email).into()
        }
        None => profile.clone(),
    }
}

/// Whether a terminal runs `codex` or `claude` and wrote output in the last
/// few seconds, as their spinners do while they work.
fn terminal_agent(terminal_view: &Entity<TerminalView>, cx: &App) -> Option<(String, bool)> {
    let terminal = terminal_view.read(cx).terminal().read(cx);
    let (_, launcher) = terminal.foreground_agent()?;
    // Codex and Claude Code show "esc to interrupt", OpenCode "esc interrupt", only
    // while they work. Output alone is no sign: they redraw on focus and resize.
    let working = terminal.last_n_non_empty_lines(12).iter().any(|line| {
        // OpenCode spaces its key hints out across columns.
        let line = line
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        line.contains("esc to interrupt") || line.contains("esc interrupt")
    });
    Some((launcher, working))
}

/// A warning when an agent outside Zed has this conversation open; Zed's own
/// (terminals and agent threads) are its descendants.
/// - Claude Code records each running CLI in `<config dir>/sessions/<pid>.json`
///   with its start time, which tells a live record from a reused process id.
/// - Codex holds `<CODEX_HOME>/thread-writer-locks/<id>.lock` open while a
///   client works on the conversation, and for a minute after.
#[cfg(target_os = "linux")]
fn open_outside_zed(
    conversation: &str,
    codex_home: Option<PathBuf>,
    claude_dir: Option<PathBuf>,
) -> Option<String> {
    // The parent and start time of a process, from `/proc/<pid>/stat`: after the
    // command, in parentheses, come the state, the parent and, 19 on, the start.
    let stat = |pid: u64| -> Option<(u64, String)> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        Some((fields.get(1)?.parse().ok()?, fields.get(19)?.to_string()))
    };
    let zed = u64::from(std::process::id());
    let is_zeds = |mut pid: u64| {
        while pid > 1 {
            if pid == zed {
                return true;
            }
            let Some((parent, _)) = stat(pid) else {
                return false;
            };
            pid = parent;
        }
        false
    };
    let lock_name = format!("{conversation}.lock");
    if let Some(lock) = codex_home
        .map(|dir| dir.join("thread-writer-locks").join(&lock_name))
        .filter(|lock| lock.exists())
    {
        let holds_lock = |pid: u64| {
            std::fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
                fds.flatten()
                    .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|target| target == lock))
            })
        };
        let held_outside = std::fs::read_dir("/proc").ok()?.flatten().any(|process| {
            process
                .file_name()
                .to_str()
                .and_then(|pid| pid.parse::<u64>().ok())
                .is_some_and(|pid| holds_lock(pid) && !is_zeds(pid))
        });
        if held_outside {
            return Some(
                "Codex has this conversation open outside Zed. Codex lets only one client \
                 work on it: it opens here about a minute after it is closed there."
                    .to_string(),
            );
        }
    }

    if let Some(records) = claude_dir.and_then(|dir| std::fs::read_dir(dir.join("sessions")).ok()) {
        for record in records.flatten() {
            let path = record.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let Some(record) = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            else {
                continue;
            };
            if record.get("sessionId").and_then(|id| id.as_str()) != Some(conversation) {
                continue;
            }
            let Some(pid) = record.get("pid").and_then(|pid| pid.as_u64()) else {
                continue;
            };
            let alive = stat(pid).is_some_and(|(_, start)| {
                record.get("procStart").and_then(|start| start.as_str()) == Some(start.as_str())
            });
            if alive && !is_zeds(pid) {
                let folder = record
                    .get("cwd")
                    .and_then(|cwd| cwd.as_str())
                    .unwrap_or("?");
                return Some(format!(
                    "Claude Code has this conversation open outside Zed, in {folder}. \
                     Opening it here too splits it: each copy loses the other's turns."
                ));
            }
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn open_outside_zed(
    _conversation: &str,
    _codex_home: Option<PathBuf>,
    _claude_dir: Option<PathBuf>,
) -> Option<String> {
    None
}

/// The logo of the agent a launcher or agent ID runs: a configured agent server's
/// command, or the name itself (`claude`, `codex-work`).
fn agent_logo(agent: &str, cx: &App) -> IconName {
    if agent.eq_ignore_ascii_case(agent::ZED_AGENT_ID.as_ref()) {
        IconName::ZedAgent
    } else {
        agent_ui::agent_logo(&project::AgentId::new(agent.to_string()), cx)
            .unwrap_or(IconName::Sparkle)
    }
}

/// The agents of a loaded session: agent CLIs in its terminals, then its
/// agent panel threads.
fn session_agents(
    workspace: &Entity<Workspace>,
    workspace_id: WorkspaceId,
    is_active: bool,
    cx: &App,
) -> Vec<AgentEntry> {
    let mut agents = Vec::new();
    let folder: SharedString = folder_label(workspace, cx).into();
    for (terminal_view, agent_panel_id) in session_terminals(workspace.read(cx), cx) {
        let Some((launcher, working)) = terminal_agent(&terminal_view, cx) else {
            continue;
        };
        let view = terminal_view.read(cx);
        let title = view
            .custom_title()
            .map(str::to_string)
            .or_else(|| {
                let directory = view.terminal().read(cx).working_directory()?;
                Some(directory.file_name()?.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "terminal".to_string());
        let dir = view
            .terminal()
            .read(cx)
            .working_directory()
            .map(|dir| paths_label(&[dir]))
            .unwrap_or_default();
        agents.push(AgentEntry {
            key: AgentKey::Terminal(terminal_view.entity_id()),
            workspace: workspace.downgrade(),
            workspace_id,
            folder: folder.clone(),
            dir: dir.into(),
            title: title.into(),
            agent: launcher.into(),
            conversation: view
                .terminal()
                .read(cx)
                .foreground_agent_session()
                .map(Into::into),
            agent_dirs: view.terminal().read(cx).foreground_agent_dirs(),
            status: if working {
                AgentThreadStatus::Running
            } else {
                AgentThreadStatus::Completed
            },
            target: match agent_panel_id {
                Some(id) => AgentTarget::AgentPanelTerminal(id),
                None => AgentTarget::Terminal(terminal_view.clone()),
            },
            lasting_id: Some(view.lasting_id()),
        });
    }

    // An empty draft (nothing sent or typed, no name given) shows only while it
    // is on screen in the active space. Otherwise a space loading in the
    // background, which restores its draft, would add an empty "New Agent Thread".
    let panel = workspace.read(cx).panel::<AgentPanel>(cx);
    let empty_drafts = panel
        .map(|panel| {
            let panel = panel.read(cx);
            let shown = panel
                .active_conversation_view()
                .filter(|_| is_active)
                .map(|view| view.read(cx).parent_id());
            panel
                .conversation_views()
                .into_iter()
                .filter_map(|view| {
                    let view = view.read(cx);
                    let thread_view = view.root_thread_view()?;
                    let thread_view = thread_view.read(cx);
                    (thread_view.thread.read(cx).is_draft_thread()
                        && thread_view.message_editor.read(cx).is_empty(cx)
                        && shown != Some(view.parent_id()))
                    .then(|| view.parent_id())
                })
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let store = ThreadMetadataStore::try_global(cx);
    for info in all_thread_infos_for_workspace(workspace, cx) {
        let metadata = store
            .as_ref()
            .and_then(|store| store.read(cx).entry(info.thread_id));
        if empty_drafts.contains(&info.thread_id)
            && !metadata.is_some_and(|metadata| metadata.is_lasting())
        {
            continue;
        }
        let agent = metadata
            .map(|metadata| metadata.agent_id.0.clone())
            .unwrap_or_else(|| "agent".into());
        let conversation = metadata
            .and_then(|metadata| metadata.session_id.as_ref())
            .map(|id| id.0.to_string().into());
        agents.push(AgentEntry {
            key: AgentKey::Thread(info.thread_id),
            workspace: workspace.downgrade(),
            workspace_id,
            folder: folder.clone(),
            dir: metadata
                .map(|metadata| paths_label(metadata.folder_paths().paths()))
                .unwrap_or_default()
                .into(),
            // A rename in Zed wins over the title the agent reports.
            title: metadata
                .and_then(|metadata| metadata.title_override.clone())
                .unwrap_or(info.title),
            agent,
            conversation,
            agent_dirs: Vec::new(),
            status: info.status,
            target: AgentTarget::Thread(info.thread_id),
            lasting_id: None,
        });
    }

    // Threads still loading, or that failed to, have only their record; so
    // do those not opened since the start, which open when clicked.
    let panel = workspace.read(cx).panel::<AgentPanel>(cx);
    let panel = panel.as_ref().map(|panel| panel.read(cx));
    let unloaded = panel
        .map(|panel| {
            let views = panel.conversation_views().into_iter().filter_map(|view| {
                let view = view.read(cx);
                view.root_thread_view()
                    .is_none()
                    .then(|| (view.parent_id(), Some(view.is_loading())))
            });
            views
                .chain(panel.unopened_thread_ids(cx).map(|id| (id, None)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for (thread_id, loading) in unloaded {
        let Some(metadata) = store
            .as_ref()
            .and_then(|store| store.read(cx).entry(thread_id))
            .filter(|metadata| metadata.is_lasting() && !metadata.archived)
        else {
            continue;
        };
        agents.push(AgentEntry {
            key: AgentKey::Thread(metadata.thread_id),
            workspace: workspace.downgrade(),
            workspace_id,
            folder: folder.clone(),
            dir: paths_label(metadata.folder_paths().paths()).into(),
            title: metadata.title().unwrap_or_else(|| "Thread".into()),
            agent: metadata.agent_id.0.clone(),
            conversation: metadata
                .session_id
                .as_ref()
                .map(|id| id.0.to_string().into()),
            agent_dirs: Vec::new(),
            status: if loading == Some(false) {
                AgentThreadStatus::Error
            } else {
                AgentThreadStatus::Completed
            },
            target: AgentTarget::Thread(metadata.thread_id),
            lasting_id: None,
        });
    }
    agents
}

/// The most urgent status of the session's agents, and whether any of its
/// terminals rang a bell. A terminal running `codex` or `claude` counts as a
/// running agent while it keeps writing output, as their spinners do.
fn live_status(workspace: &Entity<Workspace>, cx: &App) -> LiveStatus {
    let status_rank = |status: &AgentThreadStatus| match status {
        AgentThreadStatus::WaitingForConfirmation => 4,
        AgentThreadStatus::Running => 3,
        AgentThreadStatus::Error => 2,
        AgentThreadStatus::Unconfirmed => 1,
        AgentThreadStatus::Completed => 0,
    };
    let status = all_thread_infos_for_workspace(workspace, cx)
        .map(|info| info.status)
        .max_by_key(status_rank)
        .unwrap_or_default();

    let workspace = workspace.read(cx);
    let mut bell = workspace.panel::<AgentPanel>(cx).is_some_and(|panel| {
        panel
            .read(cx)
            .terminals(cx)
            .iter()
            .any(|terminal| terminal.has_notification)
    });
    let mut terminal_agent_running = false;
    for (terminal_view, _) in session_terminals(workspace, cx) {
        bell |= terminal_view.read(cx).has_bell();
        terminal_agent_running |=
            terminal_agent(&terminal_view, cx).is_some_and(|(_, working)| working);
    }

    let status = if terminal_agent_running && status_rank(&status) < 3 {
        AgentThreadStatus::Running
    } else {
        status
    };
    LiveStatus { status, bell }
}

impl WorkspaceSidebar for SessionBar {
    fn width(&self, cx: &App) -> Pixels {
        self.width
            .unwrap_or_else(|| AgentSettings::get_global(cx).threads_sidebar.default_width)
            .clamp(THREADS_LIST_MIN_WIDTH, THREADS_LIST_MAX_WIDTH)
    }

    fn set_width(&mut self, width: Option<Pixels>, cx: &mut Context<Self>) {
        self.width = width;
        cx.notify();
    }

    fn has_notifications(&self, _cx: &App) -> bool {
        !self.attention.is_empty() || !self.agents_attention.is_empty()
    }

    fn side(&self, cx: &App) -> SidebarSide {
        AgentSettings::get_global(cx).sidebar_side()
    }

    fn cycle_project(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_workspace_id(cx);
        let mut order = self.display_order();
        order.retain(|id| Some(*id) == active || !self.space_hidden(*id));
        if order.is_empty() {
            return;
        }
        let current = active.and_then(|active| order.iter().position(|id| *id == active));
        let next = match current {
            Some(index) if forward => (index + 1) % order.len(),
            Some(index) => (index + order.len() - 1) % order.len(),
            None => 0,
        };
        self.activate_session_id(order[next], window, cx);
    }

    fn cycle_thread(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_project(forward, window, cx);
    }

    fn activate_session(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace_id) = self.display_order().get(index).copied() {
            self.activate_session_id(workspace_id, window, cx);
        }
    }

    /// A terminal's tab or the agent panel's menu offers its moves, as its
    /// row does.
    fn extend_item_menu(
        &self,
        this: WeakEntity<Self>,
        item: &dyn workspace::ItemHandle,
        menu: ContextMenu,
        cx: &App,
    ) -> ContextMenu {
        let Some(view) = item.act_as::<TerminalView>(cx) else {
            return menu;
        };
        let Some(workspace_id) = self.terminal_space(&view) else {
            return menu;
        };
        let moves = self.terminal_moves(workspace_id, &view, cx);
        with_terminal_moves(menu, &this, workspace_id, &view, moves)
    }

    fn activate_next_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        SessionBar::activate_next_attention(self, window, cx);
    }

    /// F2: renames the label or space under the mouse; otherwise the agent
    /// session or terminal selected in the active space; otherwise that space.
    fn rename_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self.active_workspace_id(cx);
        let selected = self.selected_agent.and_then(|key| match key {
            AgentKey::Thread(thread_id) => self
                .agent(key)
                .filter(|agent| Some(agent.workspace_id) == active)
                .map(|_| RenameTarget::Thread(thread_id, "session-agent-menu")),
            AgentKey::Terminal(entity) => self
                .terminals
                .iter()
                .any(|terminal| {
                    terminal.view.entity_id() == entity && Some(terminal.workspace_id) == active
                })
                .then_some(RenameTarget::Terminal(entity)),
        });
        let target = if let Some(group_id) = self.hovered_group {
            RenameTarget::Group(group_id)
        } else if let Some(workspace_id) = self.hovered.filter(|id| Some(*id) != active) {
            RenameTarget::Session(workspace_id)
        } else if let Some(target) = selected {
            target
        } else if let Some(workspace_id) = active {
            RenameTarget::Session(workspace_id)
        } else {
            return;
        };
        self.start_rename(target, window, cx);
    }

    fn open_new_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_new_form(None, None, window, cx);
    }

    fn import_threads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_import_modal(window, cx);
    }

    fn serialized_state(&self, _cx: &App) -> Option<String> {
        serde_json::to_string(&SerializedSessionBar {
            width: self.width.map(f32::from),
            sessions: self.sessions.clone(),
            groups: self.groups.clone(),
            // A terminal's pin lasts only while Zed runs.
            pinned_agents: self
                .pinned_agents
                .iter()
                .filter(|pin| !matches!(pin, AgentPin::Terminal(..)))
                .cloned()
                .collect(),
            hidden_agents: self
                .hidden_agents
                .iter()
                .filter(|pin| !matches!(pin, AgentPin::Terminal(..)))
                .cloned()
                .collect(),
            view: self.view.clone(),
            search: self.search.clone(),
            label_view: self.label_view,
            new_what: self.new_what,
            new_agent: self.new_agent.clone(),
            agent_order: self.agent_order.clone(),
            recent_agents: self.recent_agents.clone(),
            last_active: self.last_active.clone(),
        })
        .log_err()
    }

    fn restore_serialized_state(
        &mut self,
        state: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(serialized) = serde_json::from_str::<SerializedSessionBar>(state).ok() else {
            return;
        };
        if let Some(width) = serialized.width {
            self.width = Some(px(width));
        }
        // Sessions added before the restore, such as the restored active
        // workspace, keep their place after the saved ones.
        let added = std::mem::take(&mut self.sessions);
        self.sessions = serialized.sessions;
        for session in added {
            if self.session(session.workspace_id).is_none() {
                self.sessions.push(session);
            }
        }
        self.groups = serialized.groups;
        // A group from before labels becomes the space's one label.
        for session in &mut self.sessions {
            if let Some(group) = session.group.take()
                && session.labels.is_empty()
            {
                session.labels.push(group);
            }
        }
        self.pinned_agents = serialized.pinned_agents;
        self.hidden_agents = serialized.hidden_agents;
        self.view = serialized.view;
        self.search = serialized.search;
        self.label_view = serialized.label_view;
        self.new_what = serialized.new_what;
        self.new_agent = serialized.new_agent;
        self.agent_order = serialized.agent_order;
        self.recent_agents = serialized.recent_agents;
        // The agents' own records may have been read already.
        for (pin, at) in serialized.last_active {
            self.note_active(pin, at);
        }
        // Called while the MultiWorkspace is being updated, which `refresh` reads.
        cx.defer_in(window, |this, window, cx| {
            this.refresh(cx);
            this.restore_sessions(window, cx);
        });
    }
}

impl gpui::EventEmitter<SidebarEvent> for SessionBar {}

impl Focusable for SessionBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SessionBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Selects the focused agent.
        self.on_screen(window, cx);
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let colors = cx.theme().colors();
        let bg = colors.background.blend(colors.panel_background);
        let border = colors.border;
        let on_left = self.side(cx) == SidebarSide::Left;
        let active_id = self.active_workspace_id(cx);

        let order = self.display_order();
        let number_of = |workspace_id: WorkspaceId| {
            order
                .iter()
                .position(|id| *id == workspace_id)
                .unwrap_or(usize::MAX)
        };

        let mut rows: Vec<AnyElement> = Vec::new();
        let filtering = self.searching();
        let by_label = self.label_view == LabelView::ByLabel;
        // A search finds hidden spaces in their places.
        let put_away = |session: &Session| session.hidden && !filtering;
        // A space, its agent sessions and terminals form one shaded card; the
        // active one is shaded more and has an accent bar down its left side.
        let accent = cx.theme().colors().text_accent;
        let session_block = |this: &Self,
                             session: &Session,
                             number: usize,
                             section: Option<Option<u64>>,
                             cx: &mut Context<Self>| {
            v_flex()
                .mx_1()
                .mb_1()
                .pb_0p5()
                .rounded_md()
                .bg(card_color(active_id == Some(session.workspace_id), cx))
                .border_l_2()
                .border_color(if active_id == Some(session.workspace_id) {
                    accent
                } else {
                    gpui::transparent_black()
                })
                .child(this.render_session(session, number, active_id, section, !by_label, cx))
                .children(this.render_session_rows(session, cx))
        };
        if by_label {
            let ungrouped = self
                .sessions
                .iter()
                .filter(|session| self.effective_group(session).is_none())
                .filter(|session| !put_away(session) && self.shows_session(session.workspace_id))
                .cloned()
                .collect::<Vec<_>>();
            for session in &ungrouped {
                let number = number_of(session.workspace_id);
                rows.push(session_block(self, session, number, Some(None), cx).into_any_element());
            }
            // A space with several labels is a full card where it first
            // appears, and a link to it under its other labels.
            let mut shown = HashSet::new();
            for group in self.groups.clone() {
                // While filtering, a label shows only for its matching spaces, all open.
                let sessions = self
                    .sessions
                    .iter()
                    .filter(|session| session.labels.contains(&group.id))
                    .filter(|session| {
                        !put_away(session) && self.shows_session(session.workspace_id)
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if filtering && sessions.is_empty() {
                    continue;
                }
                rows.push(self.render_group_header(&group, cx));
                if group.collapsed && !filtering {
                    shown.extend(sessions.iter().map(|session| session.workspace_id));
                    continue;
                }
                for session in &sessions {
                    let number = number_of(session.workspace_id);
                    let section = Some(Some(group.id));
                    let row = if shown.insert(session.workspace_id) {
                        session_block(self, session, number, section, cx).into_any_element()
                    } else {
                        self.render_space_link(session, number, group.id, cx)
                    };
                    rows.push(
                        div()
                            .id(("session-label", group.id as usize))
                            .pl_3()
                            .child(row)
                            .into_any_element(),
                    );
                }
            }
        } else {
            rows.push(self.render_label_filter(cx));
            for workspace_id in self.display_order() {
                let Some(session) = self.session(workspace_id).cloned() else {
                    continue;
                };
                if put_away(&session) || !self.listed_in_all_spaces(&session) {
                    continue;
                }
                let number = number_of(workspace_id);
                rows.push(session_block(self, &session, number, None, cx).into_any_element());
            }
        }
        let hidden_spaces = order
            .iter()
            .filter_map(|workspace_id| self.session(*workspace_id))
            .filter(|session| put_away(session) && (by_label || self.listed_in_all_spaces(session)))
            .cloned()
            .collect::<Vec<_>>();
        if !hidden_spaces.is_empty() {
            let unfolded = self.hidden_spaces_unfolded;
            rows.push(
                Self::hidden_line(
                    "hidden-spaces".into(),
                    match hidden_spaces.len() {
                        1 => "1 hidden space".to_string(),
                        n => format!("{n} hidden spaces"),
                    },
                    unfolded,
                    hidden_spaces
                        .iter()
                        .any(|session| active_id == Some(session.workspace_id)),
                    cx,
                )
                .mx_1()
                .pl_2()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.hidden_spaces_unfolded = !this.hidden_spaces_unfolded;
                    cx.notify();
                }))
                .into_any_element(),
            );
            if unfolded {
                for session in &hidden_spaces {
                    let number = number_of(session.workspace_id);
                    let section = by_label.then(|| self.effective_group(session));
                    let block = session_block(self, session, number, section, cx);
                    rows.push(div().pl_3().child(block).into_any_element());
                }
            }
        }

        v_flex()
            .id("session-bar")
            .key_context("SessionBar menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.new_select(1, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.new_select(-1, cx)))
            .font(ui_font)
            .map(|el| match window.window_decorations() {
                Decorations::Server => el.h_full().w(self.width(cx)),
                Decorations::Client { tiling, .. } => el
                    .absolute()
                    .top(if tiling.top { px(0.) } else { px(-1.) })
                    .bottom(if tiling.bottom { px(0.) } else { px(-1.) })
                    .when(!tiling.top, |el| el.pt_px())
                    .when(!tiling.bottom, |el| el.pb_px())
                    .map(|el| {
                        if on_left {
                            el.right(px(0.))
                                .left(if tiling.left { px(0.) } else { px(-1.) })
                                .when(!tiling.left, |el| el.pl(px(1.)))
                        } else {
                            el.left(px(0.))
                                .right(if tiling.right { px(0.) } else { px(-1.) })
                                .when(!tiling.right, |el| el.pr(px(1.)))
                        }
                    })
                    .when(on_left && !(tiling.top || tiling.left), |el| {
                        el.rounded_tl(CLIENT_SIDE_DECORATION_ROUNDING)
                    })
                    .when(on_left && !(tiling.bottom || tiling.left), |el| {
                        el.rounded_bl(CLIENT_SIDE_DECORATION_ROUNDING)
                    })
                    .when(!on_left && !(tiling.top || tiling.right), |el| {
                        el.rounded_tr(CLIENT_SIDE_DECORATION_ROUNDING)
                    })
                    .when(!on_left && !(tiling.bottom || tiling.right), |el| {
                        el.rounded_br(CLIENT_SIDE_DECORATION_ROUNDING)
                    }),
            })
            .bg(bg)
            .when(on_left, |el| el.border_r_1())
            .when(!on_left, |el| el.border_l_1())
            .border_color(border)
            .child(self.render_header(window, cx))
            .map(|this| match &self.history {
                _ if self.new_form.is_some() => this.child(self.render_new_form(cx)),
                _ if self.thread_to_place.is_some() => {
                    let thread = self.thread_to_place.clone();
                    this.children(thread.map(|thread| self.render_thread_placement(&thread, cx)))
                }
                Some((history, _)) => this.child(history.clone()),
                None => this
                    .when(self.search_open, |this| this.child(self.render_filter(cx)))
                    .child(
                        v_flex()
                            .id("session-bar-list")
                            .flex_1()
                            .p_1()
                            .gap_px()
                            .overflow_y_scroll()
                            .children(rows)
                            .when(filtering, |list| {
                                list.children(self.render_other_threads(cx))
                            })
                            .child(
                                div()
                                    .id("session-bar-drop-ungrouped")
                                    .flex_1()
                                    .min_h(px(32.))
                                    .rounded_sm()
                                    .drag_over::<DraggedSession>(|style, _, _, cx| {
                                        style.bg(cx.theme().colors().drop_target_background)
                                    })
                                    .on_drop(cx.listener(
                                        move |this, dragged: &DraggedSession, _, cx| {
                                            let to = by_label.then_some(None);
                                            this.drop_session(dragged, None, to, false, cx);
                                        },
                                    )),
                            ),
                    ),
            })
            .when(
                self.agents.iter().any(|agent| self.shows_agent(agent)),
                |this| this.child(self.render_agents(cx)),
            )
            .child(self.render_bottom_bar(cx))
    }
}

/// A row to click in the "where should this open" lists.
fn placement_option(id: ElementId, cx: &App) -> Stateful<Div> {
    h_flex()
        .id(id)
        .group("place-thread-option")
        .w_full()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .hover(|style| style.bg(cx.theme().colors().element_hover))
}

fn placement_section(label: &'static str) -> Div {
    div()
        .px_2()
        .pt_3()
        .pb_1()
        .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
}

/// Whether `text` contains every word of `filter` (lowercased words).
/// Leaves folders out of dropped paths.
fn files_only(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    paths.into_iter().filter(|path| !path.is_dir()).collect()
}

fn matches_filter(filter: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    filter.split_whitespace().all(|word| text.contains(word))
}

/// Hides a shown profile, or shows a hidden one.
fn toggle_profile(hidden: &mut Vec<String>, profile: &str) {
    match hidden.iter().position(|hidden| hidden == profile) {
        Some(index) => {
            hidden.remove(index);
        }
        None => hidden.push(profile.to_string()),
    }
}

#[cfg(test)]
#[path = "session_bar_tests.rs"]
mod tests;
