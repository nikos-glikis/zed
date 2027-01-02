//! The models you last picked for each agent, newest first, for the top of its
//! model list.

use agent_client_protocol::v2::schema::SessionConfigValueId;
use collections::HashMap;
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Global};
use project::AgentId;
use util::ResultExt as _;

const RECENT_MODELS_KEY: &str = "recent_models";
pub(crate) const MAX_RECENT_MODELS: usize = 10;

#[derive(Clone, Default)]
pub(crate) struct RecentModels(HashMap<String, Vec<String>>);

impl Global for RecentModels {}

pub(crate) fn init(cx: &mut App) {
    let recent = KeyValueStore::global(cx)
        .read_kvp(RECENT_MODELS_KEY)
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).log_err())
        .unwrap_or_default();
    cx.set_global(RecentModels(recent));
}

pub(crate) fn recent_models(agent: &AgentId, cx: &App) -> Vec<SessionConfigValueId> {
    cx.try_global::<RecentModels>()
        .and_then(|recent| recent.0.get(agent.0.as_ref()))
        .into_iter()
        .flatten()
        .map(|model| SessionConfigValueId::new(model.as_str()))
        .collect()
}

/// Notes that `model` was picked in place of `previous`, which was in use until now.
pub(crate) fn record_model(
    agent: &AgentId,
    model: &SessionConfigValueId,
    previous: Option<&SessionConfigValueId>,
    cx: &mut App,
) {
    let recent = cx.default_global::<RecentModels>();
    let models = recent.0.entry(agent.0.to_string()).or_default();
    for model in previous.into_iter().chain([model]) {
        models.retain(|other| other.as_str() != model.0.as_ref());
        models.insert(0, model.0.to_string());
    }
    models.truncate(MAX_RECENT_MODELS);

    let Some(json) = serde_json::to_string(&recent.0).log_err() else {
        return;
    };
    let kvp = KeyValueStore::global(cx);
    cx.background_spawn(async move {
        kvp.write_kvp(RECENT_MODELS_KEY.to_string(), json)
            .await
            .log_err();
    })
    .detach();
}
