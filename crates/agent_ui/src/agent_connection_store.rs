use std::{
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};

use acp_thread::{AgentConnection, LoadError};
use agent_servers::{AcpConnection, AcpDebugMessage, AcpV2Connection};
use agent_servers::{AgentServer, AgentServerDelegate};
use anyhow::Result;
use chrono::{DateTime, Utc};
use collections::HashMap;
use futures::{FutureExt, future::Shared};
use gpui::{App, AppContext, Context, Entity, EventEmitter, SharedString, Subscription, Task};

use project::agent_server_store::{AllAgentServersSettings, CustomAgentServerSettings};
use project::{AgentId, AgentServerStore, AgentServersUpdated, Project};
use settings::SettingsStore;
use ui::IconName;
use watch::Receiver;

use crate::Agent;

pub enum AgentConnectionEntry {
    Connecting {
        connect_task: Shared<Task<Result<AgentConnectedState, LoadError>>>,
    },
    Connected(AgentConnectedState),
    Error {
        error: LoadError,
    },
}

#[derive(Clone)]
pub struct AgentConnectedState {
    pub connection: Rc<dyn AgentConnection>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
}

impl AgentConnectionEntry {
    pub fn wait_for_connection(&self) -> Shared<Task<Result<AgentConnectedState, LoadError>>> {
        match self {
            AgentConnectionEntry::Connecting { connect_task } => connect_task.clone(),
            AgentConnectionEntry::Connected(state) => Task::ready(Ok(state.clone())).shared(),
            AgentConnectionEntry::Error { error } => Task::ready(Err(error.clone())).shared(),
        }
    }

    pub fn status(&self) -> AgentConnectionStatus {
        match self {
            AgentConnectionEntry::Connecting { .. } => AgentConnectionStatus::Connecting,
            AgentConnectionEntry::Connected(_) => AgentConnectionStatus::Connected,
            AgentConnectionEntry::Error { .. } => AgentConnectionStatus::Disconnected,
        }
    }
}

pub enum AgentConnectionEntryEvent {
    NewVersionAvailable(SharedString),
    LoadingStatusChanged(Option<SharedString>),
}

impl EventEmitter<AgentConnectionEntryEvent> for AgentConnectionEntry {}

#[derive(Clone)]
pub struct ActiveAcpConnection {
    pub agent_id: project::AgentId,
    pub connection: Rc<dyn AgentConnection>,
}

impl ActiveAcpConnection {
    pub fn subscribe_debug_messages(
        &self,
    ) -> Option<(
        Vec<AcpDebugMessage>,
        async_channel::Receiver<AcpDebugMessage>,
    )> {
        if let Some(connection) = self.connection.clone().downcast::<AcpConnection>() {
            Some(connection.subscribe_debug_messages())
        } else {
            self.connection
                .clone()
                .downcast::<AcpV2Connection>()
                .map(|connection| connection.subscribe_debug_messages())
        }
    }
}

/// An agent's process, per folder whose shell environment it runs with: the
/// folder of the threads it serves, or the project's first folder when it was
/// started. A thread keeps its folder, so it keeps that folder's PATH and tools.
type ConnectionKey = (Agent, Option<Arc<Path>>);

pub struct AgentConnectionStore {
    project: Entity<Project>,
    entries: HashMap<ConnectionKey, Entity<AgentConnectionEntry>>,
    owned_connections: Vec<Weak<dyn AgentConnection>>,
    shutdown: Option<watch::Sender<()>>,
    _subscriptions: Vec<Subscription>,
}

impl AgentConnectionStore {
    pub fn new(project: Entity<Project>, cx: &mut Context<Self>) -> Self {
        let agent_server_store = project.read(cx).agent_server_store().clone();
        let subscription = cx.subscribe(&agent_server_store, Self::handle_agent_servers_updated);
        let (shutdown, _) = watch::channel(());
        cx.on_release(|this, _| this.shutdown_connections())
            .detach();
        let quit = cx.on_app_quit(|this, _| {
            this.shutdown_connections();
            async {}
        });
        Self {
            project,
            entries: HashMap::default(),
            owned_connections: Vec::new(),
            shutdown: Some(shutdown),
            _subscriptions: vec![subscription, quit],
        }
    }

