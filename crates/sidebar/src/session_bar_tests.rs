//! Tests of the session bar's own logic: which workspaces become spaces, their
//! names, order, labels, search, and what is saved across restarts.

use super::*;
use agent::ThreadStore;
use agent_ui::terminal_thread_metadata_store::{
    TerminalThreadMetadataStore, TestTerminalMetadataDbName,
};
use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use pretty_assertions::assert_eq;
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use std::sync::Arc;
use util::path;

fn init_test(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT_TEST_DATABASE: AtomicUsize = AtomicUsize::new(0);
    let test_database_id = NEXT_TEST_DATABASE.fetch_add(1, Ordering::SeqCst);
    cx.update(|cx| {
        cx.set_global(agent_ui::thread_metadata_store::TestMetadataDbName(
            format!("SESSION_BAR_THREAD_METADATA_{test_database_id}"),
        ));
        cx.set_global(TestTerminalMetadataDbName(format!(
            "SESSION_BAR_TERMINAL_THREAD_METADATA_{test_database_id}"
        )));
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        ThreadStore::init_global(cx);
        ThreadMetadataStore::init_global(cx);
        TerminalThreadMetadataStore::init_global(cx);
        language_model::LanguageModelRegistry::test(cx);
        prompt_store::init(cx);
    });
}

/// A window on `/work` whose workspace has a database ID, and its bar.
async fn setup(
    cx: &mut TestAppContext,
) -> (
    Entity<MultiWorkspace>,
    Entity<SessionBar>,
    Arc<dyn fs::Fs>,
    &mut VisualTestContext,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/work"), json!({ "a.txt": "" })).await;
    let project = Project::test(fs.clone(), [path!("/work").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    multi_workspace.update(cx, |multi_workspace, cx| {
        multi_workspace
            .workspace()
            .update(cx, |workspace, _| workspace.set_random_database_id())
    });
    let bar =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    cx.run_until_parked();
    (multi_workspace, bar, fs, cx)
}

fn id(value: i64) -> WorkspaceId {
    WorkspaceId::from_i64(value)
}

fn space(value: i64, name: &str, labels: &[u64]) -> Session {
    Session {
        workspace_id: id(value),
        name: name.to_string(),
        folder: String::new(),
        labels: labels.to_vec(),
        group: None,
    }
}

fn label(id: u64, name: &str) -> SessionGroup {
    SessionGroup {
        id,
        name: name.to_string(),
        collapsed: false,
        color: None,
    }
}

fn names(bar: &SessionBar) -> Vec<String> {
    bar.sessions
        .iter()
        .map(|session| session.name.clone())
        .collect()
}

/// The workspace the user is in becomes a space; one opened in the
/// background (as agents do for worktrees) does not until switched to.
#[gpui::test]
async fn test_only_the_active_workspace_becomes_a_space(cx: &mut TestAppContext) {
    let (multi_workspace, bar, fs, cx) = setup(cx).await;
    bar.read_with(cx, |bar, _| assert_eq!(names(bar), vec!["work"]));
    let first = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

    let project = Project::test(fs, [path!("/work").as_ref()], cx).await;
    let second = multi_workspace.update_in(cx, |mw, window, cx| {
        mw.test_add_workspace(project, window, cx)
    });
    second.update(cx, |workspace, _| workspace.set_random_database_id());
    multi_workspace.update_in(cx, |mw, window, cx| {
        mw.activate(first.clone(), None, window, cx)
    });
    bar.update(cx, |bar, cx| bar.refresh(cx));
    bar.read_with(cx, |bar, _| {
        assert_eq!(
            names(bar),
            vec!["work"],
            "a background workspace is no space"
        )
    });

    multi_workspace.update_in(cx, |mw, window, cx| {
        mw.activate(second.clone(), None, window, cx)
    });
    cx.run_until_parked();
    bar.read_with(cx, |bar, _| {
        assert_eq!(
            names(bar),
            vec!["work", "work 2"],
            "switched to, it is a space, named apart from the other on its folder"
        )
    });
}

#[gpui::test]
async fn test_unique_names(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.sessions = vec![space(1, "work", &[]), space(2, "work 2", &[])];
        assert_eq!(bar.unique_name("work"), "work 3");
        assert_eq!(bar.unique_name("other"), "other");
    });
}

