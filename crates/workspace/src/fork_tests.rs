use std::{cell::Cell, path::PathBuf, rc::Rc};

use super::*;
use crate::item::test::{TestItem, TestProjectItem};
use fs::FakeFs;
use gpui::{TestAppContext, VisualTestContext};
use project::DisableAiSettings;
use serde_json::json;
use settings::SettingsStore;
use util::path;

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings_store = SettingsStore::test(cx);
        cx.set_global(settings_store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DisableAiSettings::register(cx);
    });
}

/// A place in a panel (like an agent session) that counts how often back or
/// forward brought it back, and can be made to have gone away.
fn panel_place(id: &str, restored: Rc<Cell<usize>>, gone: Rc<Cell<bool>>) -> PanelPlace {
    PanelPlace {
        id: SharedString::from(id.to_string()),
        restore: Rc::new(move |_, _, _| {
            if gone.get() {
                return false;
            }
            restored.set(restored.get() + 1);
            true
        }),
    }
}

fn test_item(id: u64, name: &str, cx: &mut VisualTestContext) -> Entity<TestItem> {
    cx.new(|cx| TestItem::new(cx).with_project_items(&[TestProjectItem::new(id, name, cx)]))
}

async fn workspace_with_two_files(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<TestItem>,
    Entity<TestItem>,
    &mut VisualTestContext,
) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
    let file_a = test_item(1, "a.txt", cx);
    let file_b = test_item(2, "b.txt", cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(file_a.clone()), None, true, window, cx);
        workspace.add_item_to_active_pane(Box::new(file_b.clone()), None, true, window, cx);
    });
    (workspace, file_a, file_b, cx)
}

fn active_item_id(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<EntityId> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .map(|item| item.item_id())
    })
}

async fn go(mode: NavigationMode, workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    workspace
        .update_in(cx, |workspace, window, cx| {
            let pane = workspace.active_pane().downgrade();
            workspace.navigate_history(pane, mode, window, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
}

/// From a file to an agent session and back: back returns to the file,
/// forward to the agent session again.
#[gpui::test]
async fn test_back_and_forward_between_a_file_and_a_panel(cx: &mut TestAppContext) {
    let (workspace, _file_a, file_b, cx) = workspace_with_two_files(cx).await;
    let restored = Rc::new(Cell::new(0));
    let agent = panel_place("agent-1", restored.clone(), Rc::default());

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.enter_panel_place(agent, window, cx)
    });

    go(NavigationMode::GoingBack, &workspace, cx).await;
    assert_eq!(active_item_id(&workspace, cx), Some(file_b.entity_id()));
    assert_eq!(restored.get(), 0, "back from the agent goes to the file");

    go(NavigationMode::GoingForward, &workspace, cx).await;
    assert_eq!(restored.get(), 1, "forward brings the agent back");

    go(NavigationMode::GoingBack, &workspace, cx).await;
    assert_eq!(active_item_id(&workspace, cx), Some(file_b.entity_id()));
    assert_eq!(restored.get(), 1);
}

/// Switching between two agent sessions is a step: back returns to the first.
#[gpui::test]
async fn test_back_between_two_panel_places(cx: &mut TestAppContext) {
    let (workspace, _file_a, _file_b, cx) = workspace_with_two_files(cx).await;
    let first_restored = Rc::new(Cell::new(0));
    let second_restored = Rc::new(Cell::new(0));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.enter_panel_place(
            panel_place("agent-1", first_restored.clone(), Rc::default()),
            window,
            cx,
        );
        workspace.enter_panel_place(
            panel_place("agent-2", second_restored.clone(), Rc::default()),
            window,
            cx,
        );
    });

    go(NavigationMode::GoingBack, &workspace, cx).await;
    assert_eq!(first_restored.get(), 1, "back goes to the first agent");
    go(NavigationMode::GoingForward, &workspace, cx).await;
    assert_eq!(second_restored.get(), 1, "forward to the second again");
}