    fn shutdown_connections(&mut self) {
        drop(self.shutdown.take());
        // Cache replacement must not hide a connection retained by an older view or receipt.
        for connection in self
            .owned_connections
            .drain(..)
            .filter_map(|owner| owner.upgrade())
        {
            connection.shutdown();
        }
    }

    /// Stops the agent servers no open thread uses. They start again when a
    /// thread needs them. `in_use` has each open thread's agent and, once it is
    /// connected, its connection: an agent can have one for each folder.
    pub fn stop_unused_connections(
        &mut self,
        in_use: &[(Agent, Option<Rc<dyn AgentConnection>>)],
        cx: &mut Context<Self>,
    ) {
        self.entries
            .retain(|(agent, _), entry| match entry.read(cx) {
                AgentConnectionEntry::Connected(state)
                    if !in_use.iter().any(|(used, connection)| {
                        used == agent
                            && connection
                                .as_ref()
                                .is_none_or(|used| Rc::ptr_eq(used, &state.connection))
                    }) =>
                {
                    state.connection.shutdown();
                    false
                }
                _ => true,
            });
        cx.notify();
    }

    pub fn project(&self) -> &Entity<Project> {
        &self.project
    }

    /// The folder whose environment the agent's process runs with: the given
    /// one, or the project's first folder. Zed's own agent runs inside Zed, so
    /// it has one process for all folders.
    fn environment_dir(
        &self,
        agent: &Agent,
        environment_dir: Option<Arc<Path>>,
        cx: &App,
    ) -> Option<Arc<Path>> {
        if *agent == Agent::NativeAgent {
            return None;
        }
        environment_dir.or_else(|| {
            self.project
                .read(cx)
                .default_path_list(cx)
                .paths()
                .first()
                .map(|path| Arc::from(path.as_path()))
        })
    }

    /// The agent's process for the project's first folder, or else any of its
    /// processes.
    pub fn entry(&self, key: &Agent, cx: &App) -> Option<&Entity<AgentConnectionEntry>> {
        let default_key = (key.clone(), self.environment_dir(key, None, cx));
        self.entries.get(&default_key).or_else(|| {
            self.entries
                .iter()
                .find(|((agent, _), _)| agent == key)
                .map(|(_, entry)| entry)
        })
    }

    pub fn connection_status(&self, key: &Agent, cx: &App) -> AgentConnectionStatus {
        self.entry(key, cx)
            .map(|entry| entry.read(cx).status())
            .unwrap_or(AgentConnectionStatus::Disconnected)
    }

    pub fn agent_version(&self, key: &Agent, cx: &App) -> Option<SharedString> {
        match self.entry(key, cx)?.read(cx) {
            AgentConnectionEntry::Connected(state) => state.connection.agent_version(),
            AgentConnectionEntry::Connecting { .. } | AgentConnectionEntry::Error { .. } => None,
        }
    }

    pub fn active_acp_connections(&self, cx: &App) -> Vec<ActiveAcpConnection> {
        self.entries
            .values()
            .filter_map(|entry| match entry.read(cx) {
                AgentConnectionEntry::Connected(state) => {
                    let connection = state.connection.clone();
                    let concrete = connection.clone().into_any();
                    (concrete.is::<AcpConnection>() || concrete.is::<AcpV2Connection>()).then(
                        || ActiveAcpConnection {
                            agent_id: connection.agent_id(),
                            connection,
                        },
                    )
                }
                AgentConnectionEntry::Connecting { .. } | AgentConnectionEntry::Error { .. } => {
                    None
                }
            })
            .collect()
    }

