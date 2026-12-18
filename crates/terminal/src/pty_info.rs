use gpui::{Context, Task};
use parking_lot::{MappedRwLockReadGuard, Mutex, RwLock, RwLockReadGuard};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

#[cfg(target_os = "windows")]
use windows::Win32::{Foundation::HANDLE, System::Threading::GetProcessId};

use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::{Event, Terminal};

#[derive(Clone, Copy)]
pub struct ProcessIdGetter {
    handle: i32,
    fallback_pid: u32,
}

impl ProcessIdGetter {
    pub(crate) fn new(handle: i32, fallback_pid: u32) -> ProcessIdGetter {
        ProcessIdGetter {
            handle,
            fallback_pid,
        }
    }

    pub fn fallback_pid(&self) -> Pid {
        Pid::from_u32(self.fallback_pid)
    }
}

#[cfg(unix)]
impl ProcessIdGetter {
    fn pid(&self) -> Option<Pid> {
        // Negative pid means error.
        // Zero pid means no foreground process group is set on the PTY yet.
        // Avoid killing the current process by returning a zero pid.
        let pid = unsafe { libc::tcgetpgrp(self.handle) };
        if pid > 0 {
            return Some(Pid::from_u32(pid as u32));
        }

        if self.fallback_pid > 0 {
            return Some(Pid::from_u32(self.fallback_pid));
        }

        None
    }
}

#[cfg(windows)]
impl ProcessIdGetter {
    fn pid(&self) -> Option<Pid> {
        let pid = unsafe { GetProcessId(HANDLE(self.handle as _)) };
        // the GetProcessId may fail and returns zero, which will lead to a stack overflow issue
        if pid == 0 {
            // in the builder process, there is a small chance, almost negligible,
            // that this value could be zero, which means child_watcher returns None,
            // GetProcessId returns 0.
            if self.fallback_pid == 0 {
                return None;
            }
            return Some(Pid::from_u32(self.fallback_pid));
        }
        Some(Pid::from_u32(pid))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProcessInfo {
    pub(crate) name: String,
    pub(crate) cwd: PathBuf,
    pub(crate) argv: Vec<String>,
    /// The `AGENT_PROFILE` environment variable: an optional convention for agent
    /// launchers (shell functions or scripts wrapping `codex`, `claude` or `opencode`)
    /// to name themselves, such as `claude-work`, so a restored terminal resumes
    /// through the launcher.
    pub(crate) agent_profile: Option<String>,
    /// Where the agent CLI keeps its login and conversations, when its environment
    /// says (`CODEX_HOME`, `CLAUDE_CONFIG_DIR`), as `(variable, folder)` pairs.
    pub(crate) agent_dirs: Vec<(String, String)>,
    /// The foreground process is the terminal's shell itself: nothing runs in it.
    pub(crate) shell_in_foreground: bool,
    /// The conversation of the Codex or Claude Code CLI in the foreground, if found.
    pub(crate) agent_session: Option<String>,
}

/// Fetches Zed-relevant Pseudo-Terminal (PTY) process information
pub(crate) struct PtyProcessInfo {
    system: RwLock<System>,
    refresh_kind: ProcessRefreshKind,
    pid_getter: ProcessIdGetter,
    last_foreground_pid: Mutex<Option<Pid>>,
    pub(crate) current: RwLock<Option<ProcessInfo>>,
    task: Mutex<Option<Task<()>>>,
    /// Output arrived while `task` was checking: check again after it, or the
    /// last change (a command ending, the shell back in the foreground) is
    /// missed until the terminal prints something else.
    check_again: std::sync::atomic::AtomicBool,
    /// The conversation found for a new Codex or OpenCode CLI, and its process.
    found_session: Mutex<Option<(Pid, String)>>,
}

impl PtyProcessInfo {
    pub(crate) fn new(pid_getter: ProcessIdGetter) -> PtyProcessInfo {
        // Task enumeration is on by default and would retain a `Process` entry
        // per thread, each pinning an open `/proc/<pid>/task/<tid>/stat` handle
        // on Linux (#58651).
        let process_refresh_kind = ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_exe(UpdateKind::Always)
            .with_environ(UpdateKind::OnlyIfNotSet)
            .without_tasks();
        // `System::new_with_specifics` with a process refresh kind would
        // snapshot every process on the machine into this terminal's `System`,
        // retaining one open procfs handle per process for the lifetime of the
        // terminal (#58651). Refresh only the spawned child so that
        // `kill_child_process` works before the first foreground refresh.
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid_getter.fallback_pid()]),
            true,
            process_refresh_kind,
        );