/// Spaces are numbered: unlabeled ones first, then each label's in label
/// order; a space with several labels where it first appears; a label that
/// was deleted counts as none.
#[gpui::test]
async fn test_display_order(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.groups = vec![label(1, "Client"), label(2, "Home")];
        bar.sessions = vec![
            space(1, "a", &[2]),
            space(2, "b", &[]),
            space(3, "c", &[1, 2]),
            space(4, "d", &[1]),
            space(5, "e", &[99]),
        ];
        assert_eq!(bar.display_order(), vec![id(2), id(5), id(3), id(4), id(1)]);
    });
}

/// Every word of the search must match the row or its space: names, labels,
/// folders, conversation IDs, each per the search options.
#[gpui::test]
async fn test_search_matches_a_row_with_its_space(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.groups = vec![label(1, "Client")];
        let mut payments = space(1, "Payments", &[1]);
        payments.folder = "shop".to_string();
        bar.sessions = vec![payments];
        let matches = |bar: &mut SessionBar, filter: &str| {
            bar.filter = filter.to_string();
            bar.row_matches(id(1), &["Code review"], "claude-work", Some("conv-123"))
        };

        assert!(matches(bar, "client review"), "label and row title");
        assert!(matches(bar, "payments shop"), "space name and folder");
        assert!(matches(bar, "claude-work"), "agent profile");
        assert!(matches(bar, "conv-123"), "conversation ID");
        assert!(!matches(bar, "client deploy"), "every word must match");

        bar.search.folders = false;
        assert!(!matches(bar, "shop"), "folders can be left out");
        bar.search.conversation_ids = false;
        assert!(
            !matches(bar, "conv-123"),
            "conversation IDs can be left out"
        );
        bar.search.titles = false;
        assert!(!matches(bar, "payments"), "titles can be left out");
        assert!(matches(bar, "claude-work"), "the profile always counts");
    });
}

/// Dragging a space in the by-label view moves it to the other label, or
/// adds that label; dragging to the unlabeled spaces takes the label away.
#[gpui::test]
async fn test_dragging_a_space_between_labels(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    let dragged = |value: i64, from: Option<Option<u64>>| DraggedSession {
        workspace_id: id(value),
        name: "".into(),
        from,
    };
    bar.update(cx, |bar, cx| {
        bar.groups = vec![label(1, "Client"), label(2, "Home")];
        bar.sessions = vec![space(1, "a", &[1, 2]), space(2, "b", &[1])];
        let labels = |bar: &SessionBar, value: i64| bar.session(id(value)).unwrap().labels.clone();

        bar.drop_session(&dragged(2, Some(Some(1))), None, Some(Some(2)), false, cx);
        assert_eq!(labels(bar, 2), vec![2], "moved from Client to Home");

        bar.drop_session(&dragged(2, Some(Some(2))), None, Some(Some(1)), true, cx);
        assert_eq!(labels(bar, 2), vec![2, 1], "Client added, Home kept");

        bar.drop_session(&dragged(1, Some(Some(1))), None, Some(Some(2)), false, cx);
        assert_eq!(labels(bar, 1), vec![2], "already in Home: Client just goes");

        bar.drop_session(&dragged(1, Some(Some(2))), None, Some(None), false, cx);
        assert!(labels(bar, 1).is_empty(), "to the unlabeled spaces");

        // In the all-spaces view a drag only reorders.
        bar.drop_session(&dragged(2, None), Some(id(1)), None, false, cx);
        assert_eq!(names(bar), vec!["b", "a"]);
        assert_eq!(labels(bar, 2), vec![2, 1]);
    });
}