/// A panel place that has gone away (its session closed) is skipped.
#[gpui::test]
async fn test_back_skips_a_panel_place_that_is_gone(cx: &mut TestAppContext) {
    let (workspace, _file_a, file_b, cx) = workspace_with_two_files(cx).await;
    let restored = Rc::new(Cell::new(0));
    let gone = Rc::new(Cell::new(false));
    let second_restored = Rc::new(Cell::new(0));
    let first = panel_place("agent-1", restored.clone(), gone.clone());
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.enter_panel_place(first, window, cx);
        workspace.enter_panel_place(
            panel_place("agent-2", second_restored.clone(), Rc::default()),
            window,
            cx,
        );
    });
    gone.set(true);

    go(NavigationMode::GoingBack, &workspace, cx).await;
    assert_eq!(restored.get(), 0);
    assert_eq!(
        active_item_id(&workspace, cx),
        Some(file_b.entity_id()),
        "the closed agent is skipped and back lands on the file"
    );
    go(NavigationMode::GoingForward, &workspace, cx).await;
    assert_eq!(
        second_restored.get(),
        1,
        "forward returns to the agent left"
    );
}

/// An item dragged out of a panel (a terminal from the agent panel) is
/// taken from there and added to the pane it is dropped on.
#[gpui::test]
async fn test_dropping_a_panel_item_on_a_pane_moves_it_there(cx: &mut TestAppContext) {
    let (workspace, _file_a, _file_b, cx) = workspace_with_two_files(cx).await;
    let dragged = test_item(3, "terminal", cx);
    let taken = Rc::new(Cell::new(0));
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        let taken = taken.clone();
        pane.handle_panel_item_drop(
            &DraggedPanelItem {
                item: Box::new(dragged.clone()),
                take: Rc::new(move |_, _| taken.set(taken.get() + 1)),
            },
            window,
            cx,
        );
    });
    cx.run_until_parked();

    assert_eq!(taken.get(), 1, "the panel gives it up once");
    assert_eq!(active_item_id(&workspace, cx), Some(dragged.entity_id()));
    pane.read_with(cx, |pane, _| assert_eq!(pane.items_len(), 3));
}

/// Dropped on the pane it is already in, it shows there, without being
/// taken; split off a pane it is the only item of, nothing changes, as for a
/// tab: taking it out would close the pane, and lose it.
#[gpui::test]
async fn test_a_panel_item_dropped_on_its_own_pane_stays(cx: &mut TestAppContext) {
    let (workspace, file_a, _file_b, cx) = workspace_with_two_files(cx).await;
    let dragged = test_item(3, "terminal", cx);
    let taken = Rc::new(Cell::new(0));
    let drop_on =
        |pane: &Entity<Pane>, split: Option<SplitDirection>, cx: &mut VisualTestContext| {
            let taken = taken.clone();
            let dragged = DraggedPanelItem {
                item: Box::new(dragged.clone()),
                take: Rc::new(move |_, _| taken.set(taken.get() + 1)),
            };
            pane.update_in(cx, |pane, window, cx| {
                pane.drag_split_direction = split;
                pane.handle_panel_item_drop(&dragged, window, cx)
            });
            cx.run_until_parked();
        };
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    pane.update_in(cx, |pane, window, cx| {
        pane.add_item(Box::new(dragged.clone()), true, true, None, window, cx);
        pane.activate_item(0, true, true, window, cx);
    });
    assert_eq!(active_item_id(&workspace, cx), Some(file_a.entity_id()));
    drop_on(&pane, None, cx);
    assert_eq!(taken.get(), 0);
    assert_eq!(active_item_id(&workspace, cx), Some(dragged.entity_id()));

    let alone = workspace.update_in(cx, |workspace, window, cx| {
        let alone = workspace.split_pane(pane.clone(), SplitDirection::Right, window, cx);
        let item = pane.update(cx, |pane, cx| {
            pane.remove_item(dragged.item_id(), false, false, window, cx);
            Box::new(dragged.clone())
        });
        alone.update(cx, |alone, cx| {
            alone.add_item(item, true, true, None, window, cx)
        });
        alone
    });
    drop_on(&alone, Some(SplitDirection::Right), cx);
    assert_eq!(taken.get(), 0);
    alone.read_with(cx, |alone, _| assert_eq!(alone.items_len(), 1));
}

async fn multi_workspace_on(
    folder: &str,
    cx: &mut TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Arc<AppState>) {
    init_test(cx);
    let app_state = cx.update(AppState::test);
    let fs = app_state.fs.as_fake();
    fs.insert_tree(path!("/project_a"), json!({ "a.txt": "" }))
        .await;
    fs.insert_tree(path!("/project_b"), json!({ "b.txt": "" }))
        .await;
    let project = Project::test(app_state.fs.clone(), [folder.as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.run_until_parked();
    (window, app_state)
}

fn root_paths(workspace: &Entity<Workspace>, cx: &TestAppContext) -> Vec<PathBuf> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .root_paths(cx)
            .iter()
            .map(|path| path.to_path_buf())
            .collect()
    })
}

