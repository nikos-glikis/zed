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
        files: Vec::new(),
        hidden: false,
        minimized: false,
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
            AgentPin::Terminal(id(1), uuid::Uuid::new_v4()),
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
        lasting_id: None,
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

/// Hidden agent sessions and spaces leave the lists but not the search, and
/// stay hidden across a restart. One that finishes or needs the user comes
/// back with its space, unless the user is looking at it.
#[gpui::test]
async fn test_hidden_agent_sessions_and_spaces(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let (quiet, worker) = (ThreadId::new(), ThreadId::new());
    let saved = bar.update(cx, |bar, cx| {
        bar.sessions = vec![space(1, "a", &[]), space(2, "b", &[]), space(3, "c", &[])];
        let mut agents = vec![
            agent(1, quiet, "quiet", "claude-work"),
            AgentEntry {
                status: AgentThreadStatus::Running,
                ..agent(2, worker, "worker", "claude-work")
            },
        ];
        bar.track_agents(&agents);
        bar.agents = agents.clone();
        let listed = |bar: &SessionBar| {
            bar.agents
                .iter()
                .filter(|agent| bar.listed_in_agents(agent))
                .map(|agent| agent.title.to_string())
                .collect::<Vec<_>>()
        };

        bar.toggle_agent_hidden(AgentKey::Thread(quiet), cx);
        assert_eq!(listed(bar), vec!["worker"]);
        assert!(bar.row_hidden(SpaceRow::Agent(0)));
        bar.toggle_agent_hidden(AgentKey::Thread(worker), cx);
        bar.toggle_space_hidden(id(2), cx);
        assert!(listed(bar).is_empty());
        assert_eq!(
            bar.display_order(),
            vec![id(1), id(3), id(2)],
            "the other spaces' numbers close the gap"
        );
        bar.filter = "quiet".into();
        assert_eq!(listed(bar), vec!["quiet"], "a search finds it");
        bar.filter.clear();
        let saved = bar.serialized_state(cx).expect("saves");

        // Finishing on screen leaves it hidden; out of sight it comes back.
        bar.looked_at
            .insert(Looked::Agent(AgentKey::Thread(worker)));
        agents[1].status = AgentThreadStatus::Completed;
        bar.track_agents(&agents);
        bar.agents = agents.clone();
        assert!(bar.space_hidden(id(2)) && bar.is_hidden(&agents[1]));
        bar.looked_at.clear();
        agents[1].status = AgentThreadStatus::WaitingForConfirmation;
        assert!(bar.track_agents(&agents), "what is hidden changed: save");
        bar.agents = agents.clone();
        assert_eq!(listed(bar), vec!["worker"]);
        assert_eq!(bar.display_order(), vec![id(1), id(2), id(3)]);

        // Hidden while it waits, it stays hidden.
        bar.toggle_agent_hidden(AgentKey::Thread(worker), cx);
        assert!(!bar.track_agents(&agents));
        assert!(listed(bar).is_empty());
        saved
    });

    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |bar, window, cx| {
        bar.restore_serialized_state(&saved, window, cx)
    });
    cx.run_until_parked();
    restored.read_with(cx, |bar, _| {
        assert!(bar.space_hidden(id(2)) && !bar.space_hidden(id(1)));
        assert!(bar.hidden_agents == vec![AgentPin::Thread(quiet), AgentPin::Thread(worker)]);
    });
}