/// What the bar saves comes back after a restart, except pins of terminals
/// that have no conversation yet, which last only while Zed runs. Spaces
/// added before the restore follow the saved ones.
#[gpui::test]
async fn test_saved_state_comes_back(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let saved = bar.update(cx, |bar, cx| {
        bar.groups = vec![label(7, "Client")];
        bar.sessions = vec![space(1, "a", &[7]), space(2, "b", &[])];
        bar.pinned_agents = vec![
            AgentPin::Conversation("conv-1".into()),
            AgentPin::Terminal(42),
        ];
        bar.search.folders = false;
        bar.view.hide_terminals = true;
        bar.label_view = LabelView::ByLabel;
        bar.serialized_state(cx).expect("saves")
    });

    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |bar, window, cx| {
        assert_eq!(
            names(bar),
            vec!["work"],
            "the active workspace, before the restore"
        );
        bar.restore_serialized_state(&saved, window, cx);
    });
    cx.run_until_parked();
    restored.read_with(cx, |bar, _| {
        assert_eq!(names(bar), vec!["a", "b", "work"]);
        assert_eq!(bar.session(id(1)).unwrap().labels, vec![7]);
        assert_eq!(bar.groups.len(), 1);
        assert!(bar.pinned_agents == vec![AgentPin::Conversation("conv-1".into())]);
        assert!(!bar.search.folders);
        assert!(bar.view.hide_terminals);
        assert!(bar.label_view == LabelView::ByLabel);
    });
}

/// A space saved before labels had one group: it becomes its one label.
#[gpui::test]
async fn test_a_group_from_before_labels_becomes_a_label(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    let old = json!({
        "groups": [{ "id": 3, "name": "Client" }],
        "sessions": [
            { "workspace_id": 1, "name": "a", "group": 3 },
            { "workspace_id": 2, "name": "b" },
        ],
    })
    .to_string();
    bar.update_in(cx, |bar, window, cx| {
        bar.restore_serialized_state(&old, window, cx)
    });
    cx.run_until_parked();
    bar.update(cx, |bar, cx| {
        assert_eq!(bar.session(id(1)).unwrap().labels, vec![3]);
        assert!(bar.session(id(2)).unwrap().labels.is_empty());
        let saved = bar.serialized_state(cx).unwrap();
        assert!(!saved.contains("\"group\""), "saved again as labels only");
    });
}

/// Closing a space that isn't loaded removes it; the last space of a window
/// can't be closed.
#[gpui::test]
async fn test_closing_spaces(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let active = multi_workspace
        .read_with(cx, |mw, cx| mw.workspace().read(cx).database_id())
        .unwrap();
    bar.update(cx, |bar, _| bar.sessions.push(space(1, "unloaded", &[])));

    bar.update_in(cx, |bar, window, cx| bar.close_session(id(1), window, cx));
    cx.run_until_parked();
    bar.read_with(cx, |bar, _| assert_eq!(names(bar), vec!["work"]));

    bar.update_in(cx, |bar, window, cx| bar.close_session(active, window, cx));
    cx.run_until_parked();
    bar.read_with(cx, |bar, _| assert_eq!(names(bar), vec!["work"]));
    multi_workspace.read_with(cx, |mw, _| assert_eq!(mw.workspaces().count(), 1));
}

fn agent(space: i64, thread_id: ThreadId, title: &str, profile: &str) -> AgentEntry {
    AgentEntry {
        key: AgentKey::Thread(thread_id),
        workspace: WeakEntity::new_invalid(),
        workspace_id: id(space),
        folder: SharedString::default(),
        dir: SharedString::default(),
        title: title.to_string().into(),
        agent: profile.to_string().into(),
        conversation: None,
        agent_dirs: Vec::new(),
        status: AgentThreadStatus::Completed,
        target: AgentTarget::Thread(thread_id),
    }
}