        PtyProcessInfo {
            system: RwLock::new(system),
            refresh_kind: process_refresh_kind,
            pid_getter,
            last_foreground_pid: Mutex::new(None),
            current: RwLock::new(None),
            task: Mutex::new(None),
            check_again: std::sync::atomic::AtomicBool::new(false),
            found_session: Mutex::new(None),
        }
    }

    pub(crate) fn pid_getter(&self) -> &ProcessIdGetter {
        &self.pid_getter
    }

    fn refresh(&self) -> Option<MappedRwLockReadGuard<'_, Process>> {
        let pid = self.pid_getter.pid()?;
        let fallback_pid = self.pid_getter.fallback_pid();
        let mut system = self.system.write();
        // sysinfo never evicts processes that are absent from the refreshed pid
        // set, so entries for former foreground processes (each pinning an open
        // `/proc/<pid>/stat` handle on Linux) would otherwise accumulate for as
        // long as this terminal lives (#58651). Rebuild the `System` whenever
        // the foreground process changes to keep the map bounded.
        if self.last_foreground_pid.lock().replace(pid) != Some(pid) {
            *system = System::new();
        }
        let pids = [pid, fallback_pid];
        let pids = if pid == fallback_pid {
            &pids[..1]
        } else {
            &pids[..]
        };
        system.refresh_processes_specifics(ProcessesToUpdate::Some(pids), true, self.refresh_kind);
        drop(system);
        RwLockReadGuard::try_map(self.system.read(), |system| system.process(pid)).ok()
    }

    fn get_child(&self) -> Option<MappedRwLockReadGuard<'_, Process>> {
        let pid = self.pid_getter.fallback_pid();
        RwLockReadGuard::try_map(self.system.read(), |system| system.process(pid)).ok()
    }

    #[cfg(unix)]
    pub(crate) fn kill_current_process(&self) -> bool {
        let Some(pid) = self.pid_getter.pid() else {
            return false;
        };
        unsafe { libc::killpg(pid.as_u32() as i32, libc::SIGKILL) == 0 }
    }

    #[cfg(not(unix))]
    pub(crate) fn kill_current_process(&self) -> bool {
        self.refresh().is_some_and(|process| process.kill())
    }

    pub(crate) fn kill_child_process(&self) -> bool {
        self.get_child().is_some_and(|process| process.kill())
    }

    #[cfg(unix)]
    pub(crate) fn terminate_child_process(&self) -> bool {
        let pid = self.pid_getter.fallback_pid();
        unsafe { libc::killpg(pid.as_u32() as i32, libc::SIGTERM) == 0 }
    }

    #[cfg(not(unix))]
    pub(crate) fn terminate_child_process(&self) -> bool {
        false
    }

    fn load(&self) -> Option<ProcessInfo> {
        let process = self.refresh()?;
        let cwd = process.cwd().map_or(PathBuf::new(), |p| p.to_owned());
        let argv: Vec<String> = process
            .cmd()
            .iter()
            .filter_map(|s| s.to_str().map(ToOwned::to_owned))
            .collect();
        let environment = |name: &str| {
            process.environ().iter().find_map(|variable| {
                variable
                    .to_str()?
                    .strip_prefix(name)?
                    .strip_prefix('=')
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
            })
        };

        let program = argv
            .first()
            .and_then(|program| Path::new(program).file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        // Codex's `-c` sets a config value; only Claude Code and OpenCode use it to continue.
        let resume_flags: &[&str] = match program {
            "codex" => &["resume"],
            _ => &["--resume", "-r", "--session", "-s", "--continue", "-c"],
        };
        let resumed = resume_flags
            .iter()
            .any(|flag| argv.iter().any(|argument| argument == flag));
        // The conversation a new Codex or OpenCode started never changes once
        // found, and finding it reads files: keep it. Until then, and for a
        // resumed one (known only once it is written to), look on every refresh.
        let mut found = self.found_session.lock();
        let agent_session = match &*found {
            Some((pid, session)) if *pid == process.pid() => Some(session.clone()),
            _ => {
                let session = match program {
                    "codex" => codex_session(
                        environment("CODEX_HOME")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| util::paths::home_dir().join(".codex")),
                        &argv,
                        &cwd,
                        process.start_time(),
                    ),
                    "claude" => claude_session(
                        environment("CLAUDE_CONFIG_DIR")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| util::paths::home_dir().join(".claude")),
                        process.pid().as_u32(),
                    ),
                    "opencode" => opencode_session(
                        environment("XDG_DATA_HOME")
                            .map(PathBuf::from)
                            .unwrap_or_else(|| util::paths::home_dir().join(".local/share")),
                        &argv,
                        &cwd,
                        process.start_time(),
                    ),
                    _ => None,
                };
                *found = session
                    .clone()
                    .filter(|_| matches!(program, "codex" | "opencode") && !resumed)
                    .map(|session| (process.pid(), session));
                session
            }
        };
        drop(found);

        let info = ProcessInfo {
            name: process.name().to_str()?.to_owned(),
            agent_profile: environment("AGENT_PROFILE"),
            agent_dirs: ["CODEX_HOME", "CLAUDE_CONFIG_DIR"]
                .into_iter()
                .filter_map(|name| Some((name.to_string(), environment(name)?)))
                .collect(),
            shell_in_foreground: process.pid() == self.pid_getter.fallback_pid(),
            agent_session,
            cwd,
            argv,
        };
        *self.current.write() = Some(info.clone());
        Some(info)
    }

    #[cfg(all(test, unix))]
    pub(crate) fn load_for_test(&self) -> Option<ProcessInfo> {
        self.load()
    }

    /// Updates the cached process info, emitting a [`Event::TitleChanged`] event if the Zed-relevant info has changed
    pub(crate) fn emit_title_changed_if_changed(self: &Arc<Self>, cx: &mut Context<'_, Terminal>) {
        if self.task.lock().is_some() {
            self.check_again
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        }
        let this = self.clone();
        let change_task = cx.background_executor().spawn(async move {
            let previous = this.current.read().clone();
            let current = this.load();
            let has_changed = match (previous.as_ref(), current.as_ref()) {
                (None, None) => false,
                (Some(prev), Some(now)) => prev.cwd != now.cwd || prev.name != now.name,
                _ => true,
            };
            if has_changed {
                *this.current.write() = current.clone();
            }
            let changed_cwd = match (previous.as_ref(), current.as_ref()) {
                (Some(prev), Some(now)) if prev.cwd != now.cwd => Some(now.cwd.clone()),
                (None, Some(now)) => Some(now.cwd.clone()),
                _ => None,
            };
            (has_changed, changed_cwd)
        });
        let this = Arc::downgrade(self);
        *self.task.lock() = Some(cx.spawn(async move |term, cx| {
            let (has_changed, new_cwd) = change_task.await;
            term.update(cx, |terminal, cx| {
                if has_changed {
                    if let Some(cwd) = new_cwd {
                        terminal.record_cwd_change(cwd);
                    }
                    cx.emit(Event::TitleChanged);
                }
                if let Some(this) = this.upgrade() {
                    this.task.lock().take();
                    if this
                        .check_again
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                    {
                        this.emit_title_changed_if_changed(cx);
                    }
                }
            })
            .ok();
        }));
    }

    pub(crate) fn pid(&self) -> Option<Pid> {
        self.pid_getter.pid()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Regression test for <https://github.com/zed-industries/zed/issues/58651>:
    /// on Linux, sysinfo keeps an open `/proc/<pid>/stat` handle for every
    /// `Process` entry retained in a `System`, and never evicts entries that are
    /// absent from the refreshed pid set. The per-terminal `System` must
    /// therefore not snapshot every process on the machine, nor accumulate an
    /// entry per foreground process that has ever run in this terminal.
    #[test]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test needs real short-lived child processes and may block"
    )]
    fn process_map_stays_bounded() {
        let mut info = PtyProcessInfo::new(ProcessIdGetter::new(-1, std::process::id()));
        assert!(
            info.get_child().is_some(),
            "the spawned child must be inspectable for kill_child_process \
             before the first foreground refresh"
        );
        assert!(info.load_for_test().is_some());
        let initial_len = info.system.read().processes().len();
        assert!(
            initial_len <= 2,
            "creating a terminal retained {initial_len} process entries"
        );

        for _ in 0..3 {
            let mut child = std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("failed to spawn child process");
            info.pid_getter = ProcessIdGetter::new(-1, child.id());
            assert!(info.load_for_test().is_some());
            child.kill().expect("failed to kill child process");
            child.wait().expect("failed to wait for child process");
        }

        let churned_len = info.system.read().processes().len();
        assert!(
            churned_len <= 2,
            "foreground process churn retained {churned_len} process entries"
        );
    }
}