/// A minimized space shows only its line, in its place, across a restart. A
/// search, the Pinned chip and renaming something in it show what is in it.
#[gpui::test]
async fn test_minimized_spaces(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let thread_id = ThreadId::new();
    let saved = bar.update_in(cx, |bar, window, cx| {
        bar.sessions = vec![space(1, "a", &[]), space(2, "b", &[])];
        bar.agents = vec![agent(1, thread_id, "worker", "claude-work")];
        bar.toggle_minimized(id(1), cx);
        let session = bar.session(id(1)).unwrap().clone();
        assert!(bar.render_session_rows(&session, cx).is_empty());
        assert_eq!(bar.display_order(), vec![id(1), id(2)]);
        let saved = bar.serialized_state(cx).expect("saves");

        bar.filter = "worker".into();
        assert!(!bar.render_session_rows(&session, cx).is_empty());
        bar.filter.clear();
        bar.pinned_only = true;
        assert!(!bar.minimized(id(1)));
        bar.pinned_only = false;
        assert!(bar.minimized(id(1)));

        bar.start_rename(RenameTarget::Session(id(1)), window, cx);
        assert!(bar.minimized(id(1)), "its own line shows");
        bar.start_rename(
            RenameTarget::Thread(thread_id, "session-agent-menu"),
            window,
            cx,
        );
        assert!(!bar.minimized(id(1)));
        saved
    });

    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |bar, window, cx| {
        bar.restore_serialized_state(&saved, window, cx)
    });
    cx.run_until_parked();
    restored.update(cx, |bar, cx| {
        assert!(bar.minimized(id(1)) && !bar.minimized(id(2)));
        bar.toggle_space_hidden(id(2), cx);
        assert!(bar.minimized(id(2)), "hidden, it takes one line");
        bar.toggle_space_hidden(id(2), cx);
        assert!(!bar.minimized(id(2)));
    });
}

/// A click on the space the user is in minimizes or expands it; one that
/// goes there, also from another window, does not.
#[gpui::test]
async fn test_clicking_a_space(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let active = multi_workspace
        .read_with(cx, |mw, cx| mw.workspace().read(cx).database_id())
        .unwrap();
    bar.update_in(cx, |bar, window, cx| {
        bar.looked_at.clear();
        bar.click_space(active, window, cx);
        assert!(!bar.minimized(active), "came from another window");
        bar.looked_at.insert(Looked::Space(active));
        bar.click_space(active, window, cx);
        assert!(bar.minimized(active));
        bar.click_space(active, window, cx);
        assert!(!bar.minimized(active));

        bar.sessions.push(space(2, "b", &[]));
        bar.click_space(id(2), window, cx);
        assert!(!bar.minimized(id(2)), "goes to it");
    });
}

/// The agents list has the last used first, pinned ones before them; what an
/// agent does on its own changes nothing. The order survives a restart.
#[gpui::test]
async fn test_agents_list_by_use(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let ids = [ThreadId::new(), ThreadId::new(), ThreadId::new()];
    let titles = |bar: &SessionBar, cx: &App| {
        bar.agents_by_use(cx)
            .into_iter()
            .map(|(_, agent)| agent.title.to_string())
            .collect::<Vec<_>>()
    };
    let saved = bar.update(cx, |bar, cx| {
        bar.sessions = vec![space(1, "a", &[])];
        bar.agents = ["one", "two", "three"]
            .into_iter()
            .zip(ids)
            .map(|(title, id)| agent(1, id, title, "claude-work"))
            .collect();
        bar.track_agents(&bar.agents.clone());
        assert_eq!(titles(bar, cx), vec!["one", "two", "three"]);

        bar.note_used(AgentKey::Thread(ids[1]), cx);
        bar.note_used(AgentKey::Thread(ids[2]), cx);
        assert_eq!(titles(bar, cx), vec!["three", "two", "one"]);
        let in_space = bar
            .sorted_agents()
            .into_iter()
            .map(|(_, agent)| agent.title.to_string())
            .collect::<Vec<_>>();
        assert_eq!(in_space, vec!["one", "two", "three"], "spaces keep theirs");

        for status in [AgentThreadStatus::Running, AgentThreadStatus::Completed] {
            let mut agents = bar.agents.clone();
            agents[0].status = status;
            bar.track_agents(&agents);
            bar.agents = agents;
        }
        assert_eq!(titles(bar, cx), vec!["three", "two", "one"]);

        bar.toggle_agent_pin(AgentKey::Thread(ids[0]), cx);
        assert_eq!(titles(bar, cx), vec!["one", "three", "two"]);
        bar.serialized_state(cx).expect("saves")
    });

    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |bar, window, cx| {
        bar.restore_serialized_state(&saved, window, cx);
        assert!(bar.recent_agents == vec![AgentPin::Thread(ids[2]), AgentPin::Thread(ids[1])]);
    });
}

