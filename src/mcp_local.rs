//! The HTTP transport calls the same application contracts without an HTTP loopback.
//! The application binds every call to the request's OAuth principal and checks it with the
//! scopes the token and the subject's grant share, so tools add no scope checks of their own.
use super::*;
use crate::{
    app::{Action, App},
    model::{OperationRequest, Target},
};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) struct Local {
    pub app: App,
    pub principal: String,
}
impl Gateway {
    pub(super) fn local(local: Local, tool_router: Arc<ToolRouter<Self>>) -> Self {
        Self {
            client: None,
            base: reqwest::Url::parse("http://localhost/").unwrap(),
            token: None,
            // HTTP authority comes from the intersected JWT and configured scopes.
            allow_control: true,
            tool_router,
            local: Some(Arc::new(local)),
        }
    }
}
fn limit(query: &BTreeMap<String, String>, default: usize) -> Result<usize, Failure> {
    query
        .get("limit")
        .map(|v| v.parse())
        .transpose()
        .map_err(|_| Failure::invalid("invalid limit"))
        .map(|limit| limit.unwrap_or(default))
}
impl Local {
    pub async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Failure> {
        let url = reqwest::Url::parse(&format!("http://localhost/{path}"))
            .map_err(|_| Failure::invalid("invalid MCP route"))?;
        let parts: Vec<_> = url.path().trim_start_matches('/').split('/').collect();
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        let planner = match parts.as_slice() {
            ["batteries"] => Some(None),
            ["networks", id, "batteries"] => Some(Some((*id).to_owned())),
            _ => None,
        };
        if method == reqwest::Method::GET
            && let Some(network) = planner
        {
            // The planner prepares its estimate outside the application actor.
            let cursor = query.get("cursor").cloned();
            return Ok(self
                .app
                .battery_planner(&self.principal, network, limit(&query, 100)?, cursor)
                .await?);
        }
        let action = if method == reqwest::Method::GET {
            match parts.as_slice() {
                ["actions"] => Action::Discover(Target {
                    kind: query
                        .get("target_kind")
                        .ok_or_else(|| Failure::invalid("target kind required"))?
                        .clone(),
                    id: query
                        .get("target_id")
                        .ok_or_else(|| Failure::invalid("target ID required"))?
                        .clone(),
                }),
                ["networks", id, "topology"] => Action::Query {
                    collection: "topology".into(),
                    id: Some((*id).into()),
                    limit: limit(&query, 100)?,
                    cursor: query.get("cursor").cloned(),
                },
                ["resources", id, "state"] => Action::Query {
                    collection: "state".into(),
                    id: Some((*id).into()),
                    limit: 250,
                    cursor: None,
                },
                ["resources", id, "signal"] => Action::Query {
                    collection: "signal".into(),
                    id: Some((*id).into()),
                    limit: 100,
                    cursor: None,
                },
                ["networks", id, "checkup"] => Action::Query {
                    collection: "checkup".into(),
                    id: Some((*id).into()),
                    limit: 100,
                    cursor: None,
                },
                ["networks", id, "traffic"] => Action::Query {
                    collection: "traffic".into(),
                    id: Some((*id).into()),
                    limit: 100,
                    cursor: None,
                },
                ["networks", id, "settings"] => Action::Query {
                    collection: "network_settings".into(),
                    id: Some((*id).into()),
                    limit: 100,
                    cursor: None,
                },
                // Health and the runtime summary need `read`, as over HTTP and stdio.
                [collection] | [collection, _]
                    if [
                        "networks",
                        "resources",
                        "operations",
                        "health",
                        "runtime",
                        "ota-schedules",
                    ]
                    .contains(collection) =>
                {
                    Action::Query {
                        collection: (*collection).into(),
                        id: parts.get(1).map(|s| (*s).into()),
                        limit: limit(&query, 100)?,
                        cursor: query.get("cursor").cloned(),
                    }
                }
                _ => return Err(Failure::invalid("unsupported MCP route")),
            }
        } else if method == reqwest::Method::POST {
            match parts.as_slice() {
                ["operations"] => {
                    let request: OperationRequest = serde_json::from_value(
                        body.ok_or_else(|| Failure::invalid("operation required"))?,
                    )
                    .map_err(|_| Failure::invalid("invalid operation envelope"))?;
                    Action::Submit(request)
                }
                ["operations", id, "cancel"] => Action::Cancel {
                    operation: id
                        .parse()
                        .map_err(|_| Failure::invalid("invalid operation ID"))?,
                    request: serde_json::from_value(
                        body.ok_or_else(|| Failure::invalid("cancellation required"))?,
                    )
                    .map_err(|_| Failure::invalid("invalid cancellation envelope"))?,
                },
                _ => return Err(Failure::invalid("unsupported MCP route")),
            }
        } else {
            return Err(Failure::invalid("unsupported MCP method"));
        };
        Ok(self.app.call(&self.principal, action).await?)
    }
}
