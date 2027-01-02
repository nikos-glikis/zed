# Sessions in Zed (herdr inside Zed): requirements

Date: 2026-12-13 (revised the same day, after discussion and first use of the dev build)
Branch: `session-bar`, based on the stable release `v1.34.0` (`26894dd000`, 2026-12-23; merged 2027-01-02, before that v1.32.0). Since v1.33, Zed takes gpui from its own repository; the fork keeps a copy with its changes in `vendor/gpui` (see `[patch]` in `Cargo.toml`). When moving to a newer Zed, replace it with the gpui revision that Zed uses and apply the changes again: `git log -- vendor/gpui` shows the unchanged copy and what followed. It must stay on stable releases, not upstream `main`.

## Goal

Herdr inside Zed.

- **Herdr workflow.** The user keeps a set of agent sessions open, like tabs, runs CLI agents in terminals (for example `codex-work`, `claude-personal`), and sees the diffs of their work in Zed.
- **Stock Zed.** Everything (agent threads, terminals, open files) belongs to a project, meaning a folder. Switching folder switches all of it.
- **Wanted.** The **session** is the main thing.
  - The user manages which sessions are open.
  - Each session keeps everything exactly as the user left it: folder, project panel, open files, terminals, agents, layout.
  - **No magic.** Nothing opens, closes or moves by itself.

## Requirements

1. **The session is the primary unit.**
   - Sessions have nothing to do with folders.
   - A session has a name and an identity of its own.
   - Several sessions may use the same folder at the same time.
2. **A session remembers everything as the user left it:**
   - the folder being browsed, and the project panel state in it;
   - open files and tabs, and the layout;
   - terminals, including the ones running CLI agents;
   - native Zed agent threads.
3. **A session bar replaces the threads sidebar.**
   - It shows only the sessions the user has open: a short, user-managed list.
   - It has no project grouping and no "No threads yet" rows.
4. **The user manages the list:** new, close, rename, reorder, group.
5. **Groups are in the first version.** Sessions can be put into named groups.
6. **Switching session from the bar switches the whole environment** to that session's state.
7. **Browsing another folder stays in the same session.** Only that session's folder changes. Its terminals, agents and tabs stay.
8. **Close session.** Stops its agents, like ctrl+c, closes its terminals, and removes it from the bar. Native agent threads stay in History.
9. **Agents are not restricted or changed.**
   - An agent may work on several directories at the same time.
   - The session's folder is editor state only. It does not affect where or how an agent works.
