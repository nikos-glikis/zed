# Release checklist

Date: 2026-12-18

Run this before using a new build daily, and after every rebase onto a newer Zed. It has two parts: the automated tests, and then what only a person at the screen can check. The changes are described in `2026-12-15-changes-from-stock-zed.md`.

The compiler catches renamed and removed Zed APIs. It does not catch changed behavior, which is what the tests below and this list are for.

## 1. Automated tests

Run them with one command (about 10 minutes the first time, while it builds):

```
cargo test -p sidebar -p workspace -p terminal -p db -p agent_ui -p worktree -p editor -p acp_thread -p agent_servers -p agent_settings -- session_bar::tests fork_tests resume_tests busy_tests backup::tests account_tests agent_order::tests test_spaces_on_the_same_folders test_saving_a_workspace_marks test_single_file_worktree_sees test_go_to_hunk_continues test_restore_replayed_images test_known_agent_logo test_max_idle_retained_threads test_symbol_name test_agent_code_span_resolver test_definition_line test_shell_quote
```

Every test should pass. Zed's own suites are larger and slower. Run the affected crate's full suite once after a rebase, for example `cargo test -p sidebar`. One stock test fails by design: `test_workspace_assignment` (workspace persistence) expects saving a workspace to delete another on the same folders, which the fork no longer does, so that spaces can share folders.

| Area | Tests | Where |
|---|---|---|
| Spaces in the bar: only the space you switch to is added; two spaces on one folder get unique names ("work 2"); numbering order with labels; saved state comes back after a restart (terminal pins dropped); closing a space. Labels: add, remove, delete, reorder, drag between labels, old single groups become labels; label and Pinned chips. Filtering: hidden profiles, the search's own profiles, a space shown through a matching agent. Search: words across a row and its space, each search option, History fallback ("Other threads": matching, not open, newest first). Agents list order: pinned, space, dragged; dragging agent sessions within a space (a terminal agent can't change space). The "New" wizard: steps, choices, the likeliest highlighted, Esc back. Needs-you order for `ctrl-alt-u` and the space's dot; a terminal agent's pin moving to its conversation. What F2 renames; Move Up/Down within a label | `session_bar::tests` (18) | `crates/sidebar/src/session_bar_tests.rs` |
| Opening a folder keeps the space and its tabs; a new space on the same folder; back/forward between files and agent sessions, between two agent sessions, skipping closed ones; dropping a terminal from the agent panel onto a pane; the hidden editor area comes back with a file and is kept per space | `fork_tests` (7) | `crates/workspace/src/fork_tests.rs` |
| Resuming CLI agents: Codex timestamps, `codex resume <id>`, a new Codex finds its conversation, a resumed one takes the newest; Claude only once its transcript exists; OpenCode from arguments or its database | `resume_tests` (6) | `crates/terminal/src/pty_info.rs` |
| A terminal is busy while a command runs and idle after it, with a real bash | `busy_tests` (1) | `crates/terminal/src/terminal.rs` |
| Backups: what is kept (last 10, one a day for a week, other folders untouched), a consistent copy of an open database, restore instructions, newest first | `backup::tests` (4) | `crates/db/src/backup.rs` |
| Agent login shown on hover: Claude from `CLAUDE_CONFIG_DIR`, none for an API key login; Codex from its ID token; `~/` in a folder variable | `account_tests` (3) | `crates/agent_ui/src/agent_connection_store.rs` |
| A file opened from outside the project keeps reloading after being replaced more than once | `test_single_file_worktree_sees_…` (1) | `crates/worktree/tests/integration/worktree_tests.rs` |
| Spaces on the same folders are all saved; saving a workspace marks its session as the one to restore (the safer restore) | `test_spaces_on_the_same_folders…`, `test_saving_a_workspace_marks…` (2) | `crates/workspace/src/persistence.rs` |
| Agent order in the pickers: moved, dragged, unmoved after, a missing agent keeps its place | `agent_order::tests` (1) | `crates/agent_ui/src/agent_order.rs` |
| F7 past the last change opens the next changed file: path order, deleted and unchanged skipped, untracked last, wraps; back the other way | `test_go_to_hunk_continues_…` (1) | `crates/editor/src/editor_tests.rs` |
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
- Esc from a space's agent picker.
- The hidden editor area kept per space.
- The session-to-restore mark.
- F7 skipping deleted files.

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
- [ ] Labels: add two to a space, change a color, switch between the by-label and all-spaces views, filter by chips, Pinned chip.
- [ ] Space tooltip: folders with git branches, what runs in it.

### Agents and terminals in the bar
- [ ] Agent panel threads and CLI agents (`codex`, `claude`, `opencode`) in terminals are listed under their space, with logo and profile. Hover shows the login (email, plan).
- [ ] Status colors: working spinner; red while waiting for input; blue when it finished while you looked elsewhere, cleared after about a second of looking. `ctrl-alt-u` jumps to the next one.
- [ ] OS notification when a CLI agent finishes while you are not looking; clicking it jumps there.
- [ ] Plain terminals: orange while a command runs, grey after. Run `sleep 3` and a few `seq 1 30000`: each ends grey.
- [ ] Search box: words across names, folders and conversation IDs; "Other threads" from History; the gear options.
- [ ] Drag an agent session to another space: it moves, the conversation is kept.
- [ ] Pin an agent: it goes first; closing it asks.
- [ ] No empty "New Agent Thread" rows from spaces loading in the background.

### Agent panel
- [ ] Terminals under an agent session: `` ctrl-alt-` `` shows them, they survive a restart, and `exit` closes them.
- [ ] Drag a terminal's title from the agent panel into the editor area, a split edge, and the terminal dock. The same shell moves, with its output and running program.
- [ ] Space menu → New Center Terminal opens a full-size tab; New Agent Terminal opens in the panel.
- [ ] Wide bottom dock (`ctrl-alt-shift-j`): the session's terminals move into it and back, and nothing restarts.
- [ ] Tool call groups fold and unfold. "N commands running" shows for background commands.
- [ ] Links in agent messages: a bare file name, `file:line`, a class or function name (with a language server running), a full path outside the project. A PDF or other binary opens in the system app.
- [ ] Copy on select shows "Copied". Ctrl+scroll resizes only the area under the mouse.
- [ ] Fork and rename a thread (`/fork`, `/rename`). The rename shows in `codex resume` / `claude --resume` too.
- [ ] `/status` in a Claude thread shows the account.

### Workspace
- [ ] Back/forward (mouse buttons, `ctrl-alt--`): file → agent session → back to the file → forward to the agent. Agent A → B → back to A. Works with focus in the panel. A closed session is skipped.
- [ ] Open a file from outside the project. Let an agent (or `cp new file && mv`) replace it twice: the tab shows the new text both times.
- [ ] F7 past the last change opens the next changed file (git panel order); in the diff view, the next file's diff.
- [ ] Hide the editor area (status bar button or the hide key); opening a file brings it back; kept per space.
- [ ] Focus outline on the focused pane, panel or bar.
- [ ] A closed terminal dock stays closed after a restart.

### Before switching daily use to the new build
- [ ] Release build: `cargo build --release -p zed`, then `strip target/release/zed`. Restart Zed only after the build finishes.