/// A thread saved in History, `minutes` after a fixed time.
fn history_thread(
    thread_id: ThreadId,
    title: &str,
    profile: &str,
    conversation: &str,
    folder: &str,
    minutes: u32,
) -> ThreadMetadata {
    use chrono::TimeZone as _;
    ThreadMetadata {
        thread_id,
        session_id: Some(agent_client_protocol::v2::schema::SessionId::new(
            conversation.to_string(),
        )),
        agent_id: project::AgentId::new(profile.to_string()),
        title: Some(title.to_string().into()),
        title_override: None,
        updated_at: chrono::Utc
            .with_ymd_and_hms(2026, 1, 1, 0, minutes, 0)
            .unwrap(),
        created_at: None,
        interacted_at: None,
        worktree_paths: project::WorktreePaths::from_folder_paths(&util::path_list::PathList::new(
            &[PathBuf::from(folder)],
        )),
        remote_connection: None,
        archived: false,
    }
}

fn titles(threads: Vec<ThreadMetadata>) -> Vec<String> {
    threads
        .iter()
        .map(|thread| thread.display_title().to_string())
        .collect()
}

/// While searching, threads in History that match and that no space has
/// open are offered as "Other threads", newest first; per the search options.
#[gpui::test]
async fn test_search_falls_back_to_history(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    let open_thread = ThreadId::new();
    cx.update(|_, cx| {
        let threads = vec![
            history_thread(
                ThreadId::new(),
                "Deploy script",
                "claude-work",
                "c-1",
                "/srv/app",
                1,
            ),
            history_thread(
                ThreadId::new(),
                "Deploy docs",
                "codex-home",
                "c-2",
                "/srv/docs",
                2,
            ),
            history_thread(
                open_thread,
                "Deploy fix",
                "claude-work",
                "c-3",
                "/srv/app",
                3,
            ),
            history_thread(
                ThreadId::new(),
                "Login bug",
                "claude-work",
                "c-4",
                "/srv/app",
                4,
            ),
        ];
        ThreadMetadataStore::global(cx).update(cx, |store, cx| store.save_all(threads, cx));
    });
    cx.run_until_parked();

    bar.update(cx, |bar, cx| {
        bar.sessions = vec![space(1, "work", &[])];
        bar.agents = vec![agent(1, open_thread, "Deploy fix", "claude-work")];
        assert!(bar.other_threads(cx).is_empty(), "nothing until searching");

        bar.filter = "deploy".into();
        assert_eq!(
            titles(bar.other_threads(cx)),
            vec!["Deploy docs", "Deploy script"],
            "matches not open in a space, newest first"
        );

        bar.filter = "deploy app".into();
        assert_eq!(
            titles(bar.other_threads(cx)),
            vec!["Deploy script"],
            "by folder"
        );
        bar.filter = "c-4".into();
        assert_eq!(
            titles(bar.other_threads(cx)),
            vec!["Login bug"],
            "by conversation ID"
        );
        bar.filter = "codex-home".into();
        assert_eq!(
            titles(bar.other_threads(cx)),
            vec!["Deploy docs"],
            "by profile"
        );

        bar.filter = "deploy".into();
        bar.view.hidden_profiles = vec!["codex-home".into()];
        assert_eq!(
            titles(bar.other_threads(cx)),
            vec!["Deploy script"],
            "hidden profiles stay hidden"
        );
        bar.search.hidden_profiles = Some(Vec::new());
        assert_eq!(
            titles(bar.other_threads(cx)).len(),
            2,
            "the search's own profiles, while searching"
        );

        bar.search.history = false;
        assert!(bar.other_threads(cx).is_empty(), "History can be left out");
    });
}

/// The view filter hides agent profiles; the search can pick its own; a
/// space shows while searching if it or one of its agents matches.
#[gpui::test]
async fn test_view_filter_and_search_pick_what_shows(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.sessions = vec![space(1, "shop", &[]), space(2, "blog", &[])];
        bar.agents = vec![
            agent(1, ThreadId::new(), "Refund flow", "claude-work"),
            agent(2, ThreadId::new(), "Theme tweaks", "codex-home"),
        ];
        let shown = |bar: &SessionBar| {
            bar.agents
                .iter()
                .filter(|agent| bar.shows_agent(agent))
                .map(|agent| agent.title.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(bar), vec!["Refund flow", "Theme tweaks"]);

        bar.view.hidden_profiles = vec!["codex-home".into()];
        assert_eq!(shown(bar), vec!["Refund flow"], "a hidden profile");

        bar.filter = "theme".into();
        assert!(shown(bar).is_empty(), "the search follows the view filter");
        bar.search.hidden_profiles = Some(Vec::new());
        assert_eq!(shown(bar), vec!["Theme tweaks"], "unless it has its own");
        assert!(bar.shows_session(id(2)), "a space with a matching agent");
        assert!(!bar.shows_session(id(1)));

        bar.filter = "shop".into();
        assert!(bar.shows_session(id(1)), "a space matching by name");
        assert_eq!(
            shown(bar),
            vec!["Refund flow"],
            "its agents match through its name"
        );

        bar.search.sessions = false;
        assert!(!bar.shows_session(id(1)), "the spaces can be left out");
    });
}