10. **Native Zed agents can be started inside a session** too, next to terminal agents.
11. **Restart.** Sessions, groups and each session's state survive a restart of Zed.
    - Restore what can be restored: folder, project panel, tabs, terminals (in their folders) and open agents.
    - Every open agent panel thread comes back, not only the active one (the panel saves the others as `open_threads`). Empty drafts are not kept. Each thread reopens with the agent in its own record, never the panel's selected agent. A conversation whose folder no longer exists shows "Folder not found" with a Recreate Folder button instead of the agent's raw error.
    - A thread reopens in the folders of its own record, never folders saved in the panel's state. A thread that has a conversation keeps its conversation id even while it shows no entries (still loading, or nothing replayed); before, it was saved as an empty draft and came back blank. (added 2026-12-13)
    - Claude finds a conversation only in the folder it filed it under (`~/.claude*/projects/<encoded folder>/<id>.jsonl`, the folder `claude --resume` lists it in), which can differ from the folder it reports for it (its first message's). Opening a Claude thread uses the filed folder and corrects the record. Codex and OpenCode keep one folder per conversation and need nothing. (added 2026-12-13)
    - Every session in the bar is loaded at startup, not only the active one (upstream loads only a window's active workspace and the rest on demand), so all sessions' terminals and agents come back.
    - Running processes cannot survive a restart. A terminal agent should be reopened if possible, for example by re-running the command it was started with, or its resume command.
    - Each terminal remembers its own agent conversation and comes back with exactly that one offered (typed at the prompt, not run), with the same profile. Never "the last one in the folder".
    - This holds however Zed was closed: quit, window closed, or killed.
12. **Notifications, herdr style.**
    - Each session in the bar shows its status: working, finished, or waiting for input or approval.
    - The finished and waiting badges stay until the user looks at that agent: the window focused and the agent on screen for about a second (2026-12-17).
    - Terminal agents signal "done" by ringing the terminal bell, which Zed already turns into a notification.
    - Zed's existing desktop popup (`notify_when_agent_waiting`) and sound (`play_sound_when_agent_done`) remain available.
13. **Diffs of agent edits stay visible in Zed.**
    - Native agents: Zed's inline review and follow mode.
    - Terminal agents: Zed's Git panel / project diff, and live-reloading files.
14. **Every way of changing folder keeps the session.**
    - This includes Open, Open Recent and the project menu in the title bar.
    - None of them may open or switch to another session.
15. **Drag and drop in the bar.** Sessions can be dragged to reorder them, and into and out of groups.
16. **Agents are tracked like herdr does.**
    - Any terminal of a session (center tab, terminal dock or agent panel) running `codex`, `claude` or `opencode` is an agent. It does not matter how it was started; typing a launcher such as `codex-work` or `opencode-personal` in a terminal counts.
    - A session can have several agents, and each is tracked on its own.
    - An "Agents" list at the bottom of the bar shows every agent of every open session:
      - session name and terminal or thread title;
      - the launcher (`codex-work`, `claude-personal`, …);
      - a status: working, finished and not yet seen, needs input or error, or idle.
    - Clicking an agent switches to its session and focuses that agent.
    - "Finished" is noticed without the agent ringing the bell: the agent stops writing output while still running.
    - The list keeps a stable order: by session, then by when the agent first appeared. It never reorders by itself.
    - When an agent finishes and the user is not looking at it, an OS notification is shown, like herdr. Clicking the notification jumps to that agent.
17. **Opening a past thread asks where.**
    - Picking a thread from History asks which session to open it in: one of the open sessions, or a new session.
    - A new session is named after the thread and opened on the thread's folders.
    - Importing threads (History's Import button) stays available.
18. **Git worktrees.**
    - Switching to a worktree, or creating one, from the title bar's worktree menu changes the current session's folder, like Open. No new session opens.
    - Workspaces that agents open in the background, such as the worktree of an agent-started thread, do not become sessions by themselves. Their agents still show in the Agents list, labelled with their folder. Switching to such a workspace makes it a session.
    - Opening an archived thread from History first re-creates the git worktree that was archived with it, as the old threads sidebar did.
19. **F2 renames** the session or group, like elsewhere in Zed.
20. **History search finds a thread by its agent conversation ID** (the ID in `codex resume <id>`) and by its profile. Each History row shows its profile (`claude-personal`, `codex-work`, …).
21. **It is clear what is active.**
    - The active session is marked in the bar, and session names stand out as headings over their agents.
    - The agent last focused is highlighted.
    - Whatever has keyboard focus (a pane or a dock) is outlined, like herdr's blue line.
22. **Native agent threads are exited, like CLI agents.**
    - The agent panel stays a dock panel. Hiding it never stops a thread.
    - Threads stay open until exited; Zed no longer unloads idle ones in the background (`max_idle_retained_threads` defaults to 1000 in this fork).
    - × exits a thread: in the panel's toolbar (`agent: exit thread`) and on its row in the bar. It stops the thread and closes it. It is not archived and stays in History.
    - Exiting shows the most recent other open thread. With none left (empty new-thread drafts do not count), the panel closes.
    - An agent server (`codex-acp`, `claude-agent-acp`, …) no open thread uses is stopped. It starts again when a thread needs it.
    - Threads still loading, or that failed to, are listed in the bar (failed ones as errors) and have the toolbar ×.
23. **One copy of a conversation (added 2026-12-13).** Two agent processes on one conversation behave differently per agent, as tested:
    - Codex refuses a second writer (`<CODEX_HOME>/thread-writer-locks/<id>.lock`, released about a minute after the client closes; at once for one Zed started, since 2026-12-29).
    - Claude Code accepts both: the copies drift apart, and on resume only the newest branch of the transcript survives, so turns are lost.
    - OpenCode keeps one conversation in its database; other copies' views go stale.
    - So: picking a thread in History that is already open in a loaded session (as a panel thread, or an agent CLI in a terminal, matched by conversation ID) shows it there instead of opening a second copy.
    - The placement picker warns when an agent outside Zed has the conversation open: Claude Code from `~/.claude*/sessions/<pid>.json` (live by `procStart`), Codex from a lock file held by a process outside Zed. Zed's own processes are its descendants.
    - A Codex thread refused because another Codex works on it says so, and opens by itself once the lock is gone.

## Ideas (not yet agreed)

- **Cycling key:** `ctrl-tab` to cycle through sessions. Jumping to a session by number is done, with `ctrl-alt-1..9`, because `alt-1..9` is already taken on Linux.
- **"Open in Terminal" for History threads (proposed, waiting for an answer).**
  - Zed's History already contains the CLI conversations. Zed's external agents (`codex-work`, `claude-personal`, …) list their profile's saved conversations, and Zed imports them as archived threads.
    - Codex lists interactive conversations, including ones run in a terminal (`"source":"vscode"`), but not `codex exec` runs or sub-agents.
    - Claude Code lists every saved conversation, `claude -p` runs included.
    - Checked on 2026-12-13: all recent interactive Codex conversations were in Zed's database, and none of the non-interactive runs.
  - Opening such a thread puts it in Zed's agent panel. While the same conversation is open in a CLI, Codex refuses and Claude Code lets the copies drift apart (requirement 23).
  - Proposal: when asking which session, also offer to open the thread in that session's terminal, running `<launcher> resume <id>` (Codex) or `<launcher> --resume <id>` (Claude Code).
- **Archive of closed sessions (asked, waiting for an answer).** Closing a session is permanent today.
- **Follow mode for terminal agents.** While a terminal session is active, jump to files changed on disk with the changes highlighted. Only folders open in Zed can be watched. Per-session toggle.

## Design

- **A session is a Zed workspace.** Zed already keeps and restores per workspace: project folders, project panel, panes and tabs, terminal panel, agent panel, dock layout. Switching between workspaces in a window is already instant, because Zed keeps them alive (`MultiWorkspace`).
- **The core change is identity.** Stock Zed identifies a workspace by its folder set:
  - in memory: `MultiWorkspace::workspace_for_paths` / `find_or_create_workspace` in `crates/workspace/src/multi_workspace.rs`;
  - in its database: a unique index on paths in `crates/workspace/src/persistence.rs`.

  Sessions need an identity of their own, so that two sessions can share a folder and a session can change folder. The database will no longer be readable by stock Zed in the same way. The user accepted this.
- **Changing folder = replacing the session workspace's folder** (simplest for now). Adding more folders is already possible with Zed's built-in "Add Folder to Project".
- The pin approach (showing another workspace's things through an overlay) was rejected, because sessions on the same folder would share tabs and terminals. That is "magic".

## Explicitly rejected

- **Two separate windows**, one for the agent and one for browsing.
- **A Zed extension.** Extensions cannot change the editor UI.
- **An earlier "pin thread to all projects" patch.** Kept out of this fork.

## Assumptions (not yet confirmed)

- The session list is per window, not shared across all Zed windows.
- Groups are collapsible headers. Ungrouped sessions are listed at the top.

## Development notes

- **Release channel.** `stable`, as in the `v1.32.0` tag, so builds use the same data folder as stock Zed (`~/.local/share/zed` on Linux). Back it up before trying the fork on real data; the fork also backs it up at each start.
- **Dev build.** `cargo build -p zed`, giving `target/debug/zed`. Test it with a scratch `--user-data-dir`.
- **Release build.** `cargo build --release -p zed --config 'profile.release.debug=false' --config 'profile.release.strip=true'`, then `strip target/release/zed` (the option alone left it unstripped). About 15 to 20 minutes. Use `nice` and `-j` to keep the desktop usable.
- Debug builds show an orange DEV badge in the title bar and use the window ID `dev.zed.Zed-Dev`, so a desktop entry for them can have its own dock icon (`StartupWMClass=dev.zed.Zed-Dev`).
- **Relevant code.**
  - Stock threads sidebar: `crates/sidebar/src/sidebar.rs`
  - Workspaces in a window: `crates/workspace/src/multi_workspace.rs`
  - Workspace persistence: `crates/workspace/src/persistence.rs`
  - Agent panel: `crates/agent_ui/src/agent_panel.rs`
  - History view: `crates/agent_ui/src/threads_archive_view.rs`
  - Terminal threads: `crates/agent_ui/src/terminal_thread_metadata_store.rs`

## Implementation status (2026-12-13)

Built on branch `session-bar` (based on `v1.32.0`).

### What was built

- **Session identity.** A session is a Zed workspace identified by its database ID.
  - `WorkspaceIdentity` (`Paths` / `Id` / `Fresh`) and `Workspace::new_local_with_identity`: `crates/workspace/src/workspace.rs`.
  - Restoring a window opens its active workspace by ID, not by path (`open_saved_workspace`).
  - Saving a local workspace no longer deletes other rows with the same folders (`crates/workspace/src/persistence.rs`, `save_workspace`). Looking up by path picks the most recent row.
- **Changing folder keeps the session.**
  - `MultiWorkspace::open_project` replaces the active session's folders, using `Workspace::replace_folders`, instead of switching to another workspace.
  - Open (`ctrl-o`) and Open Recent go through it.
  - The title bar's project menu goes through it too, for local folders: `crates/recent_projects/src/recent_projects.rs`.
- **Tabs and language servers (2026-12-23).** One space had 95 tabs, left by following an agent, and 21 Java servers (12 GB), one per outside file.
  - Tab count: `Pane::render_tab_count`. Its click leaves the position in the pane for the tab switcher, which hands it to the modal layer (`ModalView::top_right`). Whether tabs overflow is known only after layout, so an empty canvas in the tab bar asks for another draw when it changed.
  - Following: `Workspace::leader_updated` puts the agent's file in the preview tab. The agent's own edits don't make it permanent (`item.rs`).
  - Outside files: each still has its own invisible worktree. `LocalWorktree::containing_repository` finds its repository, `server_of_another_outside_file` (`lsp_store.rs`) the server to share. `TrustedWorktreesStore::is_folder_trusted` decides if a server may start in the repository. A restart from one file reconnects the others.
  - Restored tabs: `Editor::for_restored_buffer` registers with language servers at its first draw. `ensure_file_exists` (`items.rs`) leaves out missing files.
- **Recent projects keep every folder (2026-12-23).** The list is read from the `workspaces` table, where a session's row only has its current folders.
  - `Workspace::remember_folders`, called before a workspace's folders change, keeps the old ones in a row of their own that belongs to no session (`WorkspaceDb::remember_folders`). Listing, removing and cleanup treat it like any other row.
  - Ordered by last use: showing a session, activating its window or changing its folders counts (`Workspace::mark_used`); the routine save of every open session does not.
  - The folders of existing agent sessions are added once: `remember_thread_folders` in `crates/agent_ui/src/thread_metadata_store.rs`.
- **New and open session.** `MultiWorkspace::new_session` and `MultiWorkspace::open_session`, which loads a session from the database on first use: `crates/workspace/src/multi_workspace.rs`.
- **Session bar.** `crates/sidebar/src/session_bar.rs` (`SessionBar`), registered in `crates/zed/src/zed.rs` in place of the threads sidebar.
  - Flat list, plus named groups.
  - New session (`+`, in the current session's folder), rename (inline), move up and down, move to group, close (`×` on hover, or the menu).
  - Groups: new, rename, collapse, move, delete (the sessions are kept).
  - Drag and drop:
    - drop on a session to place the dragged one before it, in that session's group;
    - drop on a group header to move it into that group;
    - drop on the empty space below the list to make it ungrouped.
  - Clock button, bottom left: toggles thread History in place of the session list. History has search and Import.
    - Clicking a thread asks "Open thread in session:", with the open sessions, `+ New Session` and Cancel.
    - The thread opens in that session's agent panel and keeps working in its own folders.
  - The list is saved per window, in the multi-workspace state.
  - The first item in the list is the active workspace. A workspace opened into the window, such as with `zed <path>`, is added as a session.
- **Badges.**
  - The spinner, warning and error icons come from native agent threads. A terminal whose `codex`, `claude` or `opencode` shows its "esc to interrupt" text also counts as working.
  - A blue dot means the session finished, or a terminal in it rang the bell, while the user was elsewhere. It clears when the session is opened.
  - The bar polls this once a second.
- **Agents list**, at the bottom of the bar, shown when there is at least one agent.
  - One row per agent, in session order, for every loaded session:
    - terminal agents in the center, terminal dock and agent panel terminals;
    - agent panel threads.
  - The title is "session · terminal title, or its folder", or "session · thread title".
  - The launcher (`AGENT_PROFILE`) or the agent's ID is in the tooltip.
  - The tooltip also shows the account the profile is logged in with, and its plan (added 2026-12-16): `claude-work · you@example.com · Team`. `agent_account` (`crates/agent_ui/src/agent_connection_store.rs`) reads it on each hover from the profile's login file, so a new login shows at once: Claude's `<CLAUDE_CONFIG_DIR>/.claude.json` (`oauthAccount`), Codex's `<CODEX_HOME>/auth.json` (the email in the ID token). The folder is the one the agent's `agent_servers` entry sets, else `~/.<launcher>` when it has the file (how the profile launchers name them; this covers terminal agents), else the default (`~/.claude.json`, `~/.codex`). OpenCode keeps no email, so it shows none. Tested on Xvfb with a Claude thread and a Codex thread on different logins.
  - `/status` in a Claude thread (added 2026-12-16): Claude's own is a terminal screen the panel cannot show, so Zed answers it with the same account, plus organization, profile, login file and session ID. A local reply, not sent to Claude, and gone after a restart. Codex answers `/status` itself, with its limits. Tested on Xvfb.
  - Each agent shows its logo, tinted by status (changed 2026-12-15, was a dot plus the profile): yellow means working, red means needs input or error, blue means finished and not seen yet, grey means idle. The logo comes from the launcher or agent ID (`agent_logo`): `claude*` the Claude starburst, `codex*` the OpenAI knot, `opencode*` the OpenCode logo, Zed's agent the Zed logo, anything else a sparkle. The profile (`codex-work`) is in the tooltip. One line per agent, in the cards and the Agents list. Tested on Xvfb: all four logos, a Codex thread's knot yellow while it ran.
    - "Seen" means the agent's terminal has focus, or the thread is the active one in the active session's agent panel.
  - Clicking a row switches to the session and focuses the terminal, the agent panel terminal or the thread.
  - Order is stable: session order, then first-seen order (`agents_order`).
  - OS notification titled with the agent's name, with the body "`<launcher>` finished · session". Changed 2026-12-16: the title is the agent's name as the bar shows it, the body "`<launcher>` finished · session". Agent panel terminals running an agent CLI used to get stock Zed's notification too (terminal title and project folder, on the bell): two for one event. Stock Zed's is now skipped for them (`show_terminal_notification` checks `foreground_agent`), and still shows for panel terminals running anything else.
    - It is sent for terminal agents in the center or terminal dock, when they finish and their terminal does not have focus.
    - Agent panel threads and terminals already get Zed's own notification.
    - Clicking the notification focuses the agent.
    - Turned off by `agent.notify_when_agent_waiting: "never"`.
    - Tested with a fake agent: notification sent, blue dot on the session and the agent, and clicking the agent jumped to its terminal.
  - Working: the agent's screen shows "esc to interrupt" (Codex and Claude Code show it only while they work). Output alone is no sign: they redraw on focus and resize.
  - Agent detection: `Terminal::foreground_agent`, by the file name of the foreground program (`codex`, `claude` or `opencode`, also from a full path). Its `AGENT_PROFILE` is the launcher only if it starts with the agent's name, so a profile inherited from another agent's shell is ignored.
- **Bar look.** Session names are semibold, with the session's folder beside the name on the same line (added 2026-12-15) and its agents listed under them. The active session has an accent bar down its left side. The agent last focused is outlined and tinted in the accent color, its text in the normal color, while its session is active. The "Open thread in session" list shows group names.
  - Two text sizes: session names at the default size, everything else small. Secondary text (folders, profiles) at 85% opacity, so it stays readable.
  - The header reads "Sessions ctrl-alt-1…9 to switch".
- **Focus outline.** Whatever has keyboard focus gets a thin accent border, like herdr: the focused center pane, or a whole dock (agent panel, terminal dock). Drawn by `focus_outline` in `crates/workspace/src/pane.rs`, used by `Pane` (center panes only) and `Dock`.
- **F2** (`multi_workspace::RenameSession`) renames the session or group under the mouse, or else the active session. It works when the bar or a terminal has focus; editors and the project panel keep their own F2. It opens the bar if it is closed.
- **History search** matches the title, the folder, the agent profile (`claude-personal`, `codex-work`, …) and the agent's own conversation ID (as in `codex resume <id>`). Each History row shows the profile before its age.
- **Keys.** `ctrl-alt-1` … `ctrl-alt-9` activate the session with that number (`multi_workspace::ActivateSession`). `multi_workspace::NextProject` and `PreviousProject` cycle through sessions; they have no default key.
- **Terminal agents after restart.**
  - While a terminal runs `codex`, `claude` or `opencode`, Zed saves a command that resumes exactly its conversation: `<launcher> resume <id>` (Codex), `<launcher> --resume <id>` (Claude Code) or `<launcher> --session <id>` (OpenCode). The launcher is the process's `AGENT_PROFILE`, so launchers such as `codex-work` and `claude-personal` are kept.
  - Finding the conversation (`crates/terminal/src/pty_info.rs`):
    - Claude Code: `<config dir>/sessions/<pid>.json` holds the running CLI's `sessionId`. It is used once `<config dir>/projects/<folder>/<id>.jsonl` exists, that is from the first message.
    - Codex: `codex resume <id>` names it. Otherwise Zed reads Codex's files, `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-…-<id>.jsonl`, whose first line has the folder and the conversation's start time. A new Codex: the conversation in its folder that started within 15 seconds of the process. A resumed one (`resume --last`, or picked from the list): the newest conversation in its folder, which is what `--last` opens, and the picked one once it gets a message.
    - OpenCode: `--session <id>` names it; `--continue` takes the session last used in the folder. Otherwise, the first session in the folder created after the process started (OpenCode creates it at the first message). Read-only from `<XDG_DATA_HOME>/opencode/opencode.db`, table `session_v2`, sub-agent sessions (with a `parent_id`) skipped. OpenCode profiles share that database.
    - The config dirs come from the process's `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and `XDG_DATA_HOME`.
  - Until there is a conversation (no message yet), the command is the plain launcher, such as `codex-work`.
  - When the terminal is restored, the command is typed at the prompt once the shell has drawn it, not run. Press Enter to resume.
  - The command stays with the terminal until an agent runs in it again, so it is offered on every restart until then. When the agent exits, it is removed.
  - Stored in the key-value store under `terminal_agent_commands`, so no schema change is needed. Commands saved by earlier builds (`resume --last`, `--continue`) are ignored.
  - Tested 2026-12-13 on a scratch `--user-data-dir` with test Codex and Claude Code profiles, all passing:
    - new Codex: plain launcher before the first message, its own ID after;
    - two Codex CLIs in the same folder: each its own ID;
    - `resume <id>`, `resume --last` (no message), and picked from the list (after a message);
    - Claude Code: new, `--continue`, `--resume <id>`, and `/exit` removing the command;
    - restart by kill and by closing the window: every terminal came back with its command, and running it reopened the right conversation.
- **Worktrees** (requirement 18):
  - `open_worktree_workspace` in `crates/git_ui_core/src/worktree_service.rs`: a foreground local switch or create calls `Workspace::replace_folders` on the active workspace.
  - Closed checkouts in `crates/git_ui_core/src/worktree_picker.rs` do the same.
  - The bar adds only the active workspace as a new session (`refresh`).
  - `place_thread` restores archived worktrees with `thread_worktree_archive::restore_worktree_via_git`.
- **Copy on select.**
  - Terminal: Zed's `terminal.copy_on_select`.
  - Agent threads: the new `agent.copy_on_select` (default false). `MarkdownElement::copy_on_select` takes a callback.
  - Both show a "Copied to clipboard" toast for 1.5 seconds (`notifications::status_toast::show_copied_toast`, `Workspace::show_status_toast_for`). The terminal emits `Event::Copied` on every copy.
- **Long commands in terminal cards.** A collapsed card shows the first lines of its command, set by the new `agent.collapsed_command_lines` (default 3, 0 shows all). Expanding the card, or a permission request, shows all of it. Collapsed cards: `agent.expand_terminal_card: false`.
- **Ctrl+scroll zoom in the agent panel** (added 2026-12-15). With Zed's `mouse_wheel_zoom: true` (on in the user's settings since 2026-12-15), ctrl+scroll over an agent thread resizes the agent panel's text, like ctrl-= / ctrl-- there, instead of scrolling (`agent_wheel_zoom` in `crates/agent_ui/src/conversation_view/thread_view.rs`, a capture-phase listener). Code editors and terminals already zoomed with that setting (they share the buffer font size, so they change together). Not saved: back to the set sizes after a restart, as with ctrl-=. Tested on Xvfb: agent thread, code editor and a center terminal. **UI zoom** (added 2026-12-15): ctrl+scroll anywhere else (bar, panels, tabs, title and status bar, menus) changes the UI font size by 1 px a step (`ui_wheel_zoom` in `crates/workspace/src/multi_workspace.rs`, a bubble-phase listener painted first, so it only gets what editors, terminals and agent threads did not take). Agent text otherwise follows the UI size, so it is pinned at its current size first (`adjust_agent_ui_font_size` with no change) and only changes when zoomed over a thread. Scrollable lists ignore ctrl+scroll while it zooms: GPUI's `Window::set_secondary_scroll_zooms`, checked by `div` and `list` scrolling (`crates/gpui/src/window.rs`, `elements/div.rs`, `elements/list.rs`). Tested on Xvfb: over the git panel the UI grew and agent text did not; over the editor only code grew; over the agent thread only agent text.
- **Session cards and terminals** (added 2026-12-15). Each session, its agents and its terminals form a shaded card (`card_color`: the panel color with 3.5% text color, 9% for the active session, which also keeps its accent bar); groups stay as they were. Terminals that run no agent CLI are listed in the card after the agents (`session_shells`, `render_session_terminals`): terminal icon and title (its custom title, or the terminal's own: folder — program); muted while only the shell runs, orange icon while something else does. Clicking focuses the terminal, switching sessions if needed. Right-click > Rename renames it in place, which is also its tab title (`set_custom_title`, saved with the terminal). A terminal running an agent shows only as that agent. Tested on Xvfb: cards, a terminal row, rename (row and tab), busy with `sleep 30`, focus from another session.
- **New Agent** (added 2026-12-15). A "New Agent" button in the bar's bottom row, next to History and away from the session `+`, opens the agent panel's list of agents (Zed Agent, Terminal, the external agents). Picking one asks "Start … in session:", listing the sessions with their full paths (folder names for sessions not loaded yet), plus "New session…" (folder picker; the session is named after the folder). The agent starts in that session's agent panel, in its folder, and Zed switches there. The same rows, now with full paths, are used by History's "Where should this thread open?" (`render_session_choices`). `render_new_agent_button`, `render_agent_start`, `start_agent` in `crates/sidebar/src/session_bar.rs`; `AgentPanel::new_agent_thread`. Tested on Xvfb: Terminal in a non-active session, Zed Agent in another, Cancel. "New session…" not tested: its folder dialog did not show on the virtual display.
- **Agents keep their folder's environment** (fixed 2026-12-15). Stock Zed starts an agent's process with the shell environment of the project's first folder (`default_environment`), so after the session's folder changed and Zed restarted, a thread kept its folder but got the new folder's PATH (a tool that mise adds only in the thread's folder went missing). Now each external agent runs one process per folder, with the environment of a shell in the thread's own folder: `AgentConnectionStore` keyed by agent and folder (`request_connection_in`), `AgentServerDelegate::with_environment_dir`, `ExternalAgentServer::get_command_in`, `ProjectEnvironment::agent_environment`. A new thread uses the session's current folder. Zed's own agent keeps one connection. Tested on Xvfb (2026-12-15) by reading each agent process's environment: Claude, Codex and OpenCode threads started in a project folder with its own tools (`.uv/bin` via mise); the session's folder changed to another folder; quit and restart: all three came back with the first folder's `.uv/bin` on PATH; a new Codex thread got its own process with the other folder's environment. OpenCode needed sign-in in the scratch profile, so it did not answer, but its process environment was checked.
- **Closed dock terminals stay closed** (fixed 2026-12-15). Stock Zed, when restoring the terminal dock, fills an empty pane with a new shell ("avoid blank panes in splits"), also when the dock is one pane whose terminals were all closed. Stock hides that shell in the closed dock; the bar lists it, so closed terminals seemed to come back after a restart. A saved panel with no terminals is now not restored (`SerializedItems::is_empty`, in `TerminalPanel::restore_serialized_state`). Opening the dock still starts a terminal, as before. Tested on Xvfb: `exit` in the dock terminal, quit, restart: no terminal; ctrl-` then opened one.
- **Inline code in agent messages** (added 2026-12-15). Code in a sentence keeps the text font and is shown in the terminal's cyan, no grey background, as Codex CLI shows it (`MarkdownStyle::themed`, `MarkdownFont::Agent`, in `crates/markdown/src/markdown.rs`). A line has one font size in Zed, so a monospace font next to the text font always looked bigger; the user compared JetBrains Mono, Ubuntu Mono and this, and picked this. Code blocks keep the code font.
- **Images in replayed Codex messages** (added 2026-12-15). Codex's adapter replays an image the user sent as the text `[@image](data:image/…;base64,…)`; `restore_replayed_images` in `crates/acp_thread/src/acp_thread.rs` turns it back into an image, in `append_message_chunk` (how Codex replays), `upsert_user_message` and the v1 user chunk path. Unit test `test_restore_replayed_images`; not yet confirmed on a real thread.
- **Pinned agents** (added 2026-12-15). Right-click an agent row (under its session or in the Agents list): Pin / Unpin, and Exit Thread for agent panel threads. Pinned agents show a pin icon and come first in their session and at the top of the Agents list. Exiting a pinned thread (× or menu) and closing a session with pinned agents ask first; a confirmed close drops the pin. Pins are saved with the bar's state: a thread by its ID, an agent CLI by its conversation ID (by its terminal, for this run only, until it has one). Closing an agent elsewhere, such as the agent panel's own close or a terminal tab, does not ask (a terminal running a process already asks). `AgentPin`, `agent_menu`, `exit_agent` and `close_session` in `crates/sidebar/src/session_bar.rs`. Tested on a copy of a long Claude thread (2026-12-15): pin via menu, icon in both lists, both warnings shown and cancelled, pin kept after a restart. Pinned-first ordering with several agents not tested.
- **Tool call groups** (added 2026-12-15; since 2026-12-26 running and single tool calls fold too, since 2026-12-27 file edits stay on lines of their own). Two or more finished tool calls in a row (commands, reads, searches) fold into one line: "› 6 commands" ("tool calls" when mixed) and the latest one's first line. Clicking opens the group as a line per tool call; clicking a line opens its card, and collapsing the card turns it back into a line. Failed calls (or a nonzero exit) join too (changed 2026-12-15): the line says "· 1 failed" in grey (red until 2026-12-27) and the call's row has a red ×. Thinking between the calls (an agent message with only thinking) folds inside the group and shows when it is opened; thinking before the first call or after the last stays outside, as does any text the agent writes. Waiting for permission, running, and subagents stay outside groups. Works in every agent panel thread (Claude, Codex, OpenCode, Zed's agent), not in CLI agents in a terminal. Open groups are kept per thread view, not across restarts. `tool_call_group` and `render_tool_call_group_header` in `crates/agent_ui/src/conversation_view/thread_view.rs`. Tested on a copy of a long Claude thread (2026-12-15): groups of 2 and 6 commands, opening a group, a card, and collapsing it back. Then with Claude: a failed `ls` joined a group of 3 ("· 1 failed", red ×). Thinking inside a group not seen live: Claude showed no thinking in the test.
- **Hiding the editor area** (added 2026-12-15). `workspace::ToggleEditorArea` (no key: its first key, `ctrl-alt-shift-e`, was stock Zed's edit prediction toggle and was removed 2026-12-16; the hide key below covers it; a button just before the panel buttons in the status bar) hides the center where files open. Docks take its space: flexible ones such as the agent panel first, fixed-width ones such as the project panel only when no flexible one is open; a bottom dock under the editor (the default "contained" layout) fills its column. Opening a file (`open_path_preview`), adding a tab, or focus moving into the editor shows it again. Kept per session in the key-value store (`workspace_editor_area_hidden`). In `crates/workspace/src/workspace.rs` and `status_bar.rs` (`EditorAreaButton`).
- **One hide key for what has focus** (added 2026-12-16): `workspace::CloseActiveDock` (`ctrl-alt-w` in the default keymap) hides the focused panel as stock, and now also the editor area when it has focus (`close_active_dock`, `crates/workspace/src/workspace.rs`) and the session bar when it has focus (a `CloseActiveDock` handler on the `MultiWorkspace` root). Focus then goes to an open panel (`Workspace::focus_open_panel`), not back to the hidden editor area, which focus would show again. Full screen stays `workspace::ToggleZoom` (`shift-escape`) for panels and editor panes. The focused session bar gets the same blue outline as panels and panes (`pane::focus_outline`). Tested on Xvfb: editor area hidden with focus moving to the agent; bar outlined, then hidden, the editor area staying hidden.
- **Opening Claude Code conversations.** A Claude thread opens in the folder Claude filed it under, and its record is corrected (requirement 11): `claude_conversation_folder` in `crates/agent_ui/src/agent_panel.rs`.
- **One copy of a conversation** (requirement 23): `open_outside_zed` and the placement picker warning in `crates/sidebar/src/session_bar.rs`; the "Open in another Codex" callout and its auto-retry in `crates/agent_ui/src/conversation_view.rs`.

### Tested on the dev build, with a scratch `--user-data-dir`

- Two sessions on the same folder, new session, inline rename.
- Switching with `ctrl-alt-1` and `ctrl-alt-2`, including while a terminal has focus.
- Each session keeps its own terminal.
- Bell badge on a background session, cleared when opened.
- Opening `proj-b` in session 2 changed only that session's folder and kept its terminal.
- Quit and relaunch:
  - sessions, names and groups restored;
  - the active session restored on its folder;
  - the terminal restored with `codex-test resume --last` typed in (that build; resume commands now name the conversation);
  - the other session loaded from the database on click (that build; all sessions now load at startup).
- Closing a session.
- Groups: create, move a session into one, persist.
- No panics. One crash, found during the restart test, was fixed: re-entrant read in `restore_serialized_state`.
- Later the same day, on a virtual screen (Xvfb) with a scratch profile and a copy of the real database:
  - open threads of three different agent profiles (Claude, Codex, OpenCode) came back with their own agents, across two restarts; a second OpenCode profile connects;
  - History jumps to a thread already open, as a panel thread or a terminal Claude in another session;
  - the picker warns about a Claude or Codex conversation open outside Zed; a refused Codex thread opened by itself about 60 seconds after the outside Codex closed;
  - failed threads show a red dot in the bar and the toolbar × exits them;
  - a Claude thread filed under one folder whose first message was in another (`/`) reopened with its whole history and kept its conversation ID across restarts.

### Tested on the dev build with real data (2026-12-13)

- Sessions, groups and the session switch.
- History opens from the clock button, and clicking a thread opens it.
- Agents list: a Claude agent panel thread was listed.
- Not tested yet:
  - the session question when opening a thread;
  - drag and drop;
  - a Codex CLI in a center terminal turning yellow, then blue;
  - the title-bar project menu fix.

### Known limitations

- **No "waiting for input" for CLI agents.** They show only working or finished, both guessed from output.

- **Resume edge cases.**
  - Codex's `/new` inside a running CLI: the first conversation is still the one resumed.
  - A Codex resumed from the list, then given no message: the newest conversation in the folder is offered, which may not be the picked one.
  - If Codex or Claude Code change where they keep their conversations, Zed falls back to the plain launcher.
- **Folder state is per folder set.** Changing folder replaces the session's folders. The project panel state of the old folder is not kept.
- **Native agent threads keep their own folders.** Only drafts and new threads take the session's folders; a thread opened from History works in the folders it was started in.
- **"Working" depends on the agent's screen.** It is the text "esc to interrupt" (Codex, Claude Code) or "esc interrupt" (OpenCode), shown only while they work. If they change it, terminal agents always look idle.
- **Codex conversations in use.** A Codex conversation open in a CLI or the Codex app cannot be opened in Zed's agent panel at the same time. Zed says so and opens it by itself about a minute after the other Codex closes (requirement 23).
- **Claude conversations open outside Zed** are only warned about, in the placement picker. Opening one anyway gives two copies that drift apart.
- **Untested here:** status badges for native Zed agent threads (they reuse the old sidebar's status logic), and session switching across several windows.

## Bare file names link (added 2026-12-16)

Stock Zed turns inline code in agent messages into a file link when it is a path from a worktree root or an absolute path (`AgentCodeSpanResolver` in `crates/agent_ui/src/conversation_view.rs`). Agents often write only the file name (`OrderController.php:250`), which stayed plain. Now a bare name links to the one file of that name in the session's visible worktrees, at the line when given, and the end of a path (`web/entry.js`, added the same day) to the one file whose path ends so; when several match it stays plain rather than guess. A line range (`parser.php:837-840`, with a hyphen, en or em dash) selects those lines; stock Zed failed to read it at all, so it never linked. The names come from the worktrees' in-memory file lists (the file finder's), gitignored files left out, built into a name table once (`FilesByName`) and again only after a worktree scans; a large repository tried had about 166,000 entries. Test: `test_agent_code_span_resolver_resolves_bare_file_names`.

## Function and class names link (added 2026-12-16)

Inline code that names a symbol links to its definition, found through the language servers' workspace symbol search (`Project::symbols`), in `AgentCodeSpanResolver::resolve_symbol` (`crates/agent_ui/src/conversation_view.rs`). What is asked about (`symbol_name`): a call (`fixDates()`, `$this->bar($x)`), a qualified name (`Foo::bar`, `Foo.bar`, `$order->customerId`, the part before the last separator being the qualifier), or a camel or snake case name (`OrderValidator`, `fan_out`), at least 3 characters; plain words (`audience`, `null`) are not. The answer (`unique_symbol_link`) takes symbols named exactly that (or `Foo.bar`, `Foo::bar`), narrowed by the qualifier when one matches the name or container, duplicates from two servers merged, and links only when one is left. Asked once per text in the background, the link showing on the next frame; when no symbols at all came back (no server running yet), asked again after 30 seconds. Only servers already running answer: one starts when a file of its language is opened in the session. Tests: `test_symbol_name`; tried on Xvfb with basedpyright: `read_archive()`, `youtube_video_id` and `atomic_json` linked and opened at their `def`, `main()` (in three files) stayed plain.

## A new session asks which agent (added 2026-12-16)

Opening the agent panel of a session that never had a thread used to start a draft with the last agent picked in any session (Zed keeps one app-wide choice), so a new session could start on the wrong profile unnoticed. Now, when the session has no agent yet and more than one is configured, the panel lists Zed Agent and every agent server, with logos, under "Start this session with"; the toolbar says "Pick an agent". Clicking one starts its thread and records the choice.

- `AgentPanel::agent_chosen`: true once the session shows a thread or terminal (`set_base_view`), restores one on load, or an agent is picked (`set_selected_agent_and_persist`, `new_agent_thread`). Saved with the panel (`SerializedAgentPanel::agent_chosen`): the saved `selected_agent` is no sign, as Zed saves it the first time it saves the panel, picked or not (fixed 2026-12-16: a session that only showed the list asked no more after a restart, and started a draft with the last agent used anywhere).
- `asks_for_agent` stops `ensure_thread_initialized` from creating the draft; `render_agent_picker` draws the list. A popup menu was tried first, but it closed as soon as the panel took focus.

## Profiles show their agent's logo (added 2026-12-16)

Profiles are custom agent servers, which stock Zed draws with a generic sparkle (menus, history) or terminal icon (thread). Nothing is tailored to one setup: `agent_servers::agent_logo` reads the agent server's own settings and looks for a known agent CLI (OpenCode, Claude, Codex, Gemini, via `known_agent_logo`) in, in order, the command and its arguments, its environment variable names (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `OPENCODE_CONFIG_DIR`), then its name. So a server named `work` whose command runs `codex` shows the OpenAI logo. OpenCode is matched first because its settings can name Claude (`OPENCODE_DISABLE_CLAUDE_CODE_SKILLS`). Used by the thread view, the new-thread menu and toolbar, the agent picker, the threads history, and the session bar (rows and New Agent menu). An agent server with its own icon (registry agents) keeps it.

## Not tailored to one setup (added 2026-12-16)

A review of the whole fork for anything that only works on the author's machine, before sharing it. Fixed:

- **Login folders from the agent itself.** `agent_connection_store::agent_variable` / `agent_folder` read `CODEX_HOME` and `CLAUDE_CONFIG_DIR` from, in order, the running process's environment (terminal agents: `pty_info` now keeps them as `ProcessInfo::agent_dirs`), the agent server's settings, Zed's environment; else the CLI's default. A leading `~/` is expanded. The old guess `~/.<agent name>` is gone. Used by the account tooltip, `/status`, the Codex lock watch, the Claude conversation folder and "open outside Zed" (each now looks in the thread's agent's folder instead of every `~/.codex*` / `~/.claude*`).
- **`/status` and the account tooltip** show nothing for a Claude login by API key, Bedrock or Vertex (`ANTHROPIC_API_KEY`, `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`). Which CLI an agent runs comes from `agent_servers::agent_logo` (command, environment, name), not its name only.
- **Codex "open in another Codex"** waits only for a lock it can see in the agent's `CODEX_HOME`, and only for a local project; otherwise only the Retry button retries. Before, an unseen lock retried every 5 s for ever, restarting the agent connection each time.
- **Resume after restart** of a terminal agent started without a launcher keeps its folder: `CODEX_HOME=<folder> codex resume <id>` (shell-quoted). Codex's `-c` (a config value) no longer counts as resuming.
- **Busy terminals**: busy when the foreground process is not the terminal's shell, instead of a list of shell names.
- **Keys**: `f2` renames a session only in the session bar (it took F2 from terminal programs); the hide-editor-area key, which was stock Zed's edit prediction toggle, is gone; session keys exist on macOS (`ctrl-cmd-1…9`) and Windows (`alt-shift-1…9`, as ctrl-alt is AltGr there), and the bar's header shows whatever key the keymap has.
- Personal names removed from comments, tests and the changes list.

Tested on a scratch profile: panel thread tooltips unchanged (three profiles); a terminal `CODEX_HOME=~/.codex-test codex` shows that login's account (the old guess showed `~/.codex`'s), saved `CODEX_HOME=/home/me/.codex-test codex resume <id>`, and after a restart had it typed in. Unit tests: shell quoting, logo detection, symbol names, file links.

Kept, by choice: `max_idle_retained_threads` 1000 (this fork keeps threads open until exited), the cyan inline code (could become a setting), the dev-build "DEV" badge and `Zed-Dev` app id (debug builds only).

## One notification on GNOME (added 2026-12-16)

When an agent finished, Zed both posted its notification and asked for attention (`Window::request_attention`, the window's urgent hint). GNOME turns the latter into a notification of its own, `"<window title>" is ready`, so each finished agent showed two: one with the project name (the window title), one with the thread. Stock Zed does the same. `system_notifications::request_attention` now skips it on Linux; macOS (dock bounce) and Windows (taskbar flash) keep it. Used by agent threads, agent panel terminals and the session bar.

## Fork and rename threads (added 2026-12-16)

Stock Zed can't fork an external agent's thread, and a rename stays in Zed: the agent's own list (`codex resume`, `claude --resume`) keeps the old name. The agent protocol has both, still marked unstable: `session/fork` and `session/set_title`, each advertised by the agent (`sessionCapabilities.fork`, `.title`). Codex and Claude advertise both, OpenCode only fork.

- `AgentConnection::supports_fork_session` / `fork_session` (new), and `set_title`, implemented in both protocol connections: v1 (`acp/v1.rs`, release builds) and v2 (`acp/v2.rs`, used when the `acp-beta` flag is on, which debug builds turn on).
- `fork_session` sends `session/fork` with the thread's own folders, then closes the copy (Codex holds a writer lock on an open conversation), so it opens like any saved thread. `ThreadView::fork` names the copy at the agent "`<title> (fork)`" before opening it (otherwise it opens with the original's title) and opens it in the panel with `AgentPanel::open_forked_thread`.
- Entry points: `/fork` (also listed in the `/` popup as Fork Thread, only for agents that can fork), `/rename <name>`, the session bar's right-click menu (Rename, Fork; `AgentPanel::fork_thread` opens a closed thread first) and the thread's `…` menu (Rename Thread focuses the title, Fork Thread).
- A rename goes through `ThreadView::rename`, which already told agents that support it; it now reaches external agents too. A rename of a thread that isn't open changes only Zed's name.

Tested on a scratch profile with a Codex profile, on both protocol versions: `/fork`, right-click Fork and the menu open the copy, with the conversation, as "Test response (fork)" in the same session; right-click Rename, Rename Thread and `/rename` change the title in Zed and in Codex's `session_index.jsonl`. Claude tested live too: right-click Fork on a closed Claude thread in another session switched to that session, opened the thread, forked it and opened the copy with the whole conversation, named "(fork)" in Claude's own history (`customTitle`); `/rename` renamed it in both. Claude's fork leaves out the original's subagent transcripts, so the copy shows "Some subagent history is not available". OpenCode tested live: `/fork` opens the copy as "(fork)"; a rename changes only Zed's name, since OpenCode can't be told.

A rename used to change only the panel title when the agent couldn't be told: the session bar takes the live thread's title, and `apply_renamed_title` set that only when the agent supported renaming. It now always sets it (`AcpThread::set_title` tells the agent only when it can), and the bar prefers Zed's saved rename (`title_override`) over the title the agent reports, so a renamed thread keeps its name after a restart.

## Session bar search and view filter (added 2026-12-16)

The user asked for: filter groups, sessions and threads, and show the rest separately; no search inside conversation text; History stays, since it also imports. Then: an "advanced search" to fine-tune (which profiles, include folders or not), and a permanent filter, where History must not get in the way. So there are two separate things:

**View filter** (header filter icon, `render_view_filter`, saved as `ViewFilter`): ticks per agent profile, from the bar's agents and History, and "Terminals" for terminals that run no agent. Unticked profiles' agents leave the sessions and the Agents list ("Agents (5 of 9)"); every session still shows. It never shows History. The icon is accent-colored while anything is hidden (the popover sets the button's toggle state while open, so color is used instead).

**Search** (header magnifying glass, `toggle_search`; box hidden until opened):
- A row shows when its own text plus its session's contains every word, case ignored: "work review" finds the review thread of a work session. The profile always counts; the options pick the rest: names and titles (group, session, thread, terminal), folders (session folder; a History thread's folders), conversation IDs.
- A session shows when it or one of its rows matches; a group when one of its sessions does, opened even if collapsed. The Agents list is filtered the same way and hides when nothing matches.
- "Other threads (n)": only while text is typed. Saved threads (not drafts) that no session has open, latest first. A download button on its heading opens the Import window, as History's does. Clicking one asks where to open it, as History does (`pick_thread`, then `place_thread`, which closes the search).
- Options (gear in the box, saved as `SearchOptions`): profiles to search, by default "Same as the View Filter" (unticking or ticking one makes the search's own list); Match In; Look In: "Open Sessions", "Other Threads (History)".
- Enter opens the first match (agent, else terminal, else session, else other thread) and closes the search. Esc clears the text, then closes the box.

Tested on the scratch profile: "fork" kept two groups with their matching threads and showed 2 other threads; "claude ren" matched by profile and title; clicking an other thread asked where to open it; Enter on "slash name fork" switched session and opened that thread. Unticking a Codex profile and Terminals in the view filter hid them ("Agents (5 of 9)") and kept them hidden after a restart, with the icon lit; with that filter on, "test" listed 129 other threads; ticking that profile in the search options brought its threads back into the search only, and unticking Folders dropped folder-only matches (131 with the profile added); Esc cleared, then closed.

## Names, "New" wizard, labels (added 2026-12-16)

**Names.** The user found "session" too close to agent conversations, which Claude and Codex themselves call sessions, so on screen: session → **Space**, group → **Label**, a conversation with an agent → **Agent session** ("Agent sessions (9)" at the bottom), terminal stays. Rejected: Workspace (VS Code's "set of folders"), Desk/Room, Section, Category, "Space group" (same word twice), Chat (Claude and Codex say session). Code, saved state and actions keep `session`/`group`.

**"New" wizard** (`NewForm`, `NewStep`, `render_new_form`), from the header's `+` and `multi_workspace::NewInSessionBar` (`ctrl-alt-n`; `ctrl-cmd-n` macOS, `alt-shift-n` Windows; opens the bar if closed). It replaced the New Group icon, the label header's `+` and "New Agent" at the bottom, after a one-screen form with dropdowns was found confusing ("we never explain what is an agent, a session, a group"). Steps: What (agent session, space, label, terminal, each with a line saying what it is) → Which agent (Zed Agent and the external agents) → Where (a flat list like the all-spaces view: number, name, label chips, full folder; or "New space…") → for a new space: name (placeholder: the folder's name), folder ("Change…" opens Zed's own project picker, `RecentProjects::pick_folders`: the projects of this window and recent ones, searchable, plus "Open Local Folders" for any folder; choosing one fills in the folder instead of opening it), label (none by default); for a label: name. ↑↓ (`menu::SelectNext`/`SelectPrevious`) and Enter (`confirm_new`); the highlighted row is the likeliest (what and agent started last, saved as `new_what`/`new_agent`; the active space). Esc and ← go back a step (`new_back`), closing from the first. A label's right-click "New Space with This Label" opens it at the new space's details. `create_session` gives a space the label it is given, no longer the active space's. With no focus at all (just after start-up) the key does nothing, like Zed's other workspace keys.

**Labels** (`Session::labels`; the old `group` field is read once into it on restore, `skip_serializing`). Several per space: right-click a space → Labels (ticks, `toggle_space_label`). Each label has a color, from the theme's player colors (`SessionGroup::color`, else its ID; right-click → Change Color). Two views, the header button between search and filter (`LabelView`, saved; all spaces by default, the user's pick after seeing both):
- **By label:** the unlabeled spaces first, then each label's. A space with several labels is a full card under the first label it appears under (bar order) and a dashed link row ("also under …") under the others, which opens it. Drag a card or link to another label to move it from the one it was dragged from (`DraggedSession::from`; the new label takes the old one's place), ctrl-drag (`Modifiers::secondary`) to add it; drop at the bottom to take the label away. `ctrl-alt-1…9` number each space once, where it first appears (`display_order`).
- **All spaces:** one flat list in that order, each space with its labels as colored dots (`label_dot`; the names are in its tooltip); chips at the top, with the same dots, filter by label (`label_filter`, not saved).
- **Text (2026-12-25):** everything in the bar's list is `LabelSize::Small`; only bold (space names) and grey (folders, label headings) set things apart. A space's folder is left out when it equals the space's name.

Tested on the scratch profile: the wizard by keyboard (Enter to Agent → a Claude profile → Where with the active space highlighted; Esc back keeps the choice; Terminal → Where → Enter started a terminal in the active space, and the next open highlighted Terminal); a new space with typed name, picked label and Enter; a label. Restart turned four groups into colored labels; giving a space of the "side" group the label "personal" made it a card under personal and a link under side; the all-spaces view showed chips, and the side chip filtered to its three spaces.

**Folders on hover** (added 2026-12-16). A space's card shows its folder's name; hovering it shows its folders in full (`paths_label`). An agent session's tooltip adds where it works on a line under its profile and login (`AgentEntry::dir`: a thread's `folder_paths` from its metadata, a terminal agent's current directory), and so do History matches. This can differ from the space's folder: on the test copy, a thread in a space on `~/scratch` works in `~/projects/other-repo`.

**Space tooltip details** (added 2026-12-16; the user picked these over the space's shortcut, open tabs, last-used time). Per folder (`folder_lines`): its path, `· <branch>` of the git repository holding it (the deepest one), and for a linked git worktree a line "git worktree of <checkout>" (the common git dir's parent, or the common dir if bare). Then what runs in it: "N agent sessions (x working, y waiting, z failed) · M terminals", counting hidden ones too. Built when shown, so the branch is current. Tested: a throwaway repo with `git worktree add ../feature-wt -b feature-x` showed `…/feature-wt · feature-x` and "git worktree of …/main-repo"; another space showed "4 agent sessions · 2 terminals".

**Session restore fix** (added 2026-12-16). Incident: the release build had restored the user's spaces and quit; a dev build started, wrote its new session id as "the session to restore" (`kv_store.session_id`, stock `Session::new`), and was closed while still starting; the next start found no workspaces under that id, opened an empty space and saved an empty bar over the list. The workspaces stayed in the database under the old id; the database was repaired by pointing `session_id` back at it and rewriting the bar's list (names, labels, pins) by hand. A lock would not have helped: Zed's single-instance socket worked, the two never ran at once.

Fix: `Session::new` no longer writes the id; `WorkspaceDb` writes it in the same transaction that saves a workspace with that session id (`save_workspace`, `set_session_binding`), so the mark never points at a session with nothing saved. Two rejected tries: on the first window-stack save (the window stack is always `None` on Wayland and empty without a window manager), and on "a window is open" (the window opens before the restore, so a copy killed at 1.5 s still took over). Tested on the scratch profile: killed at 1.5 s the mark stayed; killed at 8 s it moved together with both spaces; the next normal start restored both.

**Submodules in the Git panel** (added 2026-12-24). A changed row whose path is the folder of another repository in the project (`GitPanel::submodule_repository`) makes that repository the active one, from click, Enter, Open File Diff and View File; with several rows marked, submodules are skipped. `containing_repository` is the closest repository above the active one, shown as `← name` under the tabs. It goes by folders, not `.gitmodules`, so it works for nested repositories and worktrees too. Staging a submodule row still records only its commit, as git does. Tested on a scratch repository with two submodules. The row shows a `SubmoduleSummary`: branch and changed files from the submodule's own repository, commits from `git diff --submodule=log HEAD` (`GitRepository::submodule_commits`), loaded again only when a submodule or the outer repository moves to another commit. When a repository's files or commit change, the git store also rechecks its entry in the repository around it (`GitStore::refresh_in_containing_repository`, 2026-12-29).

**Messages while the agent works** (added 2026-12-25). Asked for after the Codex CLI: a message sent during a command is read after it. Uses the ACP extension `_session/steering` (`{sessionId, prompt}`, with `_meta.steering.idleBehavior: "promptRequired"` so an agent that just finished doesn't start by itself), which agents advertise as `_meta.steering.supported` in their initialize response. Only for ACP v1. `AcpThread::steer` hands the message over; it stays in the message queue (`QueueEntry::steered`) until read, so the queue's own rules cover the rest: Enter on the empty box interrupts and sends it, and it is sent as a normal message if the agent finishes first.
- **When it was read** is not reported by any of the three, so it is inferred (`show_read_steered_messages`): the agent writes, thinks or starts a tool call after one finished (with none still running), or writes a message with another ID.
- **On interrupt it is always sent again:** Claude forgets a message it had not read, Codex and OpenCode keep it and may see it twice. All waiting ones go together.
- Tested live on the test copy with Claude, Codex and OpenCode: a message during the first of two commands was read before the second, which still ran; a second Enter stopped the command and the message was answered; `ctrl-alt-enter` waited for the end (Claude only).

**OpenCode's skills** (added 2026-12-31). Asked for as in the CLI, automatic, without a plugin. `AgentConnection::list_skills` runs the agent's own command with `api skill.list` instead of `acp`, so the profile decides which skills there are; an empty answer means it still loads, and is asked again. Asked when a thread opens and when its message box gets the focus (`ThreadView::refresh_agent_skills`); a skill with the name of a command the agent sends is skipped. A chosen skill is sent as a link, which OpenCode opens itself: sent as text, the whole text showed in the message after a restart. `@` finds skills by part of their name, so that they don't crowd out files. Tested live with OpenCode 2.4.2: list, `/`, `@`, answer about the text without a tool call, restart. Not tested on a remote project.

**Hidden agent sessions and spaces** (added 2026-12-27). Asked for as "do not disappear for ever, but temporarily hide, easily accessible without filling the lines". `hidden_agents` (saved like `pinned_agents`) and `Session::hidden`; which lines are unfolded is not saved.
- `track_agents` shows one again when it stops running, or starts to wait or fail, unless it was on screen (`looked_at`). Only the change counts, so one hidden while it waits stays hidden.
- Exiting a hidden agent session, or opening it from History, shows it again.
- `display_order` puts hidden spaces last, so the numbers of the others close the gap; next/previous space skips them.
- Not done, on purpose: hiding for a set time, hiding old ones by itself, hiding plain terminals and files.

**Minimized spaces** (added 2026-12-27). `Session::minimized`, saved. The arrow is last on the line, after the ×, so that the × appearing under the mouse can't take a click meant for the arrow. An agent needing the user doesn't expand the space: its line already shows it.
- **Click on a space's line** (`click_space`): "if we come from another session or outside, just focus, if we click it again, hide". "Already there" is `looked_at`, renewed once a second, so the click that brings Zed's window to the front, and the second one of a double click on another space, don't minimize.
- Hiding a space minimizes it, showing it again expands it.

**Delete an agent session** (added 2026-12-27, "i am done with this delete it"). `AgentPanel::delete_thread` closes it, then `erase_conversation` (shared with Start Fresh) deletes the conversation, then the agent stops if nothing else uses it: exiting stops it at once, which would leave nobody to delete. Tested live with Claude, Codex and OpenCode (2026-12-27), looking at their files and database: originals deleted while forked, forks still knew the conversation, then the forks deleted. A Codex fork's file only points at the original (`history_base`), and `codex delete` refuses the original until the fork is gone; the adapter has archived it by then.

**Agents list by use** (added 2026-12-28, "most recently used, first"). `recent_agents`, saved, sorted in `agents_by_use`. Used = opened from the bar, or selected and on screen for two ticks (`mark_seen`), so passing by doesn't count. Agent activity doesn't count, or the list would move under the mouse while several work. Until used once, sessions are sorted by their last update. Rows can't be reordered by dragging there; they can still be dragged to a space. `ctrl-alt-u` and search keep the space order (`sorted_agents`).

**Last active time** (added 2026-12-28). `last_active`, saved, noted in `track_agents` when an agent starts and stops working. Not the thread's `updated_at`: Zed sets that on any thread event, loading included, so all sessions opened at a start got the same time. Also read from Claude's and Codex's conversation files (`last_message_time`); the later one counts. Their files' own times change on opening, so it is the last message's. OpenCode keeps a live database, which Zed leaves alone.
