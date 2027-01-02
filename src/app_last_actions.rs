//! The latest action of each button, remote and event sensor component, so overviews can show
//! what a device last did and when. Kept in memory only, since the gateway started: a press is
//! not a reading and is never replayed. One small entry per component that sent an action.
use super::*;

/// Entries kept before components no longer in the inventory are dropped.
const ENTRIES: usize = 2 * crate::config::DEVICE_LIMIT;

#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct LastAction {
    /// The event name (`action`, or a lock event such as `lock_operation`).
    pub event: String,
    /// The action or operation it carried, at most 64 bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    pub observed_at: String,
}

impl Actor {
    /// Record a device event as its component's latest action; transport gaps are not actions.
    pub(super) fn remember_action(&mut self, target: &Target, data: &Value) {
        let Some(event) = data["event"].as_str().filter(|e| *e != "gap") else {
            return;
        };
        let Ok(component) = target.id.parse::<Uuid>() else {
            return;
        };
        let parameters = &data["parameters"];
        let action = ["action", "operation", "state"]
            .iter()
            .find_map(|key| parameters[*key].as_str())
            .filter(|value| value.len() <= 64)
            .map(str::to_owned);
        if self.last_actions.len() >= ENTRIES && !self.last_actions.contains_key(&component) {
            let known = self
                .inventory
                .resources
                .values()
                .flat_map(|r| r.components.iter().map(|c| c.id))
                .collect::<std::collections::BTreeSet<_>>();
            self.last_actions.retain(|id, _| known.contains(id));
            if self.last_actions.len() >= ENTRIES {
                return;
            }
        }
        self.last_actions.insert(
            component,
            LastAction {
                event: event.to_owned(),
                action,
                observed_at: now(),
            },
        );
    }
}