/// An agent's last active time is when it last worked, not when it was
/// opened, and is saved.
#[gpui::test]
async fn test_last_active(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    let thread_id = ThreadId::new();
    let saved = bar.update(cx, |bar, cx| {
        let mut agents = vec![agent(1, thread_id, "one", "claude-work")];
        bar.track_agents(&agents);
        bar.agents = agents.clone();
        bar.note_used(AgentKey::Thread(thread_id), cx);
        assert!(bar.last_active.is_empty(), "only opened");

        for status in [AgentThreadStatus::Running, AgentThreadStatus::Completed] {
            agents[0].status = status;
            let before = Utc::now();
            assert!(bar.track_agents(&agents), "save");
            assert!(!bar.track_agents(&agents), "nothing new");
            let [(pin, at)] = bar.last_active.as_slice() else {
                panic!("one entry");
            };
            assert!(*pin == AgentPin::Thread(thread_id) && *at >= before);
        }
        let saved = bar.serialized_state(cx).expect("saves");
        let restored = serde_json::from_str::<SerializedSessionBar>(&saved).unwrap();
        assert!(restored.last_active == bar.last_active);

        // The agent's own record counts only when it is later.
        let pin = AgentPin::Thread(thread_id);
        let (_, at) = bar.last_active[0].clone();
        assert!(!bar.note_active(pin.clone(), at - chrono::Duration::hours(1)));
        assert!(bar.note_active(pin.clone(), at + chrono::Duration::hours(1)));
        let latest = [(pin, at + chrono::Duration::hours(1))];
        assert!(bar.last_active == latest);
        saved
    });
    // A record read before the saved state is loaded stays, as it is later.
    bar.update_in(cx, |bar, window, cx| {
        let read = bar.last_active.clone();
        bar.restore_serialized_state(&saved, window, cx);
        assert!(bar.last_active == read);
    });
}

