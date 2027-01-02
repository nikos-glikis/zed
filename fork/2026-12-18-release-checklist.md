# Release checklist

Date: 2026-12-18, updated 2026-12-25

Run this before using a new build daily, and after every rebase onto a newer Zed. It has two parts: the automated tests, and then what only a person at the screen can check. The changes are described in `2026-12-15-changes-from-stock-zed.md`.

The compiler catches renamed and removed Zed APIs. It does not catch changed behavior, which is what the tests below and this list are for.

## 1. Automated tests

Run them with one command (about 10 minutes the first time, while it builds):

```
cargo test -p project -p tab_switcher -p recent_projects -p sidebar -p zed -p workspace -p terminal -p terminal_view -p db -p agent_ui -p worktree -p editor -p acp_thread -p agent_servers -p agent_settings -- session_bar::tests last_used_models test_files_changed_while test_restored_draft_keeps_the_agent fork_tests resume_tests busy_tests backup::tests account_tests agent_order::tests test_spaces_on_the_same_folders test_saving_a_workspace_marks test_single_file_worktree_sees test_go_to_hunk_continues test_restore_replayed_images test_known_agent_logo test_max_idle_retained_threads test_symbol_name test_agent_code_span_resolver test_definition_line test_shell_quote start_fresh test_start_agent_fresh codex_session_erase test_files_dropped_while_loading test_terminal_moves_keep_the_terminal test_files_open_in_the_panel test_panel_files_save_on_close test_lasting_id_survives_a_restart test_left_draft_with_text_survives_a_restart test_other_agent_sessions_open_when_first_shown test_editor_zoom_with_scroll_wheel a_dock_gets_the_count_and_urgency the_question_shows_once test_entries_share_a_registry_agent steered test_sending_while_following test_recent_projects test_thread_folders_are_added projects_open_in_the_window is_open_folder test_resize_keys_leave_full_screen test_files_outside_the_project_share test_untrusted_repository test_tab_count test_restored_tab test_followed_agent test_only_drafts_follow test_notification_uses_renamed test_restored_thread_keeps test_restored_draft_drops
```

Every test should pass. Zed's own suites are larger and slower. Run the affected crate's full suite once after a rebase, for example `cargo test -p sidebar`. Stock tests that fail by design: `test_open_project_closes_empty_workspace_but_not_non_empty_ones` (opening a folder keeps the space and its tabs, so there is nothing to ask), and `test_workspace_assignment` (workspace persistence), which expects saving a workspace to delete another on the same folders, which the fork no longer does, so that spaces can share folders. These also fail for reasons of the fork's own (checked 2027-01-02, the same on v1.32 and v1.34). Opening a folder moves the space to it, where stock Zed adds a second project to the window: `test_multi_workspace_session_restore`, `test_quit_preserves_focused_workspace_for_restore`, `test_restored_project_groups_survive_workspace_key_change`, `test_startup_folder_request_takes_its_project_out_of_a_restored_sidebar`. A space is found by its ID, not by its folder: `test_startup_finishes_a_window_restored_through_a_link_when_the_wait_ends`. An agent session without a project keeps the folder it was started in: `test_threads_without_project_association_are_archived_by_default`. Closing a terminal leaves a new empty draft: `test_terminal_close_event_keeps_linked_worktree_workspace_with_live_editor_draft`. The focus outline around the focused bar has square corners: `test_window_frame_corners_follow_content`.