/// Labels: a space gets and loses them; deleting one takes it off every
/// space and out of the chip filter; labels reorder.
#[gpui::test]
async fn test_labels(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, cx| {
        bar.groups = vec![label(1, "Client"), label(2, "Home"), label(3, "Ops")];
        bar.sessions = vec![space(1, "a", &[]), space(2, "b", &[1])];
        let labels = |bar: &SessionBar, value: i64| bar.session(id(value)).unwrap().labels.clone();

        bar.toggle_space_label(id(1), 2, cx);
        bar.toggle_space_label(id(1), 1, cx);
        assert_eq!(labels(bar, 1), vec![2, 1], "in the order given");
        bar.toggle_space_label(id(1), 2, cx);
        assert_eq!(labels(bar, 1), vec![1]);
        assert_eq!(
            bar.label_choices(id(1)),
            vec![
                (1, "Client".to_string(), true),
                (2, "Home".to_string(), false),
                (3, "Ops".to_string(), false),
            ]
        );

        bar.label_filter = vec![1, 3];
        bar.delete_group(1, cx);
        assert!(labels(bar, 1).is_empty() && labels(bar, 2).is_empty());
        assert_eq!(bar.label_filter, vec![3]);

        bar.move_group(3, true, cx);
        let order = bar.groups.iter().map(|group| group.id).collect::<Vec<_>>();
        assert_eq!(order, vec![3, 2]);
        bar.move_group(3, true, cx);
        assert_eq!(bar.groups[0].id, 3, "the first stays first");
    });
}

/// The all-spaces view lists spaces with any picked label chip, and with the
/// Pinned chip only spaces with a pinned agent, which alone show there.
#[gpui::test]
async fn test_label_and_pinned_chips(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.groups = vec![label(1, "Client"), label(2, "Home")];
        bar.sessions = vec![
            space(1, "a", &[1]),
            space(2, "b", &[2]),
            space(3, "c", &[1, 2]),
            space(4, "d", &[]),
        ];
        let pinned = ThreadId::new();
        bar.agents = vec![
            agent(2, pinned, "Pinned one", "claude-work"),
            agent(2, ThreadId::new(), "Other", "claude-work"),
            agent(3, ThreadId::new(), "Unpinned", "claude-work"),
        ];
        bar.pinned_agents = vec![AgentPin::Thread(pinned)];
        let listed = |bar: &SessionBar| {
            bar.sessions
                .iter()
                .filter(|session| bar.listed_in_all_spaces(session))
                .map(|session| session.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(listed(bar), vec!["a", "b", "c", "d"]);
        bar.label_filter = vec![2];
        assert_eq!(listed(bar), vec!["b", "c"]);
        bar.label_filter = vec![1, 2];
        assert_eq!(listed(bar), vec!["a", "b", "c"], "any picked label");

        bar.label_filter.clear();
        bar.pinned_only = true;
        assert_eq!(listed(bar), vec!["b"]);
        let shown = bar
            .agents
            .iter()
            .filter(|agent| bar.shows_agent(agent))
            .map(|agent| agent.title.to_string())
            .collect::<Vec<_>>();
        assert_eq!(shown, vec!["Pinned one"]);
    });
}