#[test]
fn test_time_ago() {
    let at = |day, hour, minute| {
        Utc.with_ymd_and_hms(2026, 12, day, hour, minute, 0)
            .unwrap()
    };
    let now = at(28, 12, 45);
    for (then, expected) in [
        (at(28, 12, 45), "just now (today 12:45)"),
        (at(28, 12, 44), "1 minute ago (today 12:44)"),
        (at(28, 10, 42), "2 hours ago (today 10:42)"),
        (at(27, 23, 5), "13 hours ago (yesterday 23:05)"),
        (at(26, 9, 0), "2 days ago (26 Dec 2026 09:00)"),
    ] {
        assert_eq!(time_ago(then, now), expected);
    }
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
/// conversation once it has one. The dock badge counts them, urgent while
/// one waits for input, added up over the windows.
#[gpui::test]
async fn test_agents_wanting_attention(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update(cx, |bar, cx| {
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
        assert_eq!(bar.badge(), (1, false));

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
        assert_eq!(bar.badge(), (3, true), "one waits for input");
        let other_window = EntityId::from(99u64);
        AppBadge::set(cx.entity_id(), Some(bar.badge()), cx);
        AppBadge::set(other_window, Some((2, false)), cx);
        assert_eq!(cx.global::<AppBadge>().shown, (5, true));
        AppBadge::set(cx.entity_id(), None, cx);
        assert_eq!(
            cx.global::<AppBadge>().shown,
            (2, false),
            "a closed window's count goes"
        );
        assert!(bar.space_attention(id(1)), "its space shows it");

        // A seen error counts no more, until there is a new one.
        bar.errors_seen.insert(AgentKey::Thread(failed));
        bar.track_agents(&agents);
        assert_eq!(wanting(bar), vec!["waiting", "worker"]);
        for status in [AgentThreadStatus::Running, AgentThreadStatus::Error] {
            agents[2].status = status;
            bar.track_agents(&agents);
        }
        assert_eq!(wanting(bar), vec!["failed", "waiting", "worker"]);

        // An agent that is gone no longer counts.
        agents.remove(0);
        bar.track_agents(&agents);
        bar.agents = agents;
        assert!(!bar.space_attention(id(1)));

        let terminal = EntityId::from(7u64);
        let lasting_id = uuid::Uuid::new_v4();
        bar.pinned_agents = vec![AgentPin::Terminal(id(1), lasting_id)];
        let cli = AgentEntry {
            key: AgentKey::Terminal(terminal),
            conversation: Some("conv-9".into()),
            lasting_id: Some(lasting_id),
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
/// remembered.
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
            Some(AgentPin::Thread(first)),
            window,
            cx,
        );
        assert_eq!(order(bar), vec!["third", "first", "second", "cli"]);
        assert!(!bar.agent_order.is_empty(), "remembered");

        bar.drop_agent(
            &dragged(AgentKey::Thread(second), 1),
            id(1),
            Some(AgentPin::Thread(third)),
            window,
            cx,
        );
        assert_eq!(order(bar), vec!["second", "third", "first", "cli"]);
        bar.drop_agent_on_space(&dragged(AgentKey::Thread(second), 1), id(1), window, cx);
        assert_eq!(
            order(bar),
            vec!["second", "third", "first", "cli"],
            "dropped on its own space's row: nothing changes"
        );
        bar.drop_agent(
            &dragged(AgentKey::Thread(third), 1),
            id(1),
            None,
            window,
            cx,
        );
        assert_eq!(
            order(bar),
            vec!["second", "first", "third", "cli"],
            "after the last row"
        );

        bar.drop_agent(
            &dragged(AgentKey::Terminal(terminal), 2),
            id(1),
            None,
            window,
            cx,
        );
        assert_eq!(
            order(bar),
            vec!["second", "first", "third", "cli"],
            "a terminal agent moves with its terminal, here not open"
        );
    });
}

/// Files dropped on a space are listed under it, each once and without
/// folders; they are saved, found by the search, open in their space, and
/// can be taken off.
#[gpui::test]
async fn test_files_dropped_on_a_space(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let work = workspace.read_with(cx, |workspace, _| workspace.database_id().unwrap());
    let file = PathBuf::from(path!("/work/a.txt"));
    let saved = bar.update(cx, |bar, cx| {
        bar.sessions.push(space(2, "blog", &[]));
        assert_eq!(
            files_only(vec![std::env::temp_dir(), file.clone()]),
            vec![file.clone()],
            "folders are left out"
        );
        bar.add_files(work, vec![file.clone()], cx);
        bar.add_files(work, vec![file.clone()], cx);
        assert_eq!(
            bar.session(work).unwrap().files,
            vec![file.clone()],
            "each once"
        );
        bar.add_files(id(2), vec![PathBuf::from(path!("/blog/post.md"))], cx);

        bar.filter = "a.txt".into();
        assert!(bar.shows_session(work), "a space found by its file");
        assert!(!bar.shows_session(id(2)));
        bar.filter.clear();
        bar.pinned_only = true;
        assert!(
            !bar.shows_file(work, &file),
            "the Pinned chip shows agents only"
        );
        bar.pinned_only = false;
        bar.serialized_state(cx).expect("saves")
    });

    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |bar, window, cx| {
        bar.restore_serialized_state(&saved, window, cx);
    });
    cx.run_until_parked();
    restored.update_in(cx, |bar, window, cx| {
        assert_eq!(
            bar.session(work).unwrap().files,
            vec![file.clone()],
            "saved"
        );
        bar.open_file(work, file.clone(), window, cx);
    });
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, cx| {
        let opened = workspace.active_item(cx).expect("the file opens");
        assert_eq!(opened.tab_content_text(0, cx), "a.txt");
    });
    restored.update(cx, |bar, cx| {
        bar.remove_file(work, &file, cx);
        assert!(bar.session(work).unwrap().files.is_empty());
    });
}