/// Claude Code records each running CLI's conversation in
/// `<config dir>/sessions/<pid>.json`, from its start. The conversation itself,
/// `<config dir>/projects/<folder>/<id>.jsonl`, exists only from the first message:
/// until then there is nothing to resume.
fn claude_session(config_dir: PathBuf, pid: u32) -> Option<String> {
    let record = std::fs::read(config_dir.join("sessions").join(format!("{pid}.json"))).ok()?;
    let record: serde_json::Value = serde_json::from_slice(&record).ok()?;
    let session = record.get("sessionId")?.as_str()?;
    let transcript = format!("{session}.jsonl");
    std::fs::read_dir(config_dir.join("projects"))
        .ok()?
        .flatten()
        .any(|folder| folder.path().join(&transcript).exists())
        .then(|| session.to_owned())
}

/// The conversation a Codex CLI is in. `codex resume <id>` names it. Otherwise
/// it is found among Codex's files, `<CODEX_HOME>/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`:
/// Codex writes one from its first message on, and records the folder and the
/// start time of the conversation in its first line.
fn codex_session(
    codex_home: PathBuf,
    argv: &[String],
    cwd: &Path,
    process_start: u64,
) -> Option<String> {
    if let Some(position) = argv.iter().position(|argument| argument == "resume")
        && let Some(id) = argv.get(position + 1)
        && !id.starts_with('-')
    {
        return Some(id.clone());
    }

    // Every conversation file, the most recently written first.
    let entries = |dir: &Path| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
    };
    let mut files = entries(&codex_home.join("sessions"))
        .into_iter()
        .flat_map(|year| entries(&year))
        .flat_map(|month| entries(&month))
        .flat_map(|day| entries(&day))
        .filter_map(|file| Some((file.metadata().ok()?.modified().ok()?, file)))
        .collect::<Vec<_>>();
    files.sort_by(|(a, _), (b, _)| b.cmp(a));
    // A resumed conversation (`resume --last`, or picked from the list) can be of
    // any age, and is written again only once it gets a message. `--last` takes
    // the newest in the folder; after a message, the picked one is the newest.
    let resumed = argv.iter().any(|argument| argument == "resume");
    // Otherwise, the conversation this process started (within seconds of it).
    let after_start = SystemTime::UNIX_EPOCH + Duration::from_secs(process_start);
    files
        .iter()
        .take_while(|(modified, _)| resumed || *modified >= after_start)
        .find_map(|(_, file)| {
            let (id, folder, started) = codex_session_meta(file)?;
            (folder == cwd && (resumed || started.abs_diff(process_start) <= 15)).then_some(id)
        })
}