/// The agents list: pinned first, then by space number, then in the order
/// they were dragged into; a pin survives saving, and toggles.
#[gpui::test]
async fn test_agent_order_and_pins(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, cx| {
        bar.groups = vec![label(1, "Client")];
        // Space 2 is unlabeled, so it is numbered before space 1.
        bar.sessions = vec![space(1, "labeled", &[1]), space(2, "plain", &[])];
        let (first, second, third, fourth) = (
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
        );
        bar.agents = vec![
            agent(1, first, "in labeled", "claude-work"),
            agent(2, second, "plain one", "claude-work"),
            agent(2, third, "plain two", "claude-work"),
            agent(1, fourth, "pinned", "claude-work"),
        ];
        bar.agents_order = bar.agents.iter().map(|agent| agent.key).collect();
        bar.agent_order = vec![AgentPin::Thread(third)];
        let sorted = |bar: &SessionBar| {
            bar.sorted_agents()
                .into_iter()
                .map(|(_, agent)| agent.title.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            sorted(bar),
            vec!["plain two", "plain one", "in labeled", "pinned"],
            "space order, then dragged order"
        );

        bar.toggle_agent_pin(AgentKey::Thread(fourth), cx);
        assert_eq!(sorted(bar)[0], "pinned", "pinned first");
        let saved = bar.serialized_state(cx).unwrap();
        assert!(saved.contains(&serde_json::to_string(&AgentPin::Thread(fourth)).unwrap()));
        bar.toggle_agent_pin(AgentKey::Thread(fourth), cx);
        assert!(bar.pinned_agents.is_empty());
    });
}

fn picks(bar: &SessionBar, cx: &App) -> Vec<String> {
    bar.new_rows(cx)
        .iter()
        .map(|row| row.label.to_string())
        .collect()
}

fn step(bar: &SessionBar) -> Option<NewStep> {
    bar.new_form.as_ref().map(|form| form.step)
}

/// The "New" wizard: one question at a time, the last choice highlighted,
/// Esc one step back and out.
#[gpui::test]
async fn test_new_wizard_steps(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let active = multi_workspace
        .read_with(cx, |mw, cx| mw.workspace().read(cx).database_id())
        .unwrap();
    bar.update_in(cx, |bar, window, cx| {
        bar.groups = vec![label(1, "Client")];
        bar.sessions.push(space(1, "labeled", &[1]));
        bar.new_what = Some(NewWhat::Terminal);
        bar.open_new_form(None, None, window, cx);
        assert!(step(bar) == Some(NewStep::What));
        assert_eq!(
            picks(bar, cx),
            vec!["Agent session", "Space", "Label", "Terminal"]
        );
        assert_eq!(
            bar.new_form.as_ref().unwrap().selected,
            3,
            "what was started last"
        );

        // Terminal → where: every space in bar order, then a new one; the
        // space you're on highlighted.
        bar.confirm_new(window, cx);
        assert!(step(bar) == Some(NewStep::Where));
        assert_eq!(picks(bar, cx), vec!["work", "labeled", "New space…"]);
        let selected = bar.new_form.as_ref().unwrap().selected;
        assert!(matches!(
            bar.new_rows(cx)[selected].pick,
            NewPick::Session(Some(id)) if id == active
        ));

        bar.new_pick(2, window, cx);
        assert!(step(bar) == Some(NewStep::Details), "a new space's details");
        bar.new_back(window, cx);
        assert!(step(bar) == Some(NewStep::Where));
        bar.new_back(window, cx);
        assert!(step(bar) == Some(NewStep::What));

        bar.new_pick(0, window, cx);
        assert!(step(bar) == Some(NewStep::Agent), "which agent");
        assert_eq!(picks(bar, cx)[0], "Zed Agent");
        bar.new_back(window, cx);
        bar.new_pick(2, window, cx);
        assert!(step(bar) == Some(NewStep::Details), "a label's name");
        bar.new_back(window, cx);
        bar.new_back(window, cx);
        assert!(bar.new_form.is_none(), "Esc on the first step closes it");

        // From a space's menu: which agent, then it starts there; Esc closes.
        bar.new_in_space(NewWhat::Agent, id(1), window, cx);
        assert!(step(bar) == Some(NewStep::Agent));
        assert!(bar.new_form.as_ref().unwrap().session == Some(id(1)));
        bar.new_back(window, cx);
        assert!(bar.new_form.is_none());
    });
}