/// A listed file takes its place among its space's agent sessions: dragged
/// before one, or one dragged before it; files never placed come last.
#[gpui::test]
async fn test_files_between_agent_sessions(cx: &mut TestAppContext) {
    let (_, bar, _, cx) = setup(cx).await;
    bar.update_in(cx, |bar, window, cx| {
        bar.sessions = vec![space(1, "a", &[])];
        let (first, second) = (ThreadId::new(), ThreadId::new());
        bar.agents = vec![
            agent(1, first, "first", "claude-work"),
            agent(1, second, "second", "claude-work"),
        ];
        bar.agents_order = bar.agents.iter().map(|agent| agent.key).collect();
        let (notes, todo) = (PathBuf::from("/a/notes.md"), PathBuf::from("/a/todo.md"));
        bar.add_files(id(1), vec![notes.clone(), todo.clone()], cx);
        let rows = |bar: &SessionBar| {
            let session = bar.session(id(1)).unwrap();
            bar.space_rows(session)
                .into_iter()
                .map(|row| match row {
                    SpaceRow::Agent(index) => bar.agents[index].title.to_string(),
                    SpaceRow::File(index) => session.files[index]
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    SpaceRow::Terminal(index) => bar.terminals[index].title.to_string(),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(rows(bar), ["first", "second", "notes.md", "todo.md"]);

        bar.place_file(todo.clone(), id(1), Some(AgentPin::Thread(second)), cx);
        assert_eq!(
            rows(bar),
            ["first", "todo.md", "second", "notes.md"],
            "between agent sessions"
        );
        bar.place_file(notes.clone(), id(1), Some(AgentPin::Thread(first)), cx);
        assert_eq!(rows(bar), ["notes.md", "first", "todo.md", "second"]);

        let dragged = DraggedAgent {
            key: AgentKey::Thread(second),
            workspace_id: id(1),
            title: "".into(),
        };
        let before_notes = Some(AgentPin::File(id(1), notes.clone()));
        bar.drop_agent(&dragged, id(1), before_notes, window, cx);
        assert_eq!(
            rows(bar),
            ["second", "notes.md", "first", "todo.md"],
            "an agent session before a file"
        );

        bar.remove_file(id(1), &notes, cx);
        assert!(
            !bar.agent_order
                .contains(&AgentPin::File(id(1), notes.clone())),
            "its place goes with it"
        );
        assert_eq!(rows(bar), ["second", "first", "todo.md"]);
    });
}

/// A terminal with no shell, as a tab of the editor area, and its row.
fn terminal_in_editor(
    workspace: &Entity<Workspace>,
    title: &str,
    cx: &mut VisualTestContext,
) -> TerminalEntry {
    workspace.update_in(cx, |workspace, window, cx| {
        let project = workspace.project().clone();
        let terminal = cx.new(|cx| {
            terminal::TerminalBuilder::new_display_only(
                terminal::terminal_settings::CursorShape::Block,
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                project.read(cx).path_style(cx),
            )
            .subscribe(cx)
        });
        let view = cx.new(|cx| {
            TerminalView::new(
                terminal,
                workspace.weak_handle(),
                workspace.database_id(),
                project.downgrade(),
                window,
                cx,
            )
        });
        workspace.active_pane().update(cx, |pane, cx| {
            pane.add_item(Box::new(view.clone()), true, false, None, window, cx)
        });
        TerminalEntry {
            target: AgentTarget::Terminal(view.clone()),
            lasting_id: view.read(cx).lasting_id(),
            under: None,
            view,
            workspace: workspace.weak_handle(),
            workspace_id: workspace.database_id().unwrap(),
            title: title.to_string().into(),
            busy: false,
        }
    })
}

/// A terminal takes its place among its space's rows; dropped between two,
/// it becomes the agent panel's own entry there, its shell still running.
/// Its menu offers the moves from where it is.
#[gpui::test]
async fn test_terminals_among_rows_and_their_moves(cx: &mut TestAppContext) {
    let (multi_workspace, bar, fs, cx) = setup(cx).await;
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let work = workspace.read_with(cx, |workspace, _| workspace.database_id().unwrap());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let shell = terminal_in_editor(&workspace, "shell", cx);
    let (view, terminal) = (
        shell.view.clone(),
        shell.view.read_with(cx, |view, _| view.terminal().clone()),
    );
    let (first, second) = (ThreadId::new(), ThreadId::new());
    let rows = bar.update(cx, |bar, cx| {
        bar.sessions = vec![space(work.into(), "work", &[])];
        bar.agents = vec![
            agent(work.into(), first, "first", "claude-work"),
            agent(work.into(), second, "second", "claude-work"),
        ];
        bar.agents_order = bar.agents.iter().map(|agent| agent.key).collect();
        bar.terminals = vec![shell];
        let session = bar.session(work).unwrap();
        let rows = bar.space_rows(session);
        assert_eq!(
            bar.terminal_moves(work, &view, cx)
                .into_iter()
                .map(|(label, _)| label.to_string())
                .collect::<Vec<_>>(),
            ["Move to Agent Panel", "first", "second"],
            "from the editor: to the panel or under a session"
        );
        rows
    });
    assert_eq!(
        rows,
        [
            SpaceRow::Agent(0),
            SpaceRow::Agent(1),
            SpaceRow::Terminal(0)
        ],
        "never placed, last"
    );

    bar.update_in(cx, |bar, window, cx| {
        let before = Some(AgentPin::Thread(second));
        bar.drop_terminal(view.clone(), work, TerminalDrop::Place(before), window, cx)
    });
    cx.run_until_parked();
    bar.update(cx, |bar, cx| {
        let session = bar.session(work).unwrap();
        assert_eq!(
            bar.space_rows(session),
            [
                SpaceRow::Agent(0),
                SpaceRow::Terminal(0),
                SpaceRow::Agent(1)
            ],
            "where it was dropped"
        );
        assert_eq!(
            bar.terminal_moves(work, &view, cx)
                .into_iter()
                .map(|(label, _)| label.to_string())
                .collect::<Vec<_>>(),
            ["first", "second", "Move to Editor"],
            "from the panel: under a session or to the editor"
        );
    });
    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.terminal_place(&view, cx), TerminalPlace::Panel);
    });

    // Its place is saved, by its lasting ID, and comes back.
    let saved = bar.update(cx, |bar, cx| bar.serialized_state(cx).unwrap());
    let restored =
        cx.update(|window, cx| cx.new(|cx| SessionBar::new(multi_workspace.clone(), window, cx)));
    restored.update_in(cx, |restored, window, cx| {
        restored.restore_serialized_state(&saved, window, cx);
        assert!(
            restored
                .agent_order
                .contains(&AgentPin::Terminal(work, view.read(cx).lasting_id()))
        );
    });

    // A terminal under an agent session goes right below it.
    let docked = terminal_in_editor(&workspace, "docked", cx);
    bar.update(cx, |bar, _| {
        bar.terminals.push(TerminalEntry {
            under: Some(first),
            ..docked
        });
        let session = bar.session(work).unwrap();
        assert_eq!(
            bar.space_rows(session),
            [
                SpaceRow::Agent(0),
                SpaceRow::Terminal(1),
                SpaceRow::Terminal(0),
                SpaceRow::Agent(1),
            ],
        );
    });
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<TerminalView>(cx)
            .all(|item| item != view)
    }));

    // Dropped on an agent session (its row, or its tab from the editor area),
    // it goes under it; on the space, it is the panel's own again, last. Not
    // into a space that isn't open.
    let place = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| panel.terminal_place(&view, cx))
    };
    bar.update_in(cx, |bar, window, cx| {
        bar.drop_terminal(view.clone(), work, TerminalDrop::Under(first), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(place(cx), TerminalPlace::Under(first));
    bar.update_in(cx, |bar, window, cx| {
        bar.drop_terminal(view.clone(), id(99), TerminalDrop::Place(None), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        place(cx),
        TerminalPlace::Under(first),
        "not into a space that isn't open"
    );
    bar.update_in(cx, |bar, window, cx| {
        bar.drop_terminal(view.clone(), work, TerminalDrop::Place(None), window, cx)
    });
    cx.run_until_parked();
    assert_eq!(place(cx), TerminalPlace::Panel);
    bar.read_with(cx, |bar, cx| {
        let pin = AgentPin::Terminal(work, view.read(cx).lasting_id());
        assert!(bar.agent_order.last() == Some(&pin), "last in its space");
    });

    // Its row dragged into the editor area: taken from the panel, a tab there.
    let dragged = bar.read_with(cx, |bar, _| SessionBar::terminal_drag(&bar.terminals[0]));
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        pane.handle_panel_item_drop(&dragged, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(place(cx), TerminalPlace::Elsewhere);
    assert!(
        pane.read_with(cx, |pane, _| pane.index_for_item(&view).is_some()),
        "in the editor area"
    );
    view.read_with(cx, |view, _| assert_eq!(view.terminal(), &terminal));

    // Dropped on another space: taken from this one, the other's panel's own,
    // that space's from then on (its links open there, it is saved there).
    let project = Project::test(fs, [path!("/work").as_ref()], cx).await;
    let other = multi_workspace.update_in(cx, |mw, window, cx| {
        mw.test_add_workspace(project, window, cx)
    });
    other.update(cx, |workspace, _| workspace.set_random_database_id());
    let other_id = other.read_with(cx, |workspace, _| workspace.database_id().unwrap());
    let other_panel = other.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    bar.update_in(cx, |bar, window, cx| {
        bar.sessions.push(space(other_id.into(), "other", &[]));
        bar.drop_terminal(
            view.clone(),
            other_id,
            TerminalDrop::Place(None),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    assert!(
        pane.read_with(cx, |pane, _| pane.index_for_item(&view).is_none()),
        "out of the first space"
    );
    other_panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.terminal_place(&view, cx), TerminalPlace::Panel)
    });
    view.read_with(cx, |view, _| {
        assert_eq!(view.workspace(), &other.downgrade());
        assert_eq!(view.terminal(), &terminal, "the same terminal");
    });
}

/// "Start Fresh" asks first, then the row stays with its name but without its
/// conversation, also once another session is shown.
#[gpui::test]
async fn test_start_agent_fresh(cx: &mut TestAppContext) {
    use acp_thread::StubAgentConnection;
    use agent_ui::test_support::{active_thread_id, open_thread_with_connection, send_message};

    let (multi_workspace, bar, fs, cx) = setup(cx).await;
    cx.update(|_, cx| <dyn fs::Fs>::set_global(fs, cx));
    let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let deleted = Arc::default();
    let connection = StubAgentConnection::new().with_deleted_sessions(Arc::clone(&deleted));
    open_thread_with_connection(&panel, connection, cx);
    send_message(&panel, cx);
    let thread_id = active_thread_id(&panel, cx);
    cx.update(|_, cx| {
        ThreadMetadataStore::global(cx).update(cx, |store, cx| {
            store.set_title_override(thread_id, "scratch".into(), cx)
        })
    });
    let row = |cx: &mut VisualTestContext| {
        bar.update(cx, |bar, cx| {
            bar.refresh(cx);
            bar.agent(AgentKey::Thread(thread_id))
                .map(|agent| (agent.title.to_string(), agent.conversation.is_some()))
        })
    };
    assert_eq!(row(cx), Some(("scratch".into(), true)));

    for (answer, has_conversation) in [("Cancel", true), ("Delete and Start Fresh", false)] {
        bar.update_in(cx, |bar, window, cx| {
            bar.start_agent_fresh(thread_id, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(10));
        cx.run_until_parked();
        assert_eq!(row(cx), Some(("scratch".into(), has_conversation)));
        assert_eq!(deleted.lock().is_empty(), has_conversation);
    }

    open_thread_with_connection(&panel, StubAgentConnection::new(), cx);
    send_message(&panel, cx);
    assert_eq!(row(cx), Some(("scratch".into(), false)), "still listed");
}

/// Moved to another space, an agent session is let go in its own: its agent
/// closes the conversation only then, and Codex opens it nowhere else before.
#[gpui::test]
async fn test_moved_agent_session_is_let_go(cx: &mut TestAppContext) {
    use acp_thread::StubAgentConnection;
    use agent_ui::test_support::{active_thread_id, open_thread_with_connection, send_message};

    let (multi_workspace, bar, fs, cx) = setup(cx).await;
    cx.update(|_, cx| <dyn fs::Fs>::set_global(fs.clone(), cx));
    let first = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    let project = Project::test(fs, [path!("/work").as_ref()], cx).await;
    let second = multi_workspace.update_in(cx, |mw, window, cx| {
        mw.test_add_workspace(project, window, cx)
    });
    second.update(cx, |workspace, _| workspace.set_random_database_id());
    cx.run_until_parked();
    for workspace in [&second, &first] {
        multi_workspace.update_in(cx, |mw, window, cx| {
            mw.activate(workspace.clone(), None, window, cx)
        });
        workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
            workspace.add_panel(panel, window, cx);
            workspace.focus_panel::<AgentPanel>(window, cx);
        });
        cx.run_until_parked();
    }
    let panel = first.read_with(cx, |workspace, cx| {
        workspace.panel::<AgentPanel>(cx).expect("a panel")
    });
    let connection = StubAgentConnection::new();
    let open = |cx: &mut VisualTestContext| {
        connection.set_next_prompt_updates(vec![
            agent_client_protocol::v1::schema::SessionUpdate::AgentMessageChunk(
                agent_client_protocol::v1::schema::ContentChunk::new("ok".into()),
            ),
        ]);
        open_thread_with_connection(&panel, connection.clone(), cx);
        send_message(&panel, cx);
        let thread = panel.read_with(cx, |panel, cx| {
            panel.active_agent_thread(cx).expect("a thread").downgrade()
        });
        (active_thread_id(&panel, cx), thread)
    };
    let threads = [open(cx), open(cx)];
    // The answer shows bit by bit.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(10));
    cx.run_until_parked();

    let second_id = second
        .read_with(cx, |workspace, _| workspace.database_id())
        .expect("saved");
    // The second one moves while its own space isn't drawn.
    for (thread_id, thread) in threads {
        bar.update_in(cx, |bar, window, cx| {
            bar.refresh(cx);
            bar.move_agent_to_space(AgentKey::Thread(thread_id), second_id, window, cx);
        });
        cx.run_until_parked();
        multi_workspace.read_with(cx, |mw, _| assert!(mw.workspace() == &second));
        thread.assert_released();
    }
}

/// "Delete" asks first, then the row and the conversation are gone, with its pin.
#[gpui::test]
async fn test_delete_agent(cx: &mut TestAppContext) {
    use acp_thread::StubAgentConnection;
    use agent_ui::test_support::{active_thread_id, open_thread_with_connection, send_message};

    let (multi_workspace, bar, fs, cx) = setup(cx).await;
    cx.update(|_, cx| <dyn fs::Fs>::set_global(fs, cx));
    let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let deleted = Arc::default();
    let connection = StubAgentConnection::new().with_deleted_sessions(Arc::clone(&deleted));
    open_thread_with_connection(&panel, connection, cx);
    send_message(&panel, cx);
    let thread_id = active_thread_id(&panel, cx);
    bar.update(cx, |bar, cx| {
        bar.refresh(cx);
        bar.toggle_agent_pin(AgentKey::Thread(thread_id), cx);
    });

    for (answer, gone) in [("Cancel", false), ("Delete Forever", true)] {
        bar.update_in(cx, |bar, window, cx| {
            bar.delete_agent(thread_id, window, cx)
        });
        cx.run_until_parked();
        cx.simulate_prompt_answer(answer);
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(10));
        cx.run_until_parked();
        bar.update(cx, |bar, cx| {
            bar.refresh(cx);
            assert_eq!(bar.agent(AgentKey::Thread(thread_id)).is_none(), gone);
            assert_eq!(bar.pinned_agents.is_empty(), gone);
        });
        assert_eq!(deleted.lock().len(), usize::from(gone));
    }
}

/// A file row opens the file in its space's agent panel.
#[gpui::test]
async fn test_file_rows_open_in_the_agent_panel(cx: &mut TestAppContext) {
    let (multi_workspace, bar, _, cx) = setup(cx).await;
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let work = workspace.read_with(cx, |workspace, _| workspace.database_id().unwrap());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = cx.new(|cx| AgentPanel::test_new(workspace, window, cx));
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    let file = PathBuf::from(path!("/work/a.txt"));
    bar.update_in(cx, |bar, window, cx| {
        bar.add_files(work, vec![file.clone()], cx);
        bar.open_file_in_panel(work, file.clone(), window, cx);
    });
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.shown_file(), Some(file.as_path()));
    });
    assert!(
        workspace.read_with(cx, |workspace, cx| workspace.active_item(cx).is_none()),
        "not in the editor area"
    );
}

/// Files dragged from the project panel or a tab come in full, without
/// folders.
#[gpui::test]
async fn test_dragged_files_come_in_full(cx: &mut TestAppContext) {
    let (_, bar, fs, cx) = setup(cx).await;
    fs.as_fake()
        .insert_tree(path!("/work/src"), json!({ "main.rs": "" }))
        .await;
    cx.run_until_parked();
    bar.read_with(cx, |bar, cx| {
        let paths = bar.dragged_files(
            |project, cx| {
                let worktree_id = project.worktrees(cx).next().unwrap().read(cx).id();
                ["a.txt", "src", "src/main.rs"]
                    .into_iter()
                    .map(|path| ProjectPath {
                        worktree_id,
                        path: util::rel_path::rel_path(path).into(),
                    })
                    .collect()
            },
            cx,
        );
        assert_eq!(
            paths,
            [
                PathBuf::from(path!("/work/a.txt")),
                PathBuf::from(path!("/work/src/main.rs"))
            ]
        );
    });
}
