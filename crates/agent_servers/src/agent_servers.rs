mod acp;
mod custom;

#[cfg(any(test, feature = "test-support"))]
pub mod e2e_tests;

use client::ProxySettings;
use collections::{HashMap, HashSet};
pub use custom::*;
use fs::Fs;
use http_client::read_no_proxy_from_env;
use project::{AgentId, Project, agent_server_store::AgentServerStore};

use acp_thread::AgentConnection;
use agent_client_protocol::v2::schema as acp_v2;
use anyhow::Result;
use gpui::{App, AppContext, Entity, Task};
use settings::{AgentConfigOptionValue, SettingsStore};
use std::{any::Any, path::Path, rc::Rc, sync::Arc};

#[cfg(any(test, feature = "test-support"))]
pub use acp::test_support::{
    FakeAcpAgentServer, FakeAcpConnectionHarness, connect_fake_acp_connection,
};
pub use acp::{
    AcpConnection, AcpDebugMessage, AcpDebugMessageContent, AcpDebugMessageDirection,
    AcpV2Connection, DecodedTerminalNotification, DecodedTerminalUpdate,
    GEMINI_TERMINAL_AUTH_METHOD_ID, v2_terminal_client_builder,
};

pub struct AgentServerDelegate {
    store: Entity<AgentServerStore>,
    new_version_available: Option<watch::Sender<Option<String>>>,
    loading_status: Option<watch::Sender<Option<String>>>,
    /// The folder whose shell environment the agent gets: the thread's own
    /// folder. None: the project's first folder.
    environment_dir: Option<Arc<Path>>,
}

impl AgentServerDelegate {
    pub fn new(
        store: Entity<AgentServerStore>,
        new_version_tx: Option<watch::Sender<Option<String>>>,
        loading_status_tx: Option<watch::Sender<Option<String>>>,
    ) -> Self {
        Self {
            store,
            new_version_available: new_version_tx,
            loading_status: loading_status_tx,
            environment_dir: None,
        }
    }

    pub fn with_environment_dir(mut self, environment_dir: Option<Arc<Path>>) -> Self {
        self.environment_dir = environment_dir;
        self
    }
}

/// The logo of a known agent CLI named in `text`, such as a launcher (`claude`,
/// `my-codex-wrapper`), a command line or an environment variable (`CODEX_HOME`).
pub fn known_agent_logo(text: &str) -> Option<ui::IconName> {
    let text = text.to_lowercase();
    // OpenCode first: its settings can name Claude (`OPENCODE_DISABLE_CLAUDE_CODE_SKILLS`).
    [
        ("opencode", ui::IconName::AiOpenCode),
        ("claude", ui::IconName::AiClaude),
        ("codex", ui::IconName::AiOpenAi),
        ("gemini", ui::IconName::AiGemini),
    ]
    .into_iter()
    .find_map(|(name, logo)| text.contains(name).then_some(logo))
}

/// The logo of the agent CLI a configured agent server runs: from the command and
/// arguments it starts, then its environment variable names, then its name.
pub fn agent_logo(id: &AgentId, cx: &App) -> Option<ui::IconName> {
    use project::agent_server_store::{AllAgentServersSettings, CustomAgentServerSettings};
    use settings::Settings as _;
    let settings = AllAgentServersSettings::get_global(cx).get(id.0.as_ref());
    let (command, env) = match settings {
        Some(CustomAgentServerSettings::Custom { command, .. }) => (
            Some(command.path.to_string_lossy().into_owned() + " " + &command.args.join(" ")),
            command.env.as_ref(),
        ),
        Some(CustomAgentServerSettings::Registry { env, .. }) => (None, Some(env)),
        _ => (None, None),
    };
    command
        .and_then(|command| known_agent_logo(&command))
        .or_else(|| env.and_then(|env| env.keys().find_map(|key| known_agent_logo(key))))
        .or_else(|| known_agent_logo(&id.0))
        .or_else(|| known_agent_logo(&custom::registry_id(id, cx).0))
}

pub trait AgentServer: Send {
    fn logo(&self) -> ui::IconName;
    fn agent_id(&self) -> AgentId;
    fn connect(
        &self,
        delegate: AgentServerDelegate,
        project: Entity<Project>,
        cx: &mut App,
    ) -> Task<Result<Rc<dyn AgentConnection>>>;

    fn into_any(self: Rc<Self>) -> Rc<dyn Any>;

    fn default_mode(&self, _cx: &App) -> Option<acp_v2::SessionConfigValueId> {
        None
    }

    fn set_default_mode(
        &self,
        _mode_id: Option<acp_v2::SessionConfigValueId>,
        _fs: Arc<dyn Fs>,
        _cx: &mut App,
    ) {
    }

    fn default_config_option(&self, _config_id: &str, _cx: &App) -> Option<AgentConfigOptionValue> {
        None
    }

    fn set_default_config_option(
        &self,
        _config_id: &str,
        _value: Option<AgentConfigOptionValue>,
        _fs: Arc<dyn Fs>,
        _cx: &mut App,
    ) {
    }

    fn favorite_config_option_value_ids(
        &self,
        _config_id: &acp_v2::SessionConfigId,
        _cx: &mut App,
    ) -> HashSet<acp_v2::SessionConfigValueId> {
        HashSet::default()
    }

    fn toggle_favorite_config_option_value(
        &self,
        _config_id: acp_v2::SessionConfigId,
        _value_id: acp_v2::SessionConfigValueId,
        _should_be_favorite: bool,
        _fs: Arc<dyn Fs>,
        _cx: &App,
    ) {
    }
}

impl dyn AgentServer {
    pub fn downcast<T: 'static + AgentServer + Sized>(self: Rc<Self>) -> Option<Rc<T>> {
        self.into_any().downcast().ok()
    }
}

/// Load the default proxy environment variables to pass through to the agent
pub fn load_proxy_env(cx: &mut App) -> HashMap<String, String> {
    let proxy_url = cx
        .read_global(|settings: &SettingsStore, _| settings.get::<ProxySettings>(None).proxy_url());
    let mut env = HashMap::default();

    if let Some(proxy_url) = &proxy_url {
        let env_var = if proxy_url.scheme() == "https" {
            "HTTPS_PROXY"
        } else {
            "HTTP_PROXY"
        };
        env.insert(env_var.to_owned(), proxy_url.to_string());
    }

    if let Some(no_proxy) = read_no_proxy_from_env() {
        env.insert("NO_PROXY".to_owned(), no_proxy);
    } else if proxy_url.is_some() {
        // We sometimes need local MCP servers that we don't want to proxy
        env.insert("NO_PROXY".to_owned(), "localhost,127.0.0.1".to_owned());
    }

    env
}

#[cfg(test)]
mod logo_tests {
    use super::known_agent_logo;
    use ui::IconName;

    #[test]
    fn test_known_agent_logo() {
        assert_eq!(known_agent_logo("claude-work"), Some(IconName::AiClaude));
        assert_eq!(known_agent_logo("/usr/bin/codex-acp"), Some(IconName::AiOpenAi));
        assert_eq!(known_agent_logo("CODEX_HOME"), Some(IconName::AiOpenAi));
        assert_eq!(
            known_agent_logo("OPENCODE_DISABLE_CLAUDE_CODE_SKILLS"),
            Some(IconName::AiOpenCode)
        );
        assert_eq!(known_agent_logo("gemini --acp"), Some(IconName::AiGemini));
        assert_eq!(known_agent_logo("my-agent"), None);
    }
}