/// Agents that finish while running, or wait for input, want the user;
/// `ctrl-alt-u` goes to waiting or failed ones first, then finished ones,
/// and the space shows it. A terminal agent's pin follows it to its
/// conversation once it has one.
#[gpui::test]
async fn test_agents_wanting_attention(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, _| {
        bar.sessions = vec![space(1, "a", &[]), space(2, "b", &[])];
        let (worker, waiting, failed, idle) = (
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
            ThreadId::new(),
        );
        let with_status = |space, thread_id, title, status| AgentEntry {
            status,
            ..agent(space, thread_id, title, "claude-work")
        };
        let mut agents = vec![
            with_status(1, worker, "worker", AgentThreadStatus::Running),
            with_status(1, idle, "idle", AgentThreadStatus::Completed),
            with_status(2, failed, "failed", AgentThreadStatus::Error),
        ];
        bar.track_agents(&agents);
        bar.agents = agents.clone();
        let wanting = |bar: &SessionBar| {
            bar.agents_wanting_attention()
                .into_iter()
                .map(|(_, agent)| agent.title.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(wanting(bar), vec!["failed"]);
        assert!(!bar.space_attention(id(1)));

        agents[0].status = AgentThreadStatus::Completed;
        agents.push(with_status(
            2,
            waiting,
            "waiting",
            AgentThreadStatus::WaitingForConfirmation,
        ));
        bar.track_agents(&agents);
        bar.agents = agents.clone();
        assert_eq!(
            wanting(bar),
            vec!["failed", "waiting", "worker"],
            "urgent first, then the one that finished"
        );
        assert!(bar.space_attention(id(1)), "its space shows it");

        // An agent that is gone no longer counts.
        agents.remove(0);
        bar.track_agents(&agents);
        bar.agents = agents;
        assert!(!bar.space_attention(id(1)));

        let terminal = EntityId::from(7u64);
        bar.pinned_agents = vec![AgentPin::Terminal(terminal.as_u64())];
        let cli = AgentEntry {
            key: AgentKey::Terminal(terminal),
            conversation: Some("conv-9".into()),
            target: AgentTarget::AgentPanelTerminal(TerminalId::test_new()),
            ..agent(1, ThreadId::new(), "codex", "codex-work")
        };
        assert!(bar.track_agents(&[cli]), "the pin changed: save");
        assert!(bar.pinned_agents == vec![AgentPin::Conversation("conv-9".into())]);
    });
}

/// F2 renames what is under the mouse (a label, another space), else the
/// selected agent session of the active space, else the active space; the
/// new name is kept, an empty one ignored.
#[gpui::test]
async fn test_rename_target(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let active = multi_workspace
        .read_with(cx, |mw, cx| mw.workspace().read(cx).database_id())
        .unwrap();
    let thread_id = ThreadId::new();
    bar.update_in(cx, |bar, window, cx| {
        bar.groups = vec![label(1, "Client")];
        bar.sessions.push(space(1, "other", &[]));
        let target = |bar: &mut SessionBar, window: &mut Window, cx: &mut Context<SessionBar>| {
            bar.rename_session(window, cx);
            let target = bar.rename_target;
            bar.rename_target = None;
            target
        };

        assert!(target(bar, window, cx) == Some(RenameTarget::Session(active)));
        bar.agents = vec![agent(1, thread_id, "elsewhere", "claude-work")];
        bar.selected_agent = Some(AgentKey::Thread(thread_id));
        assert!(
            target(bar, window, cx) == Some(RenameTarget::Session(active)),
            "an agent of another space is not renamed"
        );
        bar.agents[0].workspace_id = active;
        assert!(matches!(
            target(bar, window, cx),
            Some(RenameTarget::Thread(id, _)) if id == thread_id
        ));
        bar.hovered = Some(id(1));
        assert!(target(bar, window, cx) == Some(RenameTarget::Session(id(1))));
        bar.hovered_group = Some(1);
        assert!(target(bar, window, cx) == Some(RenameTarget::Group(1)));

        bar.start_rename(RenameTarget::Session(id(1)), window, cx);
        bar.rename_editor
            .update(cx, |editor, cx| editor.set_text("  Review  ", window, cx));
        bar.finish_rename(window, cx);
        assert_eq!(bar.session(id(1)).unwrap().name, "Review");

        bar.start_rename(RenameTarget::Group(1), window, cx);
        bar.rename_editor
            .update(cx, |editor, cx| editor.set_text("   ", window, cx));
        bar.finish_rename(window, cx);
        assert_eq!(bar.groups[0].name, "Client", "an empty name is ignored");
    });
}

/// Move Up / Move Down swaps a space with its neighbor among the spaces
/// shown with it: in its label, past spaces of other labels.
#[gpui::test]
async fn test_moving_spaces_up_and_down(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, cx| {
        bar.groups = vec![label(1, "Client")];
        bar.sessions = vec![space(1, "a", &[1]), space(2, "b", &[]), space(3, "c", &[1])];
        bar.move_session(id(3), true, cx);
        assert_eq!(
            names(bar),
            vec!["c", "b", "a"],
            "past b, which has no label"
        );
        bar.move_session(id(3), true, cx);
        assert_eq!(names(bar), vec!["c", "b", "a"], "first in its label");
        bar.move_session(id(2), false, cx);
        assert_eq!(names(bar), vec!["c", "b", "a"], "alone without a label");
    });
}