| Area | Tests | Where |
|---|---|---|
| Spaces in the bar: only the space you switch to is added; two spaces on one folder get unique names ("work 2"); numbering order with labels; saved state comes back after a restart (terminal pins dropped); closing a space. Labels: add, remove, delete, reorder, drag between labels, old single groups become labels; label and Pinned chips. Filtering: hidden profiles, the search's own profiles, a space shown through a matching agent. Search: words across a row and its space, each search option, History fallback ("Other threads": matching, not open, newest first). Agents list order: pinned, last used (2026-12-28); order in spaces: pinned, dragged; dragging agent sessions within a space (a terminal agent can't change space). The "New" wizard: steps, choices, the likeliest highlighted, Esc back. Needs-you order for `ctrl-alt-u` and the space's dot; a terminal agent's pin moving to its conversation. Hidden agent sessions and spaces: what the lists and search show, numbering, coming back when they need you, saved (2026-12-27). Minimized spaces: what shows them open, clicks, saved; Delete asks, then the row, pin and conversation go (2026-12-27). What F2 renames; Move Up/Down within a label. Files in a space: each once, no folders, saved, found by the search, opened in its space, removed; placed between agent sessions and agent sessions between files; files dragged from the project panel or a tab come in full, without folders; a file row opens in the agent panel, not the editor. Terminals among a space's rows; one dropped between rows becomes the agent panel's own entry there, the same terminal; the moves its menu offers from where it is; a terminal's place saved by its lasting ID and back after a restore; a terminal under an agent session listed right below it | `session_bar::tests` (23) | `crates/sidebar/src/session_bar_tests.rs` |
| Opening a folder keeps the space and its tabs; a new space on the same folder; back/forward between files and agent sessions, between two agent sessions, skipping closed ones; dropping a terminal from the agent panel onto a pane, and onto the pane it is already in (it stays); the hidden editor area comes back with a file and is kept per space | `fork_tests` (7) | `crates/workspace/src/fork_tests.rs` |
| Resuming CLI agents: Codex timestamps, `codex resume <id>`, a new Codex finds its conversation, a resumed one takes the newest; Claude only once its transcript exists; OpenCode from arguments or its database | `resume_tests` (6) | `crates/terminal/src/pty_info.rs` |
| A terminal is busy while a command runs and idle after it, with a real bash | `busy_tests` (1) | `crates/terminal/src/terminal.rs` |
| Backups: what is kept (last 10, one a day for a week, other folders untouched), a consistent copy of an open database, restore instructions, newest first | `backup::tests` (4) | `crates/db/src/backup.rs` |
| Agent login shown on hover: Claude from `CLAUDE_CONFIG_DIR`, none for an API key login; Codex from its ID token; `~/` in a folder variable | `account_tests` (3) | `crates/agent_ui/src/agent_connection_store.rs` |
| A file opened from outside the project keeps reloading after being replaced more than once | `test_single_file_worktree_sees_…` (1) | `crates/worktree/tests/integration/worktree_tests.rs` |
| Spaces on the same folders are all saved; saving a workspace marks its session as the one to restore (the safer restore) | `test_spaces_on_the_same_folders…`, `test_saving_a_workspace_marks…` (2) | `crates/workspace/src/persistence.rs` |
| A file dropped on an agent session that is still loading lands in its message once it loads | `test_files_dropped_while_loading…` (1) | `crates/agent_ui/src/conversation_view.rs` |
| Messages while the agent works: read at its next step and not before, sent again on interrupt or when the agent finished first, never twice otherwise; "when finished" waits | `steered` (3) | `crates/agent_ui/src/conversation_view.rs` |
| Sending a message while following the agent keeps the cursor in the message box | `test_sending_while_following_keeps_focus` (1) | `crates/agent_ui/src/conversation_view.rs` |
| A question the agent's reply already asks, or a field titled with it, shows once in the input card | `the_question_shows_once` (1) | `crates/agent_ui/src/conversation_view/elicitation.rs` |
| The dock badge: what a dock gets on D-Bus (app, count, urgent); needs `dbus-daemon` installed. The bar's count (agents that need you, urgent while one waits for input), added up over windows, is in `test_agents_wanting_attention` | `a_dock_gets_the_count_and_urgency` (1) | `vendor/gpui/crates/gpui_platform_linux/src/linux/launcher_entry.rs` |
| Several settings entries run one registry agent, each with its own name and environment, and all get its new version | `test_entries_share_a_registry_agent` (1) | `crates/project/src/agent_server_store.rs` |
| Ctrl+wheel zoom is saved as the setting once the wheel stops | `test_editor_zoom_with_scroll_wheel` (1) | `crates/zed/src/zed.rs` |
| After a restart only the shown agent session connects; the others stay listed and saved, and connect when first shown; closed, they go | `test_other_agent_sessions_open_when_first_shown` (1) | `crates/agent_ui/src/agent_panel.rs` |
| A draft with text the user left for something else is open again after a restart, with its text; an empty one is not kept | `test_left_draft_with_text_survives_a_restart` (1) | `crates/agent_ui/src/agent_panel.rs` |
| Start Fresh: asks first, Cancel changes nothing; the session keeps its name, agent and folders with an empty conversation, stays listed when left and after a restart; the old conversation is deleted, or stays in History when the agent can't delete | `test_start_agent_fresh` (1), `test_start_fresh_…` (2) | `crates/sidebar/src/session_bar_tests.rs`, `crates/agent_ui/src/agent_panel.rs` |
| Stock tests that check what the fork does (2027-01-02): only empty agent sessions follow the space's folders; a renamed session shows its new name even when the agent can't be told; after a restart a session keeps an agent that was removed, and an unsent draft moves to one that is installed | `test_only_drafts_follow_the_folders…`, `test_notification_uses_renamed_title…`, `test_restored_thread_keeps…`, `test_restored_draft_drops…` (4) | `crates/agent_ui/src/agent_panel.rs`, `crates/agent_ui/src/conversation_view.rs` |
| A Codex session is archived, then deleted with the adapter's own command and environment; a refusal is reported | `codex_session_erase_runs_the_adapter` (1) | `crates/agent_servers/src/acp/v1.rs` |
| A terminal saved and restored keeps its lasting ID; the one saved under its old item goes | `test_lasting_id_survives_a_restart` (1) | `crates/terminal_view/src/terminal_view.rs` |
| Terminal moves (under an agent session, the panel's own entry, the editor area, another space, which it then belongs to) keep the same terminal and its lasting ID, which a docked terminal saves and the panel uses as its own ID; toggle zoom makes the terminals under a session large and back, and showing the session again makes them small. A file in the agent panel: shown, the same editor when opened again, saved, closed; autosaved after the delay; closing the window asks about it with autosave off (Cancel keeps the window), saves it with autosave on | `test_terminal_moves_keep_the_terminal`, `test_files_open_in_the_panel`, `test_panel_files_save_on_close…` (3) | `crates/agent_ui/src/agent_panel.rs` |
| Agent order in the pickers: moved, dragged, unmoved after, a missing agent keeps its place | `agent_order::tests` (1) | `crates/agent_ui/src/agent_order.rs` |
| F7 past the last change opens the next changed file: path order, deleted and unchanged skipped, untracked last, wraps; back the other way | `test_go_to_hunk_continues_…` (1) | `crates/editor/src/editor_tests.rs` |
| Files from outside the project share a language server per git repository, and one when in none; the server gets the whole repository, unless it isn't trusted; restarting it from one file reconnects the others; it outlives the file that started it | `test_files_outside_the_project_share_…`, `test_untrusted_repository_…` (2) | `crates/project/tests/integration/lsp_store.rs` |
| A restored tab starts its language server when first shown; the tab of a missing file comes back only with unsaved text | `test_restored_tab_…` (2) | `crates/editor/src/items.rs` |
| Following the agent reuses one tab; the user's own tabs, the ones they edit and unsaved ones stay | `test_followed_agent_reuses_one_tab` (1) | `crates/editor/src/items.rs` |
| The number of tabs shows when they don't fit; clicking it lists them below it | `test_tab_count_lists_the_tabs` (1) | `crates/tab_switcher/src/tab_switcher_tests.rs` |
| After a restart, the header shows the agent of the session in view, also with an unsent new thread of another agent (2027-01-02) | `test_restored_draft_keeps_the_agent_of_the_thread_in_view` |
| Files that changed while a command ran show on its line; one written by the edit right after it does not (2027-01-02) | `test_files_changed_while_a_command_runs` |
| A model list with more than 30 models starts with the last 10 you picked, with the "Recent" heading in view (2027-01-02) | `last_used_models_are_listed_first` |
| Earlier tests: images after reopening a Codex thread, agent logos, idle threads setting, links to symbols, files and paths in agent messages, shell quoting of resume commands | 9 tests | `acp_thread`, `agent_servers`, `agent_settings`, `agent_ui/conversation_view.rs`, `terminal` |

Test the tests: each of the following was checked to fail when the fix or behavior it covers was turned off.
- Opening a folder keeps the space.
- Background workspaces stay out of the bar.
- Old groups become labels.
- Back and forward through panels.
- The parent-folder watch for single files.
- History fallback leaving out threads already open.
- Label chips.
- Pinned agents first.
- Finished agents wanting attention.
- The dock badge's urgent mark.
- A panel item dropped on its own pane staying there.
- Esc from a space's agent picker.
- The hidden editor area kept per space.
- The session-to-restore mark.
- F7 skipping deleted files.
- Files in a space listed once, found by the search, and placed between agent sessions; folders from the project panel left out; files dropped on a loading agent session waiting for it.
- File rows opening in the agent panel; terminals among a space's rows; toggle zoom making docked terminals large; a moved terminal taken out of where it was; a terminal moved to another space still pointing at the first; a panel's unsaved files left out of closing; no autosave after the delay; a restored terminal without its lasting ID; a terminal moved into the panel with a new ID; docked terminals not below their agent session; left drafts not saved.

The busy-terminal test passes even without the re-check fix (`check_again`): the race it fixes is too narrow to reproduce in a test. Check that one by hand (below).

## 2. Manual checks

Use a copy of your data for the first run of a new build: `zed --user-data-dir <copy>`. Close Zed before copying `~/.local/share/zed`. If a check fails, the backups in `~/.local/share/zed/backups/` restore the state from before the start; see `RESTORE.txt` in one.

### Start and restore
- [ ] Every space comes back with its name, labels, order, open files and terminals, not only the last one. Background spaces load a few seconds after the window shows.
- [ ] Terminals that ran a CLI agent have the resume command typed in, not run. Enter resumes the same conversation.
- [ ] A backup folder for this start exists in `~/.local/share/zed/backups/`.
- [ ] *Help → Check for Updates* says to rebuild from the branch; nothing is downloaded.

### Spaces and labels
- [ ] `+` / `ctrl-alt-n` wizard: new space (folder, name, label), new agent session, new terminal; Esc goes back a step.
- [ ] Open a folder (Open Recent or the title bar): the current space changes folder, keeps its tabs, terminals and agents.
- [ ] `ctrl-alt-1…9` jump to spaces in the numbered order.
- [ ] Rename with F2 and inline, reorder by drag, close a space (asks when it has pinned agents).
- [ ] Labels: add two to a space, change a color, switch between the by-label and all-spaces views, filter by chips, Pinned chip; dots on spaces in the all-spaces view match the chips, names in the by-label view.
- [ ] Space tooltip: folders with git branches, what runs in it.
- [ ] Hide an agent session and a space (right-click): "N hidden" and "N hidden spaces" lines, unfolding, Unhide; search finds them; still hidden after a restart; a hidden agent session that finishes while another is on screen comes back (2026-12-27).
- [ ] The agents list: the one you open goes first, one that finishes on its own doesn't; its "N hidden" line; same order after a restart (2026-12-28).
- [ ] With two Codex sessions in a space, move one to another space: it opens there within seconds, without "Open in another Codex", and both answer (2026-12-29).
- [ ] Look at a session with an error: it leaves the dock badge's count, its icon stays red (2026-12-29).
- [ ] Open and close a single command, one of several commands, a read and an edit: the clicked line stays the same and in place, also at the end of a long chat; ↗ goes to the file; a command that failed shows its exit code in the box (2026-12-28).
- [ ] Scroll a chat up: the ↓ button shows; click it while the agent writes: at the end, following, and the button is gone (2026-12-28).
- [ ] Open a command with a long output: a box of about 20 lines at its end; the wheel scrolls it, then the chat; the corner button shows all and back. Also one over 1,000 lines, and a long file read (from its start) (2026-12-28).
- [ ] Hover an agent session: "Working now" while it works, then "Last active …"; opening another one doesn't give it a time; still there after a restart (2026-12-28).
- [ ] Minimize and expand a space with its arrow and from its menu; the count; a working and a finished agent show on its line; still minimized after a restart (2026-12-27).
- [ ] Click another space (goes there), click it again (minimizes), and again (expands) (2026-12-27).
- [ ] Delete… with Claude, Codex and OpenCode: Enter cancels; Delete Forever removes the conversation from disk; deleting a fork leaves the original, and the other way round (2026-12-27).

### Agents and terminals in the bar
- [ ] Agent panel threads and CLI agents (`codex`, `claude`, `opencode`) in terminals are listed under their space, with logo and profile. Hover shows the login (email, plan).
- [ ] Status colors: working spinner; red while waiting for input; blue when it finished while you looked elsewhere, cleared after about a second of looking. `ctrl-alt-u` jumps to the next one.
- [ ] With dock badges on (Ubuntu Dock: `gsettings set org.gnome.shell.extensions.dash-to-dock show-icons-emblems true`; KDE and Plank show them already), Zed's icon shows how many agents need you, and wiggles while one waits for input.
- [ ] OS notification when a CLI agent finishes while you are not looking; clicking it jumps there.
- [ ] Plain terminals: orange while a command runs, grey after. Run `sleep 3` and a few `seq 1 30000`: each ends grey.
- [ ] Search box: words across names, folders and conversation IDs; "Other threads" from History; the gear options.
- [ ] Drag an agent session to another space: it moves, the conversation is kept.
- [ ] Pin an agent: it goes first; closing it asks.
- [ ] No empty "New Agent Thread" rows from spaces loading in the background.
- [ ] Files in a space: drop a file on a space from the project panel, a tab and the file manager (a folder does nothing); click it, it opens in that space; × removes it; it is back after a restart. Right-click it: Copy Path, Open in Default App and Reveal in File Manager work.
- [ ] Drag a listed file to where two rows meet: a line shows (no tint), it goes there. The same for an agent session between files. The order is back after a restart.
- [ ] Click a listed file: it shows in the agent panel, row outlined, title with a dot while edited; `ctrl-s` saves; clicking the agent session brings it back. Right-click → Open in Editor opens it in the editor area. With `autosave` off: × on an edited file asks to save, unless the file is also open in the editor area (the edits stay there); quitting asks about it too. With `after_delay`: it saves a moment after typing stops.
- [ ] Terminal row menu: Move to Agent Panel, Move Under ▸ a session, Move to Editor, Show Large. Drag a terminal row onto an agent session and between rows. Each time the same shell, with its output (run `seq 1 5` first).
- [ ] Put terminals of each kind (editor, bottom dock, the panel's own, under an agent session) between rows, restart: each is where it was. A terminal under an agent session is listed right below it, indented.
- [ ] Right-click a terminal's tab (editor area, terminal dock, under a session): the moves are there (Move to Agent Panel, Move Under ▸, Move to Editor, Show Large). The agent panel's `⋯` offers them for the terminal filling it.
- [ ] Drag a terminal tab from the editor area onto an agent session: it goes under it; onto the space: the panel's own, last. Drag a terminal row into the editor area: it moves there.
- [ ] Drag a terminal row, or an agent running in a terminal, onto another space: it moves there, still running; clicking a file path in it opens the file in that space.
- [ ] Ctrl+wheel over an editor, a terminal, an agent session and the bar: the size changes, `settings.json` gets it about a second later, and it stays after a restart. Ctrl+0 in an editor removes `buffer_font_size`; View → Reset All Zoom removes all of them.
- [ ] Codex asking a question with choices: the question shows in its reply, and the card shows only the choices.
- [ ] F11 (or your toggle-zoom key) in a terminal under an agent session: it fills the panel; again, small. Clicking the agent session in the bar shows the conversation.
- [ ] Drop a file from the project panel, and a listed one, on an agent panel session (the row is tinted) (an `@` mention appears, also on one not loaded yet), on a CLI agent and on a plain terminal (the path is typed in).

### Agent panel
- [ ] Terminals under an agent session: `` ctrl-alt-` `` shows them, they survive a restart, and `exit` closes them.
- [ ] Drag a terminal's title from the agent panel into the editor area, a split edge, and the terminal dock. The same shell moves, with its output and running program.
- [ ] Space menu → New Center Terminal opens a full-size tab; New Agent Terminal opens in the panel.
- [ ] Wide bottom dock (`ctrl-alt-shift-j`): the session's terminals move into it and back, and nothing restarts.
- [ ] Have an agent write a sentence, then run `sleep 5` five times, one by one: the sentence moves up once and then stays put. The line shows the running command, and clicking it opens it (2026-12-26).
- [ ] Have Claude, Codex and OpenCode each run a command, edit a file and run another command: the edit stays in the chat as its own line, with the file name and the lines added and removed; two edits in a row to one file share a line (2026-12-27).
- [ ] Have Codex change a file with a Python script: the command's line ends with "· changed <file>". Click "changed <file>" and choose the file: it opens. A click elsewhere on the line opens the commands, with nothing over them (2026-12-27).
- [ ] Ask an agent for a folder's full path, right-click it → Use as This Space's Folder: the space's folder changes and the agent stays open (2026-12-27).
- [ ] Tool call groups fold and unfold. "N commands running" shows for background commands.
- [ ] A background command and a subagent together show "1 command, 1 subagent running". Clicking opens both cards, and the subagent leaves the count when it ends (2026-12-24).
- [ ] Kill Zed while a background command runs, then start it again: the command doesn't show as running (2026-12-24).
- [ ] Up in an empty message box shows the last message, again the one before, and down goes back to the draft. With the "/" list open, the arrows move in the list (2026-12-24).
- [ ] Links in agent messages: a bare file name, `file:line`, a class or function name (with a language server running), a full path outside the project. A PDF or other binary opens in the system app.
- [ ] Copy on select shows "Copied". Ctrl+scroll resizes only the area under the mouse.
- [ ] Fork and rename a thread (`/fork`, `/rename`). The rename shows in `codex resume` / `claude --resume` too.
- [ ] Right-click an agent session → Copy Session ID, in Codex, Claude and OpenCode: the ID opens the same conversation in the agent's CLI (2026-12-26).
- [ ] Right-click a throwaway agent session → Start Fresh…: it is empty, with the same name and place, and answers a new message. The old conversation is gone from `codex resume` / `claude --resume` and from History. Try it once per agent.
- [ ] `/status` in a Claude thread shows the account.
- [ ] In a Codex session, "Standard" or "Fast" is always visible under the message box; `ctrl-alt-.` switches it (2026-12-26).
- [ ] In a Claude session, the model list and its button show "<model> (default)" instead of "Default (recommended)" (2026-12-26).
- [ ] In an OpenCode session, pick another model: the list then starts with "Recent", with that model and the one before. It is still so after a restart (2027-01-02).

### Workspace
- [ ] Change a space's folder: the title bar's project menu still lists the old one, at the top of Recent Projects. Folders of other spaces are listed without an `×`.
- [ ] With the cursor in the agent panel, `ctrl-alt--` makes it narrower, `ctrl-alt-=` wider, and the mouse back button goes back. The same keys in an editor and a terminal tab. With an editor, a terminal or the agent panel full screen, the first press only leaves full screen.
- [ ] Back/forward (mouse buttons): file → agent session → back to the file → forward to the agent. Agent A → B → back to A. The mouse buttons work with focus in the panel. A closed session is skipped.
- [ ] In a repository with a changed submodule: it has a branch icon in the Git panel; a click and Enter both show the submodule's own changes, without an error; `← <repository>` goes back, from Changes and from History.
- [ ] The submodule's row shows its branch and the number of commits and changed files, "back" for an older commit, and follows a commit or a branch change made in a terminal. Hovering lists the commits (2026-12-24).
- [ ] Editing a file in a submodule without changes makes the submodule appear in the outer repository within a few seconds, and undoing the edit removes it (2026-12-29).
- [ ] OpenCode: `/` lists its skills under its commands, `@` and part of a name finds one. Send one with a question about it: it knows the text. After a restart the message shows the skill's name, not its text (2026-12-31).
- [ ] Open more tabs than fit: their number shows left of the `+`, also in a pane without focus; click it: the list opens below it, with file names in full, also for files in deep folders; type a name, Enter goes there.
- [ ] Follow an agent (crosshair) through several files: one italic tab changes. Type in it: it stays, and the next file gets a new one.
- [ ] Open three files of one language from another repository: one server process for them, and go to definition works between them.
- [ ] Restart with many tabs open: language servers start only for the shown ones; click another tab, its server starts. Delete a file with an open tab, restart: the tab is gone.
- [ ] Open a file from outside the project. Let an agent (or `cp new file && mv`) replace it twice: the tab shows the new text both times.
- [ ] F7 past the last change opens the next changed file (git panel order); in the diff view, the next file's diff.
- [ ] Hide the editor area (status bar button or the hide key); opening a file brings it back; kept per space.
- [ ] Focus outline on the focused pane, panel or bar.
- [ ] A closed terminal dock stays closed after a restart.

### Before switching daily use to the new build
- [ ] Release build: `cargo build --release -p zed`, then `strip target/release/zed`. Restart Zed only after the build finishes.