/// The session an OpenCode CLI is in. `--session <id>` names it. `--continue`
/// takes the one last used in the folder. Otherwise it is the first session in
/// the folder created after the process started: OpenCode creates it at the
/// first message. Sessions are in `<XDG_DATA_HOME>/opencode/opencode.db`,
/// table `session_v2`; sub-agent sessions have a `parent_id`.
fn opencode_session(
    data_home: PathBuf,
    argv: &[String],
    cwd: &Path,
    process_start: u64,
) -> Option<String> {
    if let Some(position) = argv
        .iter()
        .position(|argument| argument == "--session" || argument == "-s")
        && let Some(id) = argv.get(position + 1)
    {
        return Some(id.clone());
    }
    let database = data_home.join("opencode").join("opencode.db");
    let connection = sqlez::connection::Connection::open_read_only(database.to_str()?).ok()?;
    let folder = cwd.to_str()?;
    if argv
        .iter()
        .any(|argument| argument == "--continue" || argument == "-c")
    {
        return connection
            .select_row_bound::<&str, String>(
                "SELECT id FROM session_v2 WHERE directory = ? AND parent_id IS NULL \
                 ORDER BY time_updated DESC LIMIT 1",
            )
            .ok()?(folder)
        .ok()?;
    }
    // Times are in milliseconds; allow for the clock granularity of the start time.
    let started_after = i64::try_from(process_start).ok()?.saturating_sub(2) * 1000;
    connection
        .select_row_bound::<(&str, i64), String>(
            "SELECT id FROM session_v2 WHERE directory = ? AND parent_id IS NULL \
             AND time_created >= ? ORDER BY time_created LIMIT 1",
        )
        .ok()?((folder, started_after))
    .ok()?
}