/// Dragging an agent session before another of its space puts it there,
/// remembered; an agent running in a terminal can't move to another space.
#[gpui::test]
async fn test_dragging_agent_sessions(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update_in(cx, |bar, window, cx| {
        bar.sessions = vec![space(1, "a", &[]), space(2, "b", &[])];
        let (first, second, third) = (ThreadId::new(), ThreadId::new(), ThreadId::new());
        let terminal = EntityId::from(9u64);
        bar.agents = vec![
            agent(1, first, "first", "claude-work"),
            agent(1, second, "second", "claude-work"),
            agent(1, third, "third", "claude-work"),
            AgentEntry {
                key: AgentKey::Terminal(terminal),
                target: AgentTarget::AgentPanelTerminal(TerminalId::test_new()),
                ..agent(2, ThreadId::new(), "cli", "codex-work")
            },
        ];
        bar.agents_order = bar.agents.iter().map(|agent| agent.key).collect();
        let order = |bar: &SessionBar| {
            bar.sorted_agents()
                .into_iter()
                .map(|(_, agent)| agent.title.to_string())
                .collect::<Vec<_>>()
        };
        let dragged = |key, space| DraggedAgent {
            key,
            workspace_id: id(space),
            title: "".into(),
        };

        bar.drop_agent(
            &dragged(AgentKey::Thread(third), 1),
            id(1),
            Some(AgentKey::Thread(first)),
            window,
            cx,
        );
        assert_eq!(order(bar), vec!["third", "first", "second", "cli"]);
        assert!(!bar.agent_order.is_empty(), "remembered");

        bar.drop_agent(
            &dragged(AgentKey::Thread(second), 1),
            id(1),
            Some(AgentKey::Thread(third)),
            window,
            cx,
        );
        assert_eq!(order(bar), vec!["second", "third", "first", "cli"]);
        bar.drop_agent(
            &dragged(AgentKey::Thread(first), 1),
            id(1),
            None,
            window,
            cx,
        );
        assert_eq!(
            order(bar),
            vec!["second", "third", "first", "cli"],
            "dropped on its own space: nothing changes"
        );

        bar.drop_agent(
            &dragged(AgentKey::Terminal(terminal), 2),
            id(1),
            None,
            window,
            cx,
        );
        assert!(
            bar.agents
                .iter()
                .all(|agent| agent.key != AgentKey::Terminal(terminal)
                    || agent.workspace_id == id(2)),
            "a terminal agent stays in its space"
        );
        assert_eq!(order(bar), vec!["second", "third", "first", "cli"]);
    });
}