    pub fn restart_connection(
        &mut self,
        key: Agent,
        server: Rc<dyn AgentServer>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentConnectionEntry> {
        let connection_key = (key.clone(), self.environment_dir(&key, None, cx));
        if let Some(entry) = self.entries.get(&connection_key) {
            if matches!(entry.read(cx), AgentConnectionEntry::Connecting { .. }) {
                return entry.clone();
            }
        }

        self.entries.remove(&connection_key);
        self.request_connection(key, server, cx)
    }

    pub fn request_connection(
        &mut self,
        key: Agent,
        server: Rc<dyn AgentServer>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentConnectionEntry> {
        self.request_connection_in(key, None, server, cx)
    }

    /// The agent's process running with the shell environment of
    /// `environment_dir`, started if there is none yet.
    pub fn request_connection_in(
        &mut self,
        agent: Agent,
        environment_dir: Option<Arc<Path>>,
        server: Rc<dyn AgentServer>,
        cx: &mut Context<Self>,
    ) -> Entity<AgentConnectionEntry> {
        let environment_dir = self.environment_dir(&agent, environment_dir, cx);
        let key = (agent, environment_dir.clone());
        if let Some(entry) = self.entries.get(&key) {
            return entry.clone();
        }

        let (mut new_version_rx, mut loading_status_rx, connect_task) =
            self.start_connection(server, environment_dir, cx);
        let connect_task = connect_task.shared();

        let entry = cx.new(|_cx| AgentConnectionEntry::Connecting {
            connect_task: connect_task.clone(),
        });

        self.entries.insert(key.clone(), entry.clone());
        cx.notify();

        cx.spawn({
            let key = key.clone();
            let entry = entry.downgrade();
            async move |this, cx| match connect_task.await {
                Ok(connected_state) => {
                    this.update(cx, move |this, cx| {
                        if this.entries.get(&key) != entry.upgrade().as_ref() {
                            return;
                        }

                        entry
                            .update(cx, move |entry, cx| {
                                if let AgentConnectionEntry::Connecting { .. } = entry {
                                    *entry = AgentConnectionEntry::Connected(connected_state);
                                    cx.notify();
                                }
                            })
                            .ok();
                        cx.notify();
                    })
                    .ok();
                }
                Err(error) => {
                    this.update(cx, move |this, cx| {
                        if this.entries.get(&key) != entry.upgrade().as_ref() {
                            return;
                        }

                        entry
                            .update(cx, move |entry, cx| {
                                if let AgentConnectionEntry::Connecting { .. } = entry {
                                    *entry = AgentConnectionEntry::Error { error };
                                    cx.notify();
                                }
                            })
                            .ok();
                        this.entries.remove(&key);
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();

        cx.spawn({
            let key = key.clone();
            let entry = entry.downgrade();
            async move |this, cx| {
                while let Ok(version) = new_version_rx.recv().await {
                    let Some(version) = version else {
                        continue;
                    };

                    this.update(cx, move |this, cx| {
                        if this.entries.get(&key) != entry.upgrade().as_ref() {
                            return;
                        }

                        entry
                            .update(cx, move |_entry, cx| {
                                cx.emit(AgentConnectionEntryEvent::NewVersionAvailable(
                                    version.into(),
                                ));
                            })
                            .ok();
                        this.entries.remove(&key);
                        cx.notify();
                    })
                    .ok();
                    break;
                }
            }
        })
        .detach();

        cx.spawn({
            let entry = entry.downgrade();
            async move |this, cx| {
                while let Ok(status) = loading_status_rx.recv().await {
                    let status = status.map(SharedString::from);
                    let key = key.clone();
                    let entry = entry.clone();
                    this.update(cx, move |this, cx| {
                        if this.entries.get(&key) != entry.upgrade().as_ref() {
                            return;
                        }

                        entry
                            .update(cx, move |_entry, cx| {
                                cx.emit(AgentConnectionEntryEvent::LoadingStatusChanged(status));
                            })
                            .ok();
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();

        entry
    }

    fn handle_agent_servers_updated(
        &mut self,
        store: Entity<AgentServerStore>,
        _: &AgentServersUpdated,
        cx: &mut Context<Self>,
    ) {
        let store = store.read(cx);
        self.entries.retain(|(key, _), _| match key {
            Agent::NativeAgent => true,
            Agent::Custom { id } => store.external_agents.contains_key(id),
            #[cfg(any(test, feature = "test-support"))]
            Agent::Stub => true,
        });
        cx.notify();
    }

    fn start_connection(
        &self,
        server: Rc<dyn AgentServer>,
        environment_dir: Option<Arc<Path>>,
        cx: &mut Context<Self>,
    ) -> (
        Receiver<Option<String>>,
        Receiver<Option<String>>,
        Task<Result<AgentConnectedState, LoadError>>,
    ) {
        let (new_version_tx, new_version_rx) = watch::channel::<Option<String>>(None);
        let (loading_status_tx, loading_status_rx) = watch::channel::<Option<String>>(None);

        let agent_server_store = self.project.read(cx).agent_server_store().clone();
        let delegate = AgentServerDelegate::new(
            agent_server_store,
            Some(new_version_tx),
            Some(loading_status_tx),
        )
        .with_environment_dir(environment_dir);

        let shutdown = self.shutdown.as_ref().map(watch::Sender::receiver);
        let connect_task =
            shutdown.map(|shutdown| (server.connect(delegate, self.project.clone(), cx), shutdown));
        let connect_task = cx.spawn(async move |this, cx| {
            let owner_released = || LoadError::Other("Agent connection owner was released".into());
            let Some((connect_task, mut shutdown)) = connect_task else {
                return Err(owner_released());
            };
            let stopped = shutdown.changed();
            futures::pin_mut!(stopped);
            let result = match futures::future::select(connect_task, stopped).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(_) => return Err(owner_released()),
            };
            let connection = result.map_err(|error| match error.downcast::<LoadError>() {
                Ok(error) => error,
                Err(error) => LoadError::Other(error.to_string().into()),
            })?;
            let registered = this
                .update(cx, |this, _| {
                    if this.shutdown.is_none() {
                        return false;
                    }
                    this.owned_connections
                        .retain(|connection| connection.strong_count() > 0);
                    this.owned_connections.push(Rc::downgrade(&connection));
                    true
                })
                .is_ok_and(|registered| registered);
            if !registered {
                connection.shutdown();
                return Err(owner_released());
            }
            Ok(AgentConnectedState { connection })
        });
        (new_version_rx, loading_status_rx, connect_task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation_view::tests::{StubAgentServer, init_test};
    use acp_thread::StubAgentConnection;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use std::{
        any::Any,
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    #[gpui::test]
    async fn test_connection_owner_shutdown_includes_replaced_connections(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", serde_json::json!({})).await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        for quitting in [false, true] {
            let store = cx.new(|cx| AgentConnectionStore::new(project.clone(), cx));
            let original = StubAgentConnection::new();
            let replacement = StubAgentConnection::new();
            let entry = store.update(cx, |store, cx| {
                store.request_connection(
                    Agent::Stub,
                    Rc::new(StubAgentServer::new(original.clone())),
                    cx,
                )
            });
            let observer = entry.read_with(cx, |entry, _| entry.wait_for_connection());
            let connected = observer.await.expect("connected");
            cx.run_until_parked();
            let other_view = connected.clone();
            drop(connected);
            assert_eq!(
                original.shutdown_calls(),
                0,
                "one observer is not the owner"
            );
            let replacement_entry = store.update(cx, |store, cx| {
                store.restart_connection(
                    Agent::Stub,
                    Rc::new(StubAgentServer::new(replacement.clone())),
                    cx,
                )
            });
            let connected = replacement_entry
                .read_with(cx, |entry, _| entry.wait_for_connection())
                .await
                .expect("replacement connected");
            cx.run_until_parked();
            assert_eq!(
                original.shutdown_calls(),
                0,
                "restart preserves older views"
            );
            if quitting {
                cx.update(|cx| cx.shutdown());
                assert_eq!(original.shutdown_calls(), 1);
                assert_eq!(replacement.shutdown_calls(), 1);
                let late = store.update(cx, |store, cx| {
                    store.restart_connection(
                        Agent::Stub,
                        Rc::new(StubAgentServer::new(StubAgentConnection::new())),
                        cx,
                    )
                });
                assert!(
                    late.read_with(cx, |entry, _| entry.wait_for_connection())
                        .await
                        .is_err(),
                    "an ended owner cannot start another connection"
                );
            }
            drop(store);
            cx.update(|_| ());
            cx.run_until_parked();
            assert_eq!(original.shutdown_calls(), 1);
            assert_eq!(replacement.shutdown_calls(), 1);
            assert!(original.take_close_session_calls().is_empty());
            assert!(replacement.take_close_session_calls().is_empty());
            drop(other_view);
            drop(connected);
        }
    }

    struct PendingAgentServer {
        started: Arc<AtomicBool>,
        dropped: Arc<AtomicBool>,
    }

    impl AgentServer for PendingAgentServer {
        fn logo(&self) -> ui::IconName {
            ui::IconName::ZedAgent
        }

        fn agent_id(&self) -> project::AgentId {
            "pending".into()
        }

        fn connect(
            &self,
            _delegate: AgentServerDelegate,
            _project: Entity<Project>,
            cx: &mut App,
        ) -> Task<Result<Rc<dyn AgentConnection>>> {
            let started = self.started.clone();
            let dropped = self.dropped.clone();
            cx.foreground_executor().spawn(async move {
                let _guard = util::defer(move || dropped.store(true, Ordering::SeqCst));
                started.store(true, Ordering::SeqCst);
                futures::future::pending().await
            })
        }

        fn into_any(self: Rc<Self>) -> Rc<dyn Any> {
            self
        }
    }

    #[gpui::test]
    async fn test_connection_owner_shutdown_cancels_pending_startup(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", serde_json::json!({})).await;
        let project = Project::test(fs, [Path::new("/project")], cx).await;
        for quitting in [false, true] {
            let store = cx.new(|cx| AgentConnectionStore::new(project.clone(), cx));
            let started = Arc::new(AtomicBool::new(false));
            let dropped = Arc::new(AtomicBool::new(false));
            let entry = store.update(cx, |store, cx| {
                store.request_connection(
                    Agent::Stub,
                    Rc::new(PendingAgentServer {
                        started: started.clone(),
                        dropped: dropped.clone(),
                    }),
                    cx,
                )
            });
            let pending = entry.read_with(cx, |entry, _| entry.wait_for_connection());
            cx.run_until_parked();
            assert!(started.load(Ordering::SeqCst));
            if quitting {
                cx.update(|cx| cx.shutdown());
            } else {
                drop(store);
                cx.update(|_| ());
            }
            assert!(pending.await.is_err());
            cx.run_until_parked();
            assert!(dropped.load(Ordering::SeqCst));
        }
        let store = cx.new(|cx| AgentConnectionStore::new(project.clone(), cx));
        let connection = StubAgentConnection::new();
        let entry = store.update(cx, |store, cx| {
            store.request_connection(
                Agent::Stub,
                Rc::new(StubAgentServer::new(connection.clone())),
                cx,
            )
        });
        let pending = entry.read_with(cx, |entry, _| entry.wait_for_connection());
        drop(store);
        cx.update(|_| ());
        assert!(
            pending.await.is_err(),
            "late success cannot outlive its owner"
        );
        assert_eq!(connection.shutdown_calls(), 1);
    }
}

/// The account an agent profile is logged in with.
pub struct AgentAccount {
    pub email: String,
    pub plan: Option<String>,
    pub organization: Option<String>,
    pub is_claude: bool,
    /// The login file it was read from.
    pub file: PathBuf,
}

/// An environment variable of an agent: from `running`, the environment of its
/// process when known (a terminal agent), else its `agent_servers` settings, else
/// Zed's own environment, which agent processes inherit.
pub fn agent_variable(
    agent: &str,
    running: &[(String, String)],
    name: &str,
    cx: &App,
) -> Option<String> {
    let from_settings = || match cx
        .global::<SettingsStore>()
        .get::<AllAgentServersSettings>(None)
        .get(agent)?
    {
        CustomAgentServerSettings::Custom { command, .. } => {
            command.env.as_ref()?.get(name).cloned()
        }
        CustomAgentServerSettings::Registry { env, .. } => env.get(name).cloned(),
    };
    running
        .iter()
        .find(|(variable, _)| variable == name)
        .map(|(_, value)| value.clone())
        .or_else(from_settings)
        .or_else(|| std::env::var(name).ok())
        .filter(|value| !value.is_empty())
}

/// The folder an agent's environment variable names, such as its `CODEX_HOME`.
pub fn agent_folder(
    agent: &str,
    running: &[(String, String)],
    name: &str,
    cx: &App,
) -> Option<PathBuf> {
    let folder = agent_variable(agent, running, name, cx)?;
    Some(match folder.strip_prefix("~/") {
        Some(rest) => util::paths::home_dir().join(rest),
        None => PathBuf::from(folder),
    })
}

/// The lock Codex holds on a conversation while a client works on it, and some
/// time after; `None` for other agents. A Codex that was killed leaves the file
/// behind, unlocked: see `is_locked`.
pub fn codex_lock(agent: &AgentId, conversation: &str, cx: &App) -> Option<PathBuf> {
    (agent_servers::agent_logo(agent, cx) == Some(IconName::AiOpenAi)).then(|| {
        agent_folder(&agent.0, &[], "CODEX_HOME", cx)
            .unwrap_or_else(|| util::paths::home_dir().join(".codex"))
            .join("thread-writer-locks")
            .join(format!("{conversation}.lock"))
    })
}

/// Whether a process holds the lock on `file`.
pub fn is_locked(file: &Path) -> bool {
    std::fs::File::open(file).is_ok_and(|file| {
        matches!(
            file.try_lock_shared(),
            Err(std::fs::TryLockError::WouldBlock)
        )
    })
}

/// Reads the account an agent is logged in with from its CLI's login file, each
/// time, so a new login shows at once: `~/.claude.json` for Claude Code,
/// `~/.codex/auth.json` for Codex, or the same files in the folder its
/// `CLAUDE_CONFIG_DIR` or `CODEX_HOME` names. That folder comes from, in order:
/// `running`, the environment of the agent's process when known (a terminal
/// agent); the agent's `agent_servers` settings; Zed's own environment.
/// `agent` is an agent server's id, or a terminal agent's launcher.
/// None for a Claude login by API key, Bedrock or Vertex, which has no account
/// to show, and for other agents.
pub fn agent_account(agent: &str, running: &[(String, String)], cx: &App) -> Option<AgentAccount> {
    let home = util::paths::home_dir();
    let variable = |name: &str| agent_variable(agent, running, name, cx);
    let folder = |name: &str| agent_folder(agent, running, name, cx);
    let read_json = |file: &Path| -> Option<serde_json::Value> {
        serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()
    };
    let text = |value: &serde_json::Value, pointer: &str| {
        value.pointer(pointer)?.as_str().map(str::to_string)
    };
    let capitalize = |word: &str| {
        let mut chars = word.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    };
    let logo = agent_cli_logo(agent, running, cx);
    if logo == Some(IconName::AiClaude) {
        let api_login = [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
        ]
        .iter()
        .any(|name| variable(name).is_some());
        if api_login {
            return None;
        }
        let file = folder("CLAUDE_CONFIG_DIR")
            .map(|dir| dir.join(".claude.json"))
            .unwrap_or_else(|| home.join(".claude.json"));
        let json = read_json(&file)?;
        let plan = text(&json, "/oauthAccount/organizationType")
            .map(|plan| capitalize(plan.strip_prefix("claude_").unwrap_or(&plan)));
        return Some(AgentAccount {
            email: text(&json, "/oauthAccount/emailAddress")?,
            plan,
            organization: text(&json, "/oauthAccount/organizationName"),
            is_claude: true,
            file,
        });
    }
    if logo == Some(IconName::AiOpenAi) {
        use base64::Engine as _;
        let file = folder("CODEX_HOME")
            .unwrap_or_else(|| home.join(".codex"))
            .join("auth.json");
        // The email is in the payload of the ChatGPT login's ID token.
        let token = text(&read_json(&file)?, "/tokens/id_token")?;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(token.split('.').nth(1)?.trim_end_matches('='))
            .ok()?;
        let claims: serde_json::Value = serde_json::from_slice(&payload).ok()?;
        return Some(AgentAccount {
            email: text(&claims, "/email")?,
            plan: text(&claims, "/https:~1~1api.openai.com~1auth/chatgpt_plan_type")
                .map(|plan| capitalize(&plan)),
            organization: None,
            is_claude: false,
            file,
        });
    }
    None
}

/// Which CLI an agent is: from the running agent's folders, else the agent
/// server's command, environment or name.
fn agent_cli_logo(agent: &str, running: &[(String, String)], cx: &App) -> Option<IconName> {
    if running.iter().any(|(name, _)| name == "CLAUDE_CONFIG_DIR") {
        Some(IconName::AiClaude)
    } else if running.iter().any(|(name, _)| name == "CODEX_HOME") {
        Some(IconName::AiOpenAi)
    } else {
        agent_servers::agent_logo(&AgentId::new(agent.to_string()), cx)
    }
}

/// When the last message of a conversation was written, as Claude or Codex
/// recorded it. Not the time of its file, which opening it changes. `agent` and
/// `running` as for [`agent_account`]. None for other agents.
pub fn last_message_time(
    agent: &str,
    running: &[(String, String)],
    session_id: &str,
    cx: &App,
) -> Task<Option<DateTime<Utc>>> {
    let folder = |variable: &str, default: &str| {
        agent_folder(agent, running, variable, cx)
            .unwrap_or_else(|| util::paths::home_dir().join(default))
    };
    // How many folders deep the conversations are.
    let (folder, depth) = match agent_cli_logo(agent, running, cx) {
        Some(IconName::AiClaude) => (folder("CLAUDE_CONFIG_DIR", ".claude").join("projects"), 1),
        Some(IconName::AiOpenAi) => (folder("CODEX_HOME", ".codex").join("sessions"), 3),
        _ => return Task::ready(None),
    };
    let file_end = format!("{session_id}.jsonl");
    cx.background_spawn(async move {
        let mut folders = vec![folder];
        for _ in 0..depth {
            folders = folders.iter().flat_map(|folder| entries(folder)).collect();
        }
        let file = folders
            .iter()
            .flat_map(|folder| entries(folder))
            .find(|file| {
                file.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(&file_end))
            })?;
        read_last_message_time(&file)
    })
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect()
}

fn read_last_message_time(file: &Path) -> Option<DateTime<Utc>> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    #[derive(serde::Deserialize)]
    struct Record {
        r#type: String,
        timestamp: DateTime<Utc>,
    }

    let mut file = std::fs::File::open(file).ok()?;
    // These files can be huge, and the last message is near the end.
    let start = file.metadata().ok()?.len().saturating_sub(1024 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut end = Vec::new();
    file.read_to_end(&mut end).ok()?;
    end.rsplit(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Record>(line).ok())
        // Claude's messages, and Codex's.
        .find(|record| {
            matches!(
                record.r#type.as_str(),
                "user" | "assistant" | "response_item"
            )
        })
        .map(|record| record.timestamp)
}

#[cfg(test)]
mod account_tests {
    use super::*;
    use crate::conversation_view::tests::init_test;
    use base64::Engine as _;
    use gpui::TestAppContext;

    #[test]
    fn test_read_last_message_time() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("conversation.jsonl");
        for (records, expected) in [
            // Claude adds records without a time when it opens one.
            (
                r#"{"type":"user","timestamp":"2026-12-27T10:00:00.000Z"}
{"type":"assistant","timestamp":"2026-12-27T10:42:00.000Z","message":{}}
{"type":"derived-from"}
"#,
                Some("2026-12-27T10:42:00Z"),
            ),
            // Codex adds its settings, with the time of opening.
            (
                r#"{"type":"response_item","timestamp":"2026-11-28T12:40:03.000Z","payload":{}}
{"type":"event_msg","timestamp":"2026-12-28T09:22:23.000Z","payload":{}}
"#,
                Some("2026-11-28T12:40:03Z"),
            ),
            ("", None),
        ] {
            std::fs::write(&file, records).unwrap();
            assert_eq!(
                read_last_message_time(&file),
                expected.map(|time| time.parse().unwrap())
            );
        }
    }

    /// The environment of a running agent, with the API-login variables set
    /// empty so the test machine's own environment doesn't count.
    fn running(folder_variable: &str, folder: &Path) -> Vec<(String, String)> {
        let mut running = vec![(
            folder_variable.to_string(),
            folder.to_string_lossy().into_owned(),
        )];
        for name in [
            "ANTHROPIC_API_KEY",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
        ] {
            running.push((name.to_string(), String::new()));
        }
        running
    }

    #[gpui::test]
    fn claude_account_comes_from_its_config_folder(cx: &mut TestAppContext) {
        init_test(cx);
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(
            folder.path().join(".claude.json"),
            serde_json::json!({
                "oauthAccount": {
                    "emailAddress": "you@example.com",
                    "organizationType": "claude_team",
                    "organizationName": "Example Org",
                }
            })
            .to_string(),
        )
        .unwrap();
        let env = running("CLAUDE_CONFIG_DIR", folder.path());
        cx.update(|cx| {
            let account = agent_account("claude-work", &env, cx).expect("an account");
            assert_eq!(account.email, "you@example.com");
            assert_eq!(account.plan.as_deref(), Some("Team"));
            assert_eq!(account.organization.as_deref(), Some("Example Org"));
            assert!(account.is_claude);
            assert_eq!(account.file, folder.path().join(".claude.json"));

            // A login by API key has no account to show.
            let mut with_key = env.clone();
            with_key.retain(|(name, _)| name != "ANTHROPIC_API_KEY");
            with_key.push(("ANTHROPIC_API_KEY".into(), "sk-test".into()));
            assert!(agent_account("claude-work", &with_key, cx).is_none());
        });
    }

    #[gpui::test]
    fn codex_account_comes_from_the_id_token_in_its_home(cx: &mut TestAppContext) {
        init_test(cx);
        let home = tempfile::tempdir().unwrap();
        let encode = |value: serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string())
        };
        let token = format!(
            "{}.{}.signature",
            encode(serde_json::json!({ "alg": "none" })),
            encode(serde_json::json!({
                "email": "you@example.com",
                "https://api.openai.com/auth": { "chatgpt_plan_type": "plus" },
            })),
        );
        std::fs::write(
            home.path().join("auth.json"),
            serde_json::json!({ "tokens": { "id_token": token } }).to_string(),
        )
        .unwrap();
        let env = running("CODEX_HOME", home.path());
        cx.update(|cx| {
            let account = agent_account("codex-work", &env, cx).expect("an account");
            assert_eq!(account.email, "you@example.com");
            assert_eq!(account.plan.as_deref(), Some("Plus"));
            assert!(!account.is_claude);
            // No login file: no account, and no panic.
            let empty = tempfile::tempdir().unwrap();
            assert!(
                agent_account("codex-work", &running("CODEX_HOME", empty.path()), cx).is_none()
            );
        });
    }

    #[gpui::test]
    fn agent_folder_prefers_the_running_process_and_expands_home(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            let running = vec![("CODEX_HOME".to_string(), "~/.codex-test".to_string())];
            assert_eq!(
                agent_folder("codex-work", &running, "CODEX_HOME", cx),
                Some(util::paths::home_dir().join(".codex-test"))
            );
            let absolute = vec![("CODEX_HOME".to_string(), "/srv/codex".to_string())];
            assert_eq!(
                agent_folder("codex-work", &absolute, "CODEX_HOME", cx),
                Some(PathBuf::from("/srv/codex"))
            );
        });
    }
}