/// Opening a folder changes the active space's folder; it does not switch to
/// or create another space, and the space keeps its open items.
#[gpui::test]
async fn test_opening_a_folder_keeps_the_space(cx: &mut TestAppContext) {
    let (window, _) = multi_workspace_on(path!("/project_a"), cx).await;
    let space = window
        .read_with(cx, |mw, _| mw.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let item = test_item(1, "notes", cx);
    space.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
    });

    let opened = window
        .update(cx, |mw, window, cx| {
            mw.open_project(
                vec![PathBuf::from(path!("/project_b"))],
                OpenMode::Activate,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    assert_eq!(opened, space, "the same space");
    assert_eq!(
        root_paths(&space, cx),
        vec![PathBuf::from(path!("/project_b"))]
    );
    window
        .read_with(cx, |mw, _| assert_eq!(mw.workspaces().count(), 1))
        .unwrap();
    assert_eq!(
        active_item_id(&space, cx),
        Some(item.entity_id()),
        "its open items stay"
    );
}

/// The folder a space had stays in the recent projects when it moves to another.
#[gpui::test]
async fn test_recent_projects_keep_the_folder_a_space_left(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let (window, app_state) = multi_workspace_on(path!("/project_a"), cx).await;
    window
        .update(cx, |mw, window, cx| {
            mw.open_project(
                vec![PathBuf::from(path!("/project_b"))],
                OpenMode::Activate,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    let recent = cx
        .update(|cx| WorkspaceDb::global(cx))
        .recent_project_workspaces(app_state.fs.as_ref())
        .await
        .unwrap();
    assert!(
        recent
            .iter()
            .any(|recent| recent.paths.paths() == [PathBuf::from(path!("/project_a"))]),
        "{recent:?}"
    );
}

/// A new space can use the same folder as another: two spaces, each its own.
#[gpui::test]
async fn test_two_spaces_on_the_same_folder(cx: &mut TestAppContext) {
    let (window, _) = multi_workspace_on(path!("/project_a"), cx).await;
    let first = window
        .read_with(cx, |mw, _| mw.workspace().clone())
        .unwrap();
    let second = window
        .update(cx, |mw, window, cx| mw.new_session(None, window, cx))
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();

    assert_ne!(first, second);
    assert_eq!(root_paths(&first, cx), root_paths(&second, cx));
    window
        .read_with(cx, |mw, _| {
            assert_eq!(mw.workspaces().count(), 2);
            assert_eq!(mw.workspace(), &second, "the new space is active");
        })
        .unwrap();
}

/// The editor area hides with its key and comes back when a file opens.
/// Hidden is kept per space: the same space loaded again starts hidden,
/// another does not.
#[gpui::test]
async fn test_hidden_editor_area_is_kept_per_space(cx: &mut TestAppContext) {
    init_test(cx);
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (workspace, cx) =
        cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let space = WorkspaceId::from_i64(77);
    workspace.update(cx, |workspace, _| workspace.set_database_id(space));

    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_editor_area(&ToggleEditorArea, window, cx)
    });
    assert!(workspace.read_with(cx, |workspace, _| workspace.is_editor_area_hidden()));
    cx.run_until_parked();

    let app_state = workspace.read_with(cx, |workspace, _| workspace.app_state().clone());
    let load = |id: i64, cx: &mut VisualTestContext| {
        let (project, app_state) = (project.clone(), app_state.clone());
        workspace.update_in(cx, |_, window, cx| {
            cx.new(|cx| {
                Workspace::new(
                    Some(WorkspaceId::from_i64(id)),
                    project,
                    app_state,
                    window,
                    cx,
                )
            })
        })
    };
    let same = load(77, cx);
    assert!(same.read_with(cx, |workspace, _| workspace.is_editor_area_hidden()));
    let other = load(78, cx);
    assert!(!other.read_with(cx, |workspace, _| workspace.is_editor_area_hidden()));

    let item = test_item(1, "a.txt", cx);
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
    });
    assert!(
        !workspace.read_with(cx, |workspace, _| workspace.is_editor_area_hidden()),
        "opening a file shows it"
    );
    cx.run_until_parked();
    let reloaded = load(77, cx);
    assert!(
        !reloaded.read_with(cx, |workspace, _| workspace.is_editor_area_hidden()),
        "shown is saved too"
    );
}
