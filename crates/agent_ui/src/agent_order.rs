//! The order agents are listed in wherever you pick one, as you arranged it
//! (right-click an agent in the space bar's "Which agent?" list). Agents you
//! never moved follow, in their usual order.

use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Global};
use project::AgentId;
use util::ResultExt as _;

const AGENT_ORDER_KEY: &str = "agent_order";

#[derive(Default)]
struct AgentOrder(Vec<String>);

impl Global for AgentOrder {}

pub(crate) fn init(cx: &mut App) {
    let order = KeyValueStore::global(cx)
        .read_kvp(AGENT_ORDER_KEY)
        .log_err()
        .flatten()
        .and_then(|json| serde_json::from_str::<Vec<String>>(&json).log_err())
        .unwrap_or_default();
    cx.set_global(AgentOrder(order));
}

/// Sorts agents into your order, keeping the rest in their current order after them.
pub fn sort_agents<T>(agents: &mut [T], id: impl Fn(&T) -> &AgentId, cx: &App) {
    let Some(order) = cx.try_global::<AgentOrder>() else {
        return;
    };
    agents.sort_by_key(|agent| {
        let id = id(agent);
        order
            .0
            .iter()
            .position(|ordered| ordered.as_str() == id.0.as_ref())
            .unwrap_or(usize::MAX)
    });
}

/// Moves an agent one place up or down among `listed`, the agents as now listed.
pub fn move_agent(agent: &AgentId, up: bool, listed: &[AgentId], cx: &mut App) {
    let mut order = listed.iter().map(|id| id.0.to_string()).collect::<Vec<_>>();
    let Some(from) = order.iter().position(|id| id.as_str() == agent.0.as_ref()) else {
        return;
    };
    let to = if up {
        from.checked_sub(1)
    } else {
        Some(from + 1).filter(|to| *to < order.len())
    };
    let Some(to) = to else {
        return;
    };
    order.swap(from, to);
    save_order(order, cx);
}

/// Puts an agent just before `before` among `listed`, the agents as now listed.
pub fn place_agent_before(agent: &AgentId, before: &AgentId, listed: &[AgentId], cx: &mut App) {
    let mut order = listed
        .iter()
        .filter(|id| *id != agent)
        .map(|id| id.0.to_string())
        .collect::<Vec<_>>();
    let Some(at) = order.iter().position(|id| id.as_str() == before.0.as_ref()) else {
        return;
    };
    order.insert(at, agent.0.to_string());
    save_order(order, cx);
}

fn save_order(mut order: Vec<String>, cx: &mut App) {
    // Agents not listed now, such as ones removed from the settings, keep their place at the end.
    if let Some(previous) = cx.try_global::<AgentOrder>() {
        for id in &previous.0 {
            if !order.contains(id) {
                order.push(id.clone());
            }
        }
    }
    let Some(json) = serde_json::to_string(&order).log_err() else {
        return;
    };
    cx.set_global(AgentOrder(order));
    let kvp = KeyValueStore::global(cx);
    cx.background_spawn(async move {
        kvp.write_kvp(AGENT_ORDER_KEY.to_string(), json)
            .await
            .log_err();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation_view::tests::init_test;
    use gpui::TestAppContext;

    fn ids(names: &[&str]) -> Vec<AgentId> {
        names
            .iter()
            .map(|name| AgentId::new(name.to_string()))
            .collect()
    }

    fn sorted(names: &[&str], cx: &App) -> Vec<String> {
        let mut agents = ids(names);
        sort_agents(&mut agents, |id| id, cx);
        agents.iter().map(|id| id.0.to_string()).collect()
    }

    /// Agents keep the order they were moved into; agents never moved keep
    /// their usual order after them, and an agent missing from the list for
    /// a while keeps its place.
    #[gpui::test]
    fn agents_keep_the_order_they_were_moved_into(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            init(cx);
            let usual = ["claude", "codex", "opencode"];
            assert_eq!(sorted(&usual, cx), usual, "nothing moved yet");

            let listed = ids(&usual);
            move_agent(&listed[2], true, &listed, cx);
            assert_eq!(
                sorted(&["claude", "codex", "gemini", "opencode"], cx),
                ["claude", "opencode", "codex", "gemini"],
                "opencode moved up; gemini, never moved, after"
            );

            let listed = ids(&["claude", "opencode", "codex"]);
            move_agent(&listed[0], true, &listed, cx);
            assert_eq!(
                sorted(&usual, cx),
                ["claude", "opencode", "codex"],
                "first stays"
            );
            place_agent_before(&listed[2], &listed[0], &listed, cx);
            assert_eq!(
                sorted(&usual, cx),
                ["codex", "claude", "opencode"],
                "dragged"
            );

            // opencode is missing (removed from the settings) while others move.
            let listed = ids(&["codex", "claude"]);
            move_agent(&listed[1], true, &listed, cx);
            assert_eq!(sorted(&usual, cx), ["claude", "codex", "opencode"]);
        });
    }
}