/// The id, folder and start time (seconds since the epoch) in a Codex conversation file.
fn codex_session_meta(file: &Path) -> Option<(String, PathBuf, u64)> {
    use std::io::BufRead as _;
    let mut first_line = String::new();
    std::io::BufReader::new(std::fs::File::open(file).ok()?)
        .read_line(&mut first_line)
        .ok()?;
    let meta: serde_json::Value = serde_json::from_str(&first_line).ok()?;
    let payload = meta.get("payload")?;
    Some((
        payload.get("id")?.as_str()?.to_owned(),
        PathBuf::from(payload.get("cwd")?.as_str()?),
        utc_seconds(payload.get("timestamp")?.as_str()?)?,
    ))
}

/// Seconds since the epoch of a UTC time such as `2026-12-13T14:04:44.160Z`.
fn utc_seconds(time: &str) -> Option<u64> {
    let number = |range: std::ops::Range<usize>| time.get(range)?.parse::<i64>().ok();
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
    // Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

#[cfg(test)]
mod resume_tests {
    use super::*;
    use std::fs;

    fn args(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn utc_seconds_reads_codex_timestamps() {
        assert_eq!(utc_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(utc_seconds("2000-01-01T00:00:00.000Z"), Some(946_684_800));
        assert_eq!(utc_seconds("2024-02-29T12:30:15.5Z"), Some(1_709_209_815));
        assert_eq!(utc_seconds("not a time"), None);
    }

    /// Writes a Codex conversation file the way Codex lays them out.
    fn write_codex_conversation(home: &Path, id: &str, folder: &Path, timestamp: &str) {
        let day = home.join("sessions/2026/01/02");
        fs::create_dir_all(&day).unwrap();
        let first_line = serde_json::json!({
            "type": "session_meta",
            "payload": { "id": id, "cwd": folder, "timestamp": timestamp },
        });
        fs::write(
            day.join(format!("rollout-2026-01-02T03-04-05-{id}.jsonl")),
            format!("{first_line}\n"),
        )
        .unwrap();
    }

    #[test]
    fn codex_resume_with_an_id_names_the_conversation() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            codex_session(
                home.path().into(),
                &args("codex resume abc-123"),
                Path::new("/work"),
                0
            ),
            Some("abc-123".into())
        );
    }

    #[test]
    fn a_new_codex_finds_the_conversation_it_started_in_its_folder() {
        let home = tempfile::tempdir().unwrap();
        let started = "2026-01-02T03:04:05.000Z";
        let process_start = utc_seconds(started).unwrap() - 3;
        let folder = Path::new("/work/project");
        write_codex_conversation(home.path(), "mine", folder, started);
        write_codex_conversation(
            home.path(),
            "other-folder",
            Path::new("/elsewhere"),
            started,
        );

        assert_eq!(
            codex_session(home.path().into(), &args("codex"), folder, process_start),
            Some("mine".into())
        );
        // A conversation started long before this process is someone else's.
        assert_eq!(
            codex_session(
                home.path().into(),
                &args("codex"),
                folder,
                process_start - 600
            ),
            None
        );
        // No conversation yet in a folder: nothing to resume.
        assert_eq!(
            codex_session(
                home.path().into(),
                &args("codex"),
                Path::new("/new"),
                process_start
            ),
            None
        );
    }

    #[test]
    fn a_resumed_codex_takes_the_newest_conversation_in_its_folder_of_any_age() {
        let home = tempfile::tempdir().unwrap();
        let folder = Path::new("/work/project");
        write_codex_conversation(home.path(), "old", folder, "2020-05-05T05:05:05.000Z");
        assert_eq!(
            codex_session(
                home.path().into(),
                &args("codex resume --last"),
                folder,
                utc_seconds("2026-01-02T00:00:00Z").unwrap()
            ),
            Some("old".into())
        );
    }

    #[test]
    fn claude_session_is_resumable_only_once_its_transcript_exists() {
        let config = tempfile::tempdir().unwrap();
        fs::create_dir_all(config.path().join("sessions")).unwrap();
        fs::write(
            config.path().join("sessions/4242.json"),
            r#"{"pid":4242,"sessionId":"conv-1","cwd":"/work"}"#,
        )
        .unwrap();
        assert_eq!(claude_session(config.path().into(), 4242), None);

        let filed_under = config.path().join("projects/-work");
        fs::create_dir_all(&filed_under).unwrap();
        fs::write(filed_under.join("conv-1.jsonl"), "{}\n").unwrap();
        assert_eq!(
            claude_session(config.path().into(), 4242),
            Some("conv-1".into())
        );
        assert_eq!(claude_session(config.path().into(), 1), None);
    }

    #[test]
    fn opencode_session_from_arguments_or_its_database() {
        let data = tempfile::tempdir().unwrap();
        assert_eq!(
            opencode_session(
                data.path().into(),
                &args("opencode --session ses_1"),
                Path::new("/work"),
                0
            ),
            Some("ses_1".into())
        );

        let database = data.path().join("opencode/opencode.db");
        fs::create_dir_all(database.parent().unwrap()).unwrap();
        let connection = sqlez::connection::Connection::open_file(&database.to_string_lossy());
        for statement in [
            "CREATE TABLE session_v2 (id TEXT, directory TEXT, parent_id TEXT, \
             time_created INTEGER, time_updated INTEGER)",
            "INSERT INTO session_v2 VALUES
               ('before', '/work', NULL, 1000000, 9000000),
               ('sub-agent', '/work', 'mine', 2000000, 2000000),
               ('mine', '/work', NULL, 2001000, 2001000),
               ('elsewhere', '/other', NULL, 2000500, 9999999)",
        ] {
            connection.exec(statement).unwrap()().unwrap();
        }

        // Started at 2000 s: its session is the first one in its folder made
        // after that, not a sub-agent's.
        assert_eq!(
            opencode_session(
                data.path().into(),
                &args("opencode"),
                Path::new("/work"),
                2000
            ),
            Some("mine".into())
        );
        // `--continue` takes the one last used in the folder.
        assert_eq!(
            opencode_session(
                data.path().into(),
                &args("opencode --continue"),
                Path::new("/work"),
                2000
            ),
            Some("before".into())
        );
    }
}
