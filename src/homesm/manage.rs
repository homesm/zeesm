//! Set-up conversations that manage a running Zigbee network: its channel (an energy scan,
//! then a choice), Touchlink (find, identify, reset or add a device held close to the radio),
//! Zigbee groups, the scenes stored in a group's lights, bindings from a remote or switch to a
//! light or group, a check-up of weak links and devices not heard from, and the map of who is
//! connected to whom. Each acts on one network: the one HomeSM started it for, the only one, or
//! the one the person chooses first ("Which Zigbee network?").
//!
//! Each calls zeesm's own operations (`network.channel.scan`, `network.channel.set`,
//! `network.touchlink.*`, `network.permit_join`, `group.*`, `scene.*`, `binding.*`,
//! `network.map.scan`) and reads (`groups`, `scenes`, `bindings`, `checkup`, `topology`)
//! through the module's loop. Devices are shown by what HomeSM cannot mistake: their maker and
//! product and the end of their IEEE address (`IKEA TRETAKT smart plug · 8a:1c:22`); names
//! are HomeSM's and never come here. A group's or scene's label is zeesm's own, which these
//! conversations set. Every step that changes something says what it will do first and waits
//! for a yes.

use super::setup::{Conversation, Input, choice, chosen, working};
use super::{Internal, clip_to, operation_request, translate::Mapped};
use homesm_modkit::Reply;
use homesm_protocol::{Availability, Cell, CellStatus, Column, SetupStep, Step, Table};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use tokio::sync::oneshot;
use uuid::Uuid;

pub const TOUCHLINK_FLOW: &str = "touchlink";
pub const CHANNEL_FLOW: &str = "channel";
pub const GROUPS_FLOW: &str = "groups";
pub const SCENES_FLOW: &str = "scenes";
pub const BINDINGS_FLOW: &str = "bindings";
pub const CHECKUP_FLOW: &str = "checkup";
pub const MAP_FLOW: &str = "map";
/// Items one list read gives at most (groups, scenes, bindings, map pages).
pub const MAX_LIST: usize = 2000;
/// Endpoints a form offers at once, each as a yes-or-no field.
const MAX_FIELDS: usize = 64;
/// Members of a group, and values of a scene, as zeesm takes them.
/// How long the network opens for a device that Touchlink reset, in seconds.
const JOIN_S: u64 = 180;

const GROUPS: u16 = 0x0004;
/// The clusters a remote or switch binds (zeesm's `direct_control::CLUSTERS`), with their
/// names for people.
const BOUND: [(u16, &str, &str); 3] = [
    (crate::direct_control::CLUSTERS[0], "onoff", "On and off"),
    (crate::direct_control::CLUSTERS[1], "level", "Brightness"),
    (crate::direct_control::CLUSTERS[2], "color", "Colour"),
];

// ---------------------------------------------------------------- what the module knows

/// A device as the conversations show and choose it.
#[derive(Clone, Debug)]
pub struct Known {
    pub resource: Uuid,
    pub network: Uuid,
    /// HomeSM's id of the device: its IEEE address.
    pub device: String,
    /// What people can tell it by: maker, model and the end of its IEEE address.
    pub label: String,
    pub availability: Availability,
    pub endpoints: Vec<Endpoint>,
}

/// One endpoint of a device.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub endpoint: u8,
    /// The component zeesm addresses the endpoint by (in groups and bindings).
    pub component: Uuid,
    /// Every component of the endpoint.
    pub components: Vec<Uuid>,
    /// The clusters it serves (interviewed).
    pub inputs: Vec<u16>,
    /// It switches (zeesm's `switch` capability): a light, a plug, a relay.
    pub light: bool,
}

impl Known {
    pub fn of(mapped: &Mapped, resource: &Value, interviewed: &[Value]) -> Known {
        let device = &mapped.device;
        let mut endpoints: Vec<Endpoint> = Vec::new();
        for c in resource["components"].as_array().into_iter().flatten() {
            let (Some(id), Some(number)) = (
                c["id"].as_str().and_then(|s| s.parse::<Uuid>().ok()),
                c["endpoint"].as_u64().and_then(|e| u8::try_from(e).ok()),
            ) else {
                continue;
            };
            let capabilities: Vec<&str> = c["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v["id"].as_str())
                .collect();
            let switches = capabilities.contains(&"zeesm.switch");
            let index = match endpoints.iter().position(|e| e.endpoint == number) {
                Some(index) => index,
                None => {
                    let clusters = |key: &str| -> Vec<u16> {
                        interviewed
                            .iter()
                            .find(|e| e["id"].as_u64() == Some(u64::from(number)))
                            .and_then(|e| e[key].as_array())
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_u64().and_then(|n| u16::try_from(n).ok()))
                            .collect()
                    };
                    endpoints.push(Endpoint {
                        endpoint: number,
                        component: id,
                        components: Vec::new(),
                        inputs: clusters("input_clusters"),
                        light: false,
                    });
                    endpoints.len() - 1
                }
            };
            let e = &mut endpoints[index];
            e.components.push(id);
            if switches && !e.light {
                // The switching component is the one groups and bindings name.
                e.light = true;
                e.component = id;
            }
        }
        endpoints.sort_by_key(|e| e.endpoint);
        Known {
            resource: mapped.resource,
            network: mapped.network,
            device: device.device.clone(),
            label: label(
                device.maker.as_deref(),
                device.model.as_deref(),
                &device.device,
            ),
            availability: device.availability,
            endpoints,
        }
    }

    /// The device, and the endpoint where it has more than one of the kind offered.
    fn endpoint_label(&self, endpoint: &Endpoint, several: bool) -> String {
        if several {
            format!("{}, endpoint {}", self.label, endpoint.endpoint)
        } else {
            self.label.clone()
        }
    }
}

/// The device and endpoint a component belongs to, as the conversations name them; the
/// endpoint where the device has `several` of the kind offered.
fn endpoint_label(known: &[Known], component: &str, several: bool) -> String {
    known
        .iter()
        .find_map(|k| {
            let e = k
                .endpoints
                .iter()
                .find(|e| e.components.iter().any(|c| c.to_string() == component))?;
            Some(k.endpoint_label(e, several))
        })
        .unwrap_or_else(|| "A device that left the network".to_owned())
}

/// Cluster ids from a JSON list.
fn clusters(list: &Value) -> Vec<u16> {
    list.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c.as_u64().and_then(|c| u16::try_from(c).ok()))
        .collect()
}

/// `IKEA TRETAKT smart plug · 8a:1c:22`: what people can tell a device by without its name.
pub fn label(maker: Option<&str>, model: Option<&str>, ieee: &str) -> String {
    fn given(s: Option<&str>) -> Option<&str> {
        s.map(str::trim).filter(|s| !s.is_empty())
    }
    // A model that starts with its maker's name says it once.
    let what = match (given(maker), given(model)) {
        (Some(maker), Some(model)) if model.starts_with(maker) => model.to_owned(),
        (Some(maker), Some(model)) => format!("{maker} {model}"),
        (Some(one), None) | (None, Some(one)) => one.to_owned(),
        (None, None) => "Zigbee device".to_owned(),
    };
    clip_to(format!("{what} · {}", short(ieee)), 120)
}

/// The end of an IEEE address as HomeSM writes identifiers: `8a:1c:22`.
pub fn short(ieee: &str) -> String {
    let hex = ieee.trim_start_matches("0x").to_ascii_lowercase();
    let tail = &hex[hex.len().saturating_sub(6)..];
    tail.as_bytes()
        .chunks(2)
        .map(|pair| String::from_utf8_lossy(pair).into_owned())
        .collect::<Vec<_>>()
        .join(":")
}

/// A status cell from a zeesm record's status.
fn record_status(status: &str) -> Cell {
    match status {
        "confirmed" | "active" | "stored" => Cell::status(CellStatus::Ok, Some("Confirmed".into())),
        "pending" | "running" => {
            Cell::status(CellStatus::Warning, Some("Waiting for the devices".into()))
        }
        "failed" | "orphaned" => Cell::status(CellStatus::Failed, Some("Not confirmed".into())),
        "" => Cell::status(CellStatus::Warning, None),
        other => Cell::status(
            CellStatus::Warning,
            Some(format!(
                "Not confirmed by every device ({})",
                other.replace('_', " ")
            )),
        ),
    }
}

/// An operation's final record as its outcome: the record when it succeeded, otherwise what
/// went wrong in words.
fn outcome(record: Value) -> Result<Value, String> {
    match record["status"].as_str() {
        Some("succeeded") => Ok(record),
        Some("cancelled") => Err("It was stopped.".into()),
        Some("unknown") => Err("No answer came before the deadline; it may have happened.".into()),
        _ => {
            let error = &record["error"];
            Err(clip_to(
                error["message"]
                    .as_str()
                    .or(error["code"].as_str())
                    .unwrap_or("The radio did not complete it.")
                    .to_owned(),
                300,
            ))
        }
    }
}

fn running(record: &Value) -> bool {
    matches!(record["state"].as_str(), Some("ready" | "degraded"))
}

/// The yes-or-no fields of a form for choosing endpoints, by `e<index>`.
fn pick_form(text: &str, entries: &[(String, bool)]) -> Value {
    let mut properties = Map::new();
    let mut order = Vec::new();
    for (index, (title, default)) in entries.iter().enumerate().take(MAX_FIELDS) {
        let key = format!("e{index}");
        properties.insert(
            key.clone(),
            json!({"type": "boolean", "title": clip_to(title.clone(), 120), "default": default}),
        );
        order.push(key);
    }
    json!({"type": "object", "description": text, "properties": properties, "order": order})
}

/// The entries a form of [`pick_form`] was answered with.
fn picked(input: &Map<String, Value>, count: usize) -> Vec<usize> {
    (0..count.min(MAX_FIELDS))
        .filter(|i| input.get(&format!("e{i}")).and_then(Value::as_bool) == Some(true))
        .collect()
}

/// A typed text, trimmed and cut to `max` characters.
fn text_input(input: &Map<String, Value>, name: &str, max: usize) -> String {
    input
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .chars()
        .take(max)
        .collect()
}

impl Conversation {
    /// The module's network with its zeesm record, or a closing step saying why there is none
    /// to manage; `must_run` also needs it running.
    async fn managed(
        &mut self,
        reply: Reply<SetupStep>,
        must_run: bool,
    ) -> Option<(Uuid, Value, Reply<SetupStep>)> {
        let (id, reply) = self.network_of(reply).await?;
        let record = match self.ctx.query("networks", id.to_string()).await {
            Ok(record) => record,
            Err(message) => {
                let _ = reply.send(Ok(self.step(Step::done(
                    "The Zigbee network cannot be read now",
                    Some(message),
                ))));
                return None;
            }
        };
        if must_run && !running(&record) {
            let _ = reply.send(Ok(self.step(Step::done(
                "The Zigbee network is not running",
                Some("This works while the network runs. \"Set up the Zigbee network\" says what it needs.".into()),
            ))));
            return None;
        }
        Some((id, record, reply))
    }

    /// The action zeesm's action discovery offers on the network, with its availability; none
    /// where zeesm does not offer it there (or the discovery could not be read).
    pub(super) async fn offered(&self, network: Uuid, action: &str) -> Option<Value> {
        let target = crate::model::Target {
            kind: "network".into(),
            id: network.to_string(),
        };
        let items = self
            .ctx
            .ask(|reply| Internal::Discover { target, reply })
            .await?
            .ok()?;
        items.into_iter().find(|item| item["action"] == action)
    }

    async fn known(&self) -> Vec<Known> {
        self.ctx
            .ask(|reply| Internal::Known { reply })
            .await
            .unwrap_or_default()
    }

    async fn list(
        &self,
        collection: &'static str,
        id: Option<String>,
    ) -> Result<Vec<Value>, String> {
        self.ctx
            .ask(|reply| Internal::List {
                collection,
                id,
                reply,
            })
            .await
            .unwrap_or_else(|| Err("the module is stopping".into()))
    }

    /// Runs one operation to its end; a failure is its message.
    async fn run_on(
        &self,
        target: (&str, Uuid),
        action: &str,
        arguments: Value,
        timeout_ms: u64,
        revision: Option<String>,
    ) -> Result<Value, String> {
        let mut request = operation_request(
            (target.0, target.1.to_string()),
            action,
            arguments,
            timeout_ms,
        );
        request.expected_revision = revision;
        let record = self
            .ctx
            .ask(|reply| Internal::Run {
                request: Box::new(request),
                started: None,
                reply,
            })
            .await
            .unwrap_or_else(|| Err("the module is stopping".into()))?;
        outcome(record)
    }

    /// Runs an operation on the network at its current revision.
    async fn run_network(
        &self,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
    ) -> Result<Value, String> {
        let record = self.ctx.query("networks", network.to_string()).await?;
        let revision = record["revision"].as_str().map(str::to_owned);
        self.run_on(
            ("network", network),
            action,
            arguments,
            timeout_ms,
            revision,
        )
        .await
    }

    /// Runs an operation on the network that can be stopped, while `progress` shows: an
    /// answer `{"cancel": true}` stops it, any other answer gets the progress step again.
    async fn run_stoppable(
        &mut self,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
        progress: Step,
    ) -> Result<Value, String> {
        let record = self.ctx.query("networks", network.to_string()).await?;
        let mut request = operation_request(
            ("network", network.to_string()),
            action,
            arguments,
            timeout_ms,
        );
        request.expected_revision = record["revision"].as_str().map(str::to_owned);
        let (started_tx, started) = oneshot::channel();
        let (tx, ended) = oneshot::channel();
        self.ctx
            .module
            .send(Internal::Run {
                request: Box::new(request),
                started: Some(started_tx),
                reply: tx,
            })
            .await
            .map_err(|_| "the module is stopping".to_owned())?;
        // zeesm admits the operation, or refuses it and the end says why, at once.
        let operation = started.await.ok();
        tokio::pin!(ended);
        let mut stopping = false;
        loop {
            tokio::select! {
                result = &mut ended => {
                    let record = result.unwrap_or_else(|_| Err("the operation was dropped".into()))?;
                    return outcome(record);
                }
                input = self.inputs.recv() => {
                    let Some((input, answer)) = input else {
                        return Err("the module is stopping".into());
                    };
                    let stop = input.get("cancel").and_then(Value::as_bool) == Some(true);
                    if stop && !stopping && let Some(id) = operation {
                        stopping = true;
                        let module = self.ctx.module.clone();
                        let (reply, done) = oneshot::channel();
                        if module.send(Internal::Cancel { operation: id, reply }).await.is_ok() {
                            let _ = done.await;
                        }
                    }
                    let step = if stopping {
                        working(&progress.title, "Stopping; the radio goes back to the network's channel.")
                    } else {
                        progress.clone()
                    };
                    let _ = answer.send(Ok(self.step(step)));
                }
            }
        }
    }

    /// Sends `step` without waiting for an answer to it (the conversation's end, or progress),
    /// as `setup.updated` when `reply` is gone.
    pub(super) fn close(&self, reply: Option<Reply<SetupStep>>, step: Step) {
        match reply {
            Some(reply) => {
                let _ = reply.send(Ok(self.step(step)));
            }
            None => self.later(step),
        }
    }

    /// Shows `step` (as `setup.updated` when `reply` is gone) and waits for its answer.
    pub(super) async fn show(
        &mut self,
        reply: Option<Reply<SetupStep>>,
        step: Step,
    ) -> Option<Input> {
        match reply {
            Some(reply) => self.ask(reply, step).await,
            None => {
                self.later(step);
                self.next().await
            }
        }
    }

    // ------------------------------------------------------------ the channel

    /// "Find the best channel": zeesm measures how busy each channel is at once, and the
    /// conversation ends in one sentence: the channel is good, or a quieter one is offered with
    /// one decision, which moves the network.
    pub async fn channel(mut self, reply: Reply<SetupStep>) {
        let Some((network, record, reply)) = self.managed(reply, true).await else {
            return;
        };
        // zeesm offers the channel change only where the driver can move a running network.
        if self.offered(network, "network.channel.set").await.is_none() {
            let _ = reply.send(Ok(
                self.step(Step::done("This network cannot change its channel", None))
            ));
            return;
        }
        let current = record["channel"].as_u64().unwrap_or_default();
        let mut reply = Some(reply);
        loop {
            self.close(
                reply.take(),
                working(
                    "Finding the best channel",
                    "Measuring how busy each channel is. This takes a few seconds.",
                ),
            );
            let advice = match self
                .run_network(network, crate::channel_scan::ACTION, json!({}), 30_000)
                .await
            {
                Ok(done) => channel_advice(&done["result"], current),
                Err(message) => {
                    tracing::info!(%network, error = %message, "the channels were not measured");
                    Advice::Unmeasured
                }
            };
            let to = match advice {
                Advice::Good => {
                    self.later(Step::done(
                        format!("Channel {current} is a good channel"),
                        Some("Nothing to change.".into()),
                    ));
                    return;
                }
                Advice::Unmeasured => {
                    // Its way back measures again.
                    let failed = Step::error(
                        "The channels could not be measured",
                        Some("Nothing was changed. Go back to try again.".into()),
                    );
                    let Some((_, back)) = self.show(None, failed).await else {
                        return;
                    };
                    reply = Some(back);
                    continue;
                }
                Advice::Move { to, quieter } => {
                    let offer = Step::choice(
                        if quieter {
                            format!("Channel {to} is quieter than channel {current}")
                        } else {
                            format!("Channel {to} suits the network better than channel {current}")
                        },
                        Some(
                            "Moving takes about a minute, and your devices follow by themselves."
                                .into(),
                        ),
                        vec![
                            choice("move", &format!("Move to channel {to}"), None),
                            choice("keep", "Not now", None),
                        ],
                    );
                    let mut answer = None;
                    let next = loop {
                        let Some((input, next)) = self.show(answer.take(), offer.clone()).await
                        else {
                            return;
                        };
                        match chosen(&input).as_deref() {
                            Some("move") => break next,
                            Some("keep") => {
                                let _ = next.send(Ok(self.step(Step::done(
                                    format!("The network stays on channel {current}"),
                                    None,
                                ))));
                                return;
                            }
                            _ => answer = Some(next),
                        }
                    };
                    self.progress(
                        next,
                        &format!("Moving to channel {to}"),
                        "Your devices follow the network. This takes about a minute.",
                    );
                    to
                }
            };
            match self
                .run_network(
                    network,
                    "network.channel.set",
                    json!({"channel": to}),
                    120_000,
                )
                .await
            {
                Ok(_) => {
                    self.later(Step::done(
                        format!("Your network now runs on channel {to}"),
                        Some("Devices that sleep follow when they next wake.".into()),
                    ));
                    return;
                }
                Err(message) => {
                    tracing::info!(%network, error = %message, "the channel was not changed");
                    let failed = Step::error(
                        "The channel was not changed",
                        Some(format!(
                            "The network stays on channel {current}. Go back to try again."
                        )),
                    );
                    let Some((_, back)) = self.show(None, failed).await else {
                        return;
                    };
                    reply = Some(back);
                }
            }
        }
    }

    // ------------------------------------------------------------ Touchlink

    pub async fn touchlink(mut self, reply: Reply<SetupStep>) {
        let Some((network, record, reply)) = self.managed(reply, true).await else {
            return;
        };
        // zeesm says whether Touchlink is available on the network now, and why not.
        let scan = self
            .offered(network, crate::touchlink::SCAN)
            .await
            .unwrap_or(Value::Null);
        if scan["available"] != true {
            let text = match scan["unavailable_reason"].as_str() {
                Some("network_start_required" | "network_unavailable") => {
                    "Touchlink needs the network running.".to_owned()
                }
                Some("coordinator_unassigned") => "The network has no radio.".to_owned(),
                _ => "Its firmware or driver sends no Touchlink (Inter-PAN) frames.".to_owned(),
            };
            let _ = reply.send(Ok(
                self.step(Step::done("This radio cannot use Touchlink", Some(text)))
            ));
            return;
        }
        let own = record["coordinator_identity"]["extended_pan_id"]
            .as_str()
            .map(str::to_ascii_lowercase);
        let intro = Step::choice(
            "Find devices nearby by Touchlink",
            Some("Touchlink finds lights, plugs and remotes held close to the radio, within about 10 cm, also ones that belong to another network. While it looks, the radio leaves the network's channel for about ten seconds.".into()),
            vec![
                choice("scan", "Look for devices", None),
                choice(
                    "address",
                    "A Philips Hue light by its serial number",
                    Some("For a light too far away: the six characters printed on it."),
                ),
            ],
        );
        let mut reply = Some(reply);
        let mut step = intro.clone();
        let mut found: Vec<Value> = Vec::new();
        loop {
            let Some((input, next)) = self.show(reply.take(), step.clone()).await else {
                return;
            };
            let picked = chosen(&input).unwrap_or_default();
            if picked == "scan" {
                let progress = working(
                    "Looking for Touchlink devices",
                    "Hold the device close to the radio. The radio listens on channels 11 to 26.",
                );
                let _ = next.send(Ok(self.step(progress.clone())));
                step = match self
                    .run_stoppable(network, crate::touchlink::SCAN, json!({}), 60_000, progress)
                    .await
                {
                    Ok(done) => {
                        found = done["result"]["devices"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        found_step(&found, own.as_deref())
                    }
                    Err(message) => Step::error("The search did not finish", Some(message)),
                };
                continue;
            }
            if picked == "address" {
                let form = Step::form(
                    "A Philips Hue light by its serial number",
                    Some("HomeSM resets the lights with these serial numbers to factory settings, so they leave the network they are on, and opens this network for them for three minutes.".into()),
                    json!({"type": "object", "required": ["serials"], "properties": {
                        "serials": {"type": "string", "title": "Serial numbers", "minLength": 6, "maxLength": 120,
                            "description": "The six characters printed on each light, such as A1B2C3; several separated by spaces or commas, at most 16."}}}),
                );
                let Some((input, next)) = self.ask(next, form).await else {
                    return;
                };
                let serials: Vec<String> = text_input(&input, "serials", 120)
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter(|s| !s.is_empty())
                    .map(str::to_ascii_lowercase)
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if serials.is_empty()
                    || serials.len() > crate::touchlink::MAX_SERIALS
                    || serials
                        .iter()
                        .any(|s| crate::touchlink::serial(s).is_none())
                {
                    reply = Some(next);
                    step = Step::error(
                        "These are not serial numbers",
                        Some("A serial number has six characters, 0 to 9 and A to F; name at most 16.".into()),
                    );
                    continue;
                }
                self.progress(
                    next,
                    "Resetting the lights",
                    "The radio calls the lights on every channel, then opens the network for them.",
                );
                let progress = working(
                    "Resetting the lights",
                    "The radio calls the lights on every channel.",
                );
                let result = match self
                    .run_stoppable(
                        network,
                        crate::touchlink::HUE_RESET,
                        json!({"serial_numbers": serials}),
                        60_000,
                        progress,
                    )
                    .await
                {
                    Ok(_) => self.open_for_joining(network).await,
                    Err(message) => Err(message),
                };
                self.joined(result);
                return;
            }
            let Some(device) = found.iter().find(|d| d["ieee"] == picked.as_str()).cloned() else {
                if step.kind == homesm_protocol::StepKind::Error {
                    step = intro.clone();
                }
                reply = Some(next);
                continue;
            };
            // A device found: what to do with it.
            reply = Some(next);
            match self
                .touchlink_device(network, &device, own.as_deref(), &mut reply)
                .await
            {
                Some(true) => return,
                Some(false) => step = found_step(&found, own.as_deref()),
                None => return,
            }
        }
    }

    /// Identify, add or reset one device a Touchlink scan found. `Some(true)` when the
    /// conversation ended, `Some(false)` to go back to the list, `None` when nobody answers.
    async fn touchlink_device(
        &mut self,
        network: Uuid,
        device: &Value,
        own: Option<&str>,
        reply: &mut Option<Reply<SetupStep>>,
    ) -> Option<bool> {
        let ieee = device["ieee"].as_str().unwrap_or_default().to_owned();
        let channel = device["channel"].as_u64().unwrap_or_default();
        let name = touchlink_name(device);
        let ours = own.is_some_and(|own| device["extended_pan_id"].as_str() == Some(own));
        let mut note: Option<String> = None;
        loop {
            let mut choices = vec![choice(
                "identify",
                "Make it blink",
                Some("It blinks or beeps for ten seconds, so you can tell which it is."),
            )];
            if !ours {
                choices.push(choice(
                    "add",
                    "Add it to this network",
                    Some("HomeSM resets it to factory settings, so it leaves the network it is on, and opens this network for it."),
                ));
            }
            choices.push(choice(
                "reset",
                "Reset it to factory settings",
                Some("It leaves its network and forgets its settings; it joins no network."),
            ));
            choices.push(choice("back", "Back to the devices found", None));
            let mut text = if ours {
                format!("{name} is on this network, heard on channel {channel}.")
            } else if device["factory_new"] == true {
                format!("{name} is on no network (factory new), heard on channel {channel}.")
            } else {
                format!("{name} is on another network, heard on channel {channel}.")
            };
            if let Some(note) = note.take() {
                text = format!("{note} {text}");
            }
            let menu = Step::choice(name.clone(), Some(text), choices);
            let (input, next) = self.show(reply.take(), menu).await?;
            let target = json!({"ieee": ieee, "channel": channel});
            match chosen(&input).as_deref() {
                Some("identify") => {
                    let progress = working(
                        "Making it blink",
                        "The radio calls the device on its channel.",
                    );
                    let _ = next.send(Ok(self.step(progress.clone())));
                    let mut arguments = target.clone();
                    arguments["duration"] = json!(10);
                    note = Some(
                        match self
                            .run_stoppable(
                                network,
                                crate::touchlink::IDENTIFY,
                                arguments,
                                30_000,
                                progress,
                            )
                            .await
                        {
                            Ok(_) => "It blinks for ten seconds.".to_owned(),
                            Err(message) => format!("It did not answer: {message}"),
                        },
                    );
                }
                Some(what @ ("add" | "reset")) if what == "reset" || !ours => {
                    let adding = what == "add";
                    let confirm = Step::choice(
                        if adding {
                            format!("Add {name} to this network?")
                        } else {
                            format!("Reset {name} to factory settings?")
                        },
                        Some(if adding {
                            "HomeSM resets it to factory settings: it leaves the network it is on and forgets its groups, scenes and bindings. Then this network opens for three minutes, and the device joins it.".to_owned()
                        } else {
                            "It leaves the network it is on and forgets its groups, scenes and bindings. To use it again, pair it.".to_owned()
                        }),
                        vec![
                            choice(
                                what,
                                if adding {
                                    "Reset it and add it"
                                } else {
                                    "Reset it"
                                },
                                None,
                            ),
                            choice("back", "Back", None),
                        ],
                    );
                    let (input, next) = self.ask(next, confirm).await?;
                    if chosen(&input).as_deref() != Some(what) {
                        *reply = Some(next);
                        continue;
                    }
                    let progress = working(
                        "Resetting the device",
                        "The radio sends the reset on the device's channel.",
                    );
                    let _ = next.send(Ok(self.step(progress.clone())));
                    let reset = self
                        .run_stoppable(network, crate::touchlink::RESET, target, 60_000, progress)
                        .await;
                    if adding {
                        let result = match reset {
                            Ok(_) => self.open_for_joining(network).await,
                            Err(message) => Err(message),
                        };
                        self.joined(result);
                    } else {
                        match reset {
                            Ok(done) if done["result"]["factory_new"] == false => self.later(Step::done(
                                "The reset was sent",
                                Some("The device did not answer afterwards; if it still works, bring it closer and try again.".into()),
                            )),
                            Ok(_) => self.later(Step::done(
                                "The device is reset to factory settings",
                                Some("It is on no network now.".into()),
                            )),
                            Err(message) => {
                                self.later(Step::error("The device was not reset", Some(message)))
                            }
                        }
                    }
                    return Some(true);
                }
                Some("back") => {
                    *reply = Some(next);
                    return Some(false);
                }
                _ => *reply = Some(next),
            }
        }
    }

    /// Opens the network for devices that were just reset.
    async fn open_for_joining(&self, network: Uuid) -> Result<(), String> {
        self.run_network(
            network,
            "network.permit_join",
            json!({"seconds": JOIN_S}),
            20_000,
        )
        .await
        .map(|_| ())
    }

    fn joined(&self, result: Result<(), String>) {
        match result {
            Ok(()) => self.later(Step::done(
                "The network is open for three minutes",
                Some(
                    "The device was reset; it joins within a minute or two. Keep it switched on."
                        .into(),
                ),
            )),
            Err(message) => self.later(Step::error("The device was not added", Some(message))),
        }
    }

    // ------------------------------------------------------------ groups

    pub async fn groups(mut self, reply: Reply<SetupStep>) {
        let Some((network, _, reply)) = self.managed(reply, true).await else {
            return;
        };
        let mut reply = Some(reply);
        let mut note: Option<String> = None;
        loop {
            let groups = match self.list("groups", None).await {
                Ok(groups) => groups,
                Err(message) => {
                    self.close(
                        reply.take(),
                        Step::done("The groups cannot be read now", Some(message)),
                    );
                    return;
                }
            };
            let groups: Vec<Value> = groups
                .into_iter()
                .filter(|g| g["network_id"] == network.to_string())
                .collect();
            let mut table = Table::new(vec![
                Column::new("group", "Group"),
                Column::new("number", "Zigbee group"),
                Column::new("members", "Members"),
                Column::new("state", "State").key("result"),
            ]);
            let mut choices = Vec::new();
            for g in &groups {
                let label = g["name"].as_str().unwrap_or("Group").to_owned();
                let members = g["members"].as_array().map_or(0, Vec::len);
                let number = g["zigbee_group_id"].as_u64().unwrap_or_default();
                table.push([
                    ("group", Cell::text(&label)),
                    ("number", Cell::number(number as f64, None)),
                    ("members", Cell::number(members as f64, None)),
                    (
                        "state",
                        record_status(g["status"].as_str().unwrap_or_default()),
                    ),
                ]);
                if let Some(id) = g["id"].as_str() {
                    choices.push(choice(
                        &format!("group:{id}"),
                        &label,
                        Some(&format!("{members} member(s), Zigbee group {number}")),
                    ));
                }
            }
            choices.push(choice("create", "Make a group", None));
            let mut text = "A Zigbee group lets one command reach several lights at once, and a remote can be bound to it. The label is zeesm's own; HomeSM keeps its own names.".to_owned();
            if groups.is_empty() {
                text.push_str(" This network has no group yet.");
            }
            if let Some(note) = note.take() {
                text = format!("{note} {text}");
            }
            let list =
                Step::choice("Zigbee groups", Some(clip_to(text, 600)), choices).with_table(table);
            let Some((input, next)) = self.show(reply.take(), list).await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("create") => match self.group_create(network, next, groups.len()).await {
                    Some((said, back)) => {
                        note = said;
                        reply = back;
                    }
                    None => return,
                },
                Some(id) if id.starts_with("group:") => {
                    let Some(group) = groups.iter().find(|g| g["id"] == id[6..]).cloned() else {
                        reply = Some(next);
                        continue;
                    };
                    match self.group(group, next).await {
                        Some((said, back)) => {
                            note = said;
                            reply = back;
                        }
                        None => return,
                    }
                }
                _ => reply = Some(next),
            }
        }
    }

    /// The endpoints a group can hold: those that switch and serve the Groups cluster, or
    /// switch where the interview listed no clusters.
    fn group_candidates(known: &[Known]) -> Vec<(String, Uuid)> {
        let mut out = Vec::new();
        for k in known {
            let fitting: Vec<&Endpoint> = k
                .endpoints
                .iter()
                .filter(|e| e.light && (e.inputs.is_empty() || e.inputs.contains(&GROUPS)))
                .collect();
            for e in &fitting {
                out.push((k.endpoint_label(e, fitting.len() > 1), e.component));
            }
        }
        out
    }

    async fn group_create(
        &mut self,
        network: Uuid,
        reply: Reply<SetupStep>,
        groups: usize,
    ) -> Option<(Option<String>, Option<Reply<SetupStep>>)> {
        let known: Vec<Known> = self
            .known()
            .await
            .into_iter()
            .filter(|k| k.network == network)
            .collect();
        let candidates = Self::group_candidates(&known);
        if candidates.is_empty() {
            let (_, back) = self
                .ask(
                    reply,
                    Step::error(
                        "No light can join a group yet",
                        Some("A group holds lights, plugs and relays: pair one first.".into()),
                    ),
                )
                .await?;
            return Some((None, Some(back)));
        }
        let entries: Vec<(String, bool)> =
            candidates.iter().map(|(l, _)| (l.clone(), false)).collect();
        let mut form = pick_form("Choose its members.", &entries);
        form["properties"]["label"] = json!({"type": "string", "title": "Label", "minLength": 1, "maxLength": 64,
            "default": format!("Group {}", groups + 1)});
        form["required"] = json!(["label"]);
        if let Some(order) = form["order"].as_array_mut() {
            order.insert(0, json!("label"));
        }
        let (input, next) = self
            .ask(
                reply,
                Step::form(
                    "Make a Zigbee group",
                    Some("Give it a label and choose up to 32 members.".into()),
                    form,
                ),
            )
            .await?;
        let label = text_input(&input, "label", 64);
        let members: Vec<Uuid> = picked(&input, candidates.len())
            .into_iter()
            .map(|i| candidates[i].1)
            .collect();
        if label.is_empty() || members.is_empty() || members.len() > crate::groups::MAX_MEMBERS {
            let (_, back) = self
                .ask(
                    next,
                    Step::error(
                        "The group was not made",
                        Some("Give it a label and choose 1 to 32 members.".into()),
                    ),
                )
                .await?;
            return Some((None, Some(back)));
        }
        let confirm = Step::choice(
            format!("Make the group \"{label}\"?"),
            Some(format!(
                "HomeSM makes the group on the network and adds its {} member(s); each device stores the group itself.",
                members.len()
            )),
            vec![
                choice("make", "Make it", None),
                choice("back", "Back", None),
            ],
        );
        let (input, next) = self.ask(next, confirm).await?;
        if chosen(&input).as_deref() != Some("make") {
            return Some((None, Some(next)));
        }
        self.progress(
            next,
            "Making the group",
            "Each member is told to join the group.",
        );
        let said = match self
            .run_on(
                ("network", network),
                "group.create",
                json!({"name": label, "members": members}),
                60_000,
                None,
            )
            .await
        {
            Ok(_) => format!("The group \"{label}\" was made."),
            Err(message) => format!("The group \"{label}\" was not made: {message}"),
        };
        Some((Some(said), None))
    }

    /// One group: rename it, add or remove members, or remove it.
    async fn group(
        &mut self,
        group: Value,
        reply: Reply<SetupStep>,
    ) -> Option<(Option<String>, Option<Reply<SetupStep>>)> {
        let id: Uuid = group["id"].as_str().and_then(|s| s.parse().ok())?;
        let network: Uuid = group["network_id"].as_str().and_then(|s| s.parse().ok())?;
        let label = group["name"].as_str().unwrap_or("Group").to_owned();
        let members: Vec<Uuid> = group["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str().and_then(|s| s.parse().ok()))
            .collect();
        let confirmed: BTreeSet<&str> = group["confirmed_members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let known: Vec<Known> = self
            .known()
            .await
            .into_iter()
            .filter(|k| k.network == network)
            .collect();
        let name_of = |component: &Uuid| {
            known
                .iter()
                .find_map(|k| {
                    let e = k
                        .endpoints
                        .iter()
                        .find(|e| e.components.contains(component))?;
                    Some(k.endpoint_label(e, k.endpoints.iter().filter(|e| e.light).count() > 1))
                })
                .unwrap_or_else(|| "A device that left the network".to_owned())
        };
        let mut table = Table::new(vec![
            Column::new("member", "Member"),
            Column::new("state", "State").key("result"),
        ]);
        for m in &members {
            let status = if confirmed.contains(m.to_string().as_str()) {
                Cell::status(CellStatus::Ok, Some("Confirmed".into()))
            } else {
                Cell::status(CellStatus::Warning, Some("Not confirmed yet".into()))
            };
            table.push([("member", Cell::text(name_of(m))), ("state", status)]);
        }
        let menu = Step::choice(
            label.clone(),
            Some(format!(
                "Zigbee group {} with {} member(s).",
                group["zigbee_group_id"].as_u64().unwrap_or_default(),
                members.len()
            )),
            vec![
                choice("add", "Add members", None),
                choice("drop", "Remove members", None),
                choice(
                    "rename",
                    "Change its label",
                    Some("zeesm's own label; HomeSM keeps its own names."),
                ),
                choice("remove", "Remove the group", None),
                choice("back", "Back to the groups", None),
            ],
        )
        .with_table(table);
        let (input, next) = self.ask(reply, menu).await?;
        let revision = group["revision"].as_str().map(str::to_owned);
        match chosen(&input).as_deref() {
            Some("rename") => {
                let form = Step::form(
                    "Change the group's label",
                    Some("Saving changes zeesm's label of the group; its members stay.".into()),
                    json!({"type": "object", "required": ["label"], "properties": {
                        "label": {"type": "string", "title": "Label", "minLength": 1, "maxLength": 64, "default": label}}}),
                );
                let (input, next) = self.ask(next, form).await?;
                let new = text_input(&input, "label", 64);
                if new.is_empty() {
                    return Some((None, Some(next)));
                }
                self.progress(next, "Changing the label", "");
                let said = match self
                    .run_on(
                        ("group", id),
                        "group.rename",
                        json!({"name": new}),
                        20_000,
                        revision,
                    )
                    .await
                {
                    Ok(_) => format!("The group is labelled \"{new}\" now."),
                    Err(message) => format!("The label was not changed: {message}"),
                };
                Some((Some(said), None))
            }
            Some(what @ ("add" | "drop")) => {
                let adding = what == "add";
                let candidates: Vec<(String, Uuid)> = if adding {
                    Self::group_candidates(&known)
                        .into_iter()
                        .filter(|(_, c)| !members.contains(c))
                        .collect()
                } else {
                    members.iter().map(|m| (name_of(m), *m)).collect()
                };
                if candidates.is_empty() {
                    return Some((
                        Some(if adding {
                            "No other light can join this group.".to_owned()
                        } else {
                            "The group has no members.".to_owned()
                        }),
                        Some(next),
                    ));
                }
                let entries: Vec<(String, bool)> =
                    candidates.iter().map(|(l, _)| (l.clone(), false)).collect();
                let form = Step::form(
                    if adding {
                        "Add members"
                    } else {
                        "Remove members"
                    },
                    Some(if adding {
                        "Choose the lights to add; a group holds at most 32.".to_owned()
                    } else {
                        "Choose the members to remove; each device is told to leave the group."
                            .to_owned()
                    }),
                    pick_form("", &entries),
                );
                let (input, next) = self.ask(next, form).await?;
                let chosen_members: Vec<Uuid> = picked(&input, candidates.len())
                    .into_iter()
                    .map(|i| candidates[i].1)
                    .collect();
                if chosen_members.is_empty() {
                    return Some((None, Some(next)));
                }
                let new: Vec<Uuid> = if adding {
                    members
                        .iter()
                        .chain(chosen_members.iter())
                        .copied()
                        .collect()
                } else {
                    members
                        .iter()
                        .filter(|m| !chosen_members.contains(m))
                        .copied()
                        .collect()
                };
                if new.len() > crate::groups::MAX_MEMBERS {
                    return Some((Some("A group holds at most 32 members.".into()), Some(next)));
                }
                let confirm = Step::choice(
                    if adding {
                        format!("Add {} member(s) to \"{label}\"?", chosen_members.len())
                    } else {
                        format!(
                            "Remove {} member(s) from \"{label}\"?",
                            chosen_members.len()
                        )
                    },
                    Some(if adding {
                        "Each new member is told to join the group.".to_owned()
                    } else {
                        "Each one is told to leave the group; scenes stored for the group go from it too.".to_owned()
                    }),
                    vec![
                        choice(what, if adding { "Add them" } else { "Remove them" }, None),
                        choice("back", "Back", None),
                    ],
                );
                let (input, next) = self.ask(next, confirm).await?;
                if chosen(&input).as_deref() != Some(what) {
                    return Some((None, Some(next)));
                }
                self.progress(
                    next,
                    "Changing the members",
                    "Each device is told what changed.",
                );
                let said = match self
                    .run_on(
                        ("group", id),
                        "group.members.set",
                        json!({"members": new}),
                        60_000,
                        None,
                    )
                    .await
                {
                    Ok(_) => format!("\"{label}\" has {} member(s) now.", new.len()),
                    Err(message) => format!("The members were not changed: {message}"),
                };
                Some((Some(said), None))
            }
            Some("remove") => {
                let confirm = Step::choice(
                    format!("Remove the group \"{label}\"?"),
                    Some("Its members leave the group. Bindings to the group and scenes stored for it are removed too.".into()),
                    vec![choice("remove", "Remove it", None), choice("back", "Back", None)],
                );
                let (input, next) = self.ask(next, confirm).await?;
                if chosen(&input).as_deref() != Some("remove") {
                    return Some((None, Some(next)));
                }
                self.progress(
                    next,
                    "Removing the group",
                    "Each member is told to leave it.",
                );
                let said = match self
                    .run_on(
                        ("group", id),
                        "group.remove",
                        json!({"detach": true}),
                        60_000,
                        None,
                    )
                    .await
                {
                    Ok(_) => format!("The group \"{label}\" was removed."),
                    Err(message) => format!("The group was not removed: {message}"),
                };
                Some((Some(said), None))
            }
            _ => Some((None, Some(next))),
        }
    }

    // ------------------------------------------------------------ scenes

    pub async fn scenes(mut self, reply: Reply<SetupStep>) {
        let Some((network, _, reply)) = self.managed(reply, true).await else {
            return;
        };
        let mut reply = Some(reply);
        let mut note: Option<String> = None;
        loop {
            let (groups, scenes) = match (
                self.list("groups", None).await,
                self.list("scenes", None).await,
            ) {
                (Ok(g), Ok(s)) => (g, s),
                (Err(message), _) | (_, Err(message)) => {
                    self.close(
                        reply.take(),
                        Step::done("The scenes cannot be read now", Some(message)),
                    );
                    return;
                }
            };
            let groups: Vec<Value> = groups
                .into_iter()
                .filter(|g| g["network_id"] == network.to_string())
                .collect();
            if groups.is_empty() {
                let done = Step::done(
                    "This network has no group yet",
                    Some("A scene is stored in the lights of a group. Make a group first, with \"Zigbee groups\".".into()),
                );
                self.close(reply.take(), done);
                return;
            }
            let device_scenes = |group: &str| -> Vec<Value> {
                scenes
                    .iter()
                    .filter(|s| s["execution"] == "device" && s["group_id"] == group)
                    .cloned()
                    .collect()
            };
            let mut choices = Vec::new();
            for g in &groups {
                let id = g["id"].as_str().unwrap_or_default();
                let count = device_scenes(id).len();
                choices.push(choice(
                    &format!("group:{id}"),
                    g["name"].as_str().unwrap_or("Group"),
                    Some(&format!("{count} scene(s)")),
                ));
            }
            let mut text = "A scene is stored in each light of a group: recalling it sets every light at once, also from a remote bound to the group, without HomeSM. Choose the group.".to_owned();
            if let Some(note) = note.take() {
                text = format!("{note} {text}");
            }
            let pick = Step::choice("Scenes stored in the lights", Some(text), choices);
            let Some((input, next)) = self.show(reply.take(), pick).await else {
                return;
            };
            let Some(group) = chosen(&input)
                .and_then(|id| id.strip_prefix("group:").map(str::to_owned))
                .and_then(|id| groups.iter().find(|g| g["id"] == id.as_str()).cloned())
            else {
                reply = Some(next);
                continue;
            };
            let group_id = group["id"].as_str().unwrap_or_default().to_owned();
            match self
                .group_scenes(network, &group, device_scenes(&group_id), next)
                .await
            {
                Some((said, back)) => {
                    note = said;
                    reply = back;
                }
                None => return,
            }
        }
    }

    async fn group_scenes(
        &mut self,
        network: Uuid,
        group: &Value,
        scenes: Vec<Value>,
        reply: Reply<SetupStep>,
    ) -> Option<(Option<String>, Option<Reply<SetupStep>>)> {
        let label = group["name"].as_str().unwrap_or("Group").to_owned();
        let mut table = Table::new(vec![
            Column::new("scene", "Scene"),
            Column::new("number", "Number"),
            Column::new("lights", "Lights"),
            Column::new("state", "State").key("result"),
        ]);
        let mut choices = Vec::new();
        for s in &scenes {
            let name = s["name"].as_str().unwrap_or("Scene").to_owned();
            let number = s["zigbee_scene_id"].as_u64().unwrap_or_default();
            let lights: BTreeSet<&str> = s["targets"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["component_id"].as_str())
                .collect();
            table.push([
                ("scene", Cell::text(&name)),
                ("number", Cell::number(number as f64, None)),
                ("lights", Cell::number(lights.len() as f64, None)),
                (
                    "state",
                    record_status(s["status"].as_str().unwrap_or_default()),
                ),
            ]);
            if let Some(id) = s["id"].as_str() {
                choices.push(choice(
                    &format!("scene:{id}"),
                    &name,
                    Some(&format!("Scene {number}")),
                ));
            }
        }
        choices.push(choice(
            "store",
            "Store how the lights are now",
            Some("As a new scene of this group."),
        ));
        choices.push(choice("back", "Back to the groups", None));
        let text = if scenes.is_empty() {
            format!("\"{label}\" has no scene yet.")
        } else {
            format!("The scenes stored in the lights of \"{label}\".")
        };
        let menu =
            Step::choice(format!("Scenes of \"{label}\""), Some(text), choices).with_table(table);
        let (input, next) = self.ask(reply, menu).await?;
        let used: BTreeSet<u64> = scenes
            .iter()
            .filter_map(|s| s["zigbee_scene_id"].as_u64())
            .collect();
        match chosen(&input).as_deref() {
            Some("store") => {
                let free = (1..=255u64).find(|n| !used.contains(n)).unwrap_or(1);
                self.scene_store(network, group, None, free, next).await
            }
            Some(id) if id.starts_with("scene:") => {
                let scene = scenes.iter().find(|s| s["id"] == id[6..])?.clone();
                let name = scene["name"].as_str().unwrap_or("Scene").to_owned();
                let scene_id: Uuid = scene["id"].as_str().and_then(|s| s.parse().ok())?;
                let menu = Step::choice(
                    name.clone(),
                    Some(format!(
                        "Scene {} of \"{label}\".",
                        scene["zigbee_scene_id"].as_u64().unwrap_or_default()
                    )),
                    vec![
                        choice(
                            "recall",
                            "Recall it now",
                            Some("The group's lights change to the scene."),
                        ),
                        choice("store", "Store how the lights are now in it", None),
                        choice("remove", "Remove it", None),
                        choice("back", "Back to the groups", None),
                    ],
                );
                let (input, next) = self.ask(next, menu).await?;
                match chosen(&input).as_deref() {
                    Some("recall") => {
                        self.progress(next, "Recalling the scene", "");
                        let said = match self
                            .run_on(("scene", scene_id), "scene.recall", json!({}), 20_000, None)
                            .await
                        {
                            Ok(_) => format!("\"{name}\" was recalled."),
                            Err(message) => format!("\"{name}\" was not recalled: {message}"),
                        };
                        Some((Some(said), None))
                    }
                    Some("store") => {
                        let number = scene["zigbee_scene_id"].as_u64().unwrap_or(1);
                        self.scene_store(network, group, Some((scene_id, name)), number, next)
                            .await
                    }
                    Some("remove") => {
                        let confirm = Step::choice(
                            format!("Remove the scene \"{name}\"?"),
                            Some("Each light of the group forgets it.".into()),
                            vec![
                                choice("remove", "Remove it", None),
                                choice("back", "Back", None),
                            ],
                        );
                        let (input, next) = self.ask(next, confirm).await?;
                        if chosen(&input).as_deref() != Some("remove") {
                            return Some((None, Some(next)));
                        }
                        self.progress(
                            next,
                            "Removing the scene",
                            "Each light is told to forget it.",
                        );
                        let said = match self
                            .run_on(("scene", scene_id), "scene.remove", json!({}), 60_000, None)
                            .await
                        {
                            Ok(_) => format!("\"{name}\" was removed."),
                            Err(message) => format!("\"{name}\" was not removed: {message}"),
                        };
                        Some((Some(said), None))
                    }
                    _ => Some((None, Some(next))),
                }
            }
            _ => Some((None, Some(next))),
        }
    }

    /// Stores the group's lights as they are now: a new scene, or `existing` again.
    async fn scene_store(
        &mut self,
        network: Uuid,
        group: &Value,
        existing: Option<(Uuid, String)>,
        number: u64,
        reply: Reply<SetupStep>,
    ) -> Option<(Option<String>, Option<Reply<SetupStep>>)> {
        let label = group["name"].as_str().unwrap_or("Group").to_owned();
        let members: BTreeSet<Uuid> = group["members"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m.as_str().and_then(|s| s.parse().ok()))
            .collect();
        // Each member is one light's endpoint; zeesm takes what each light is now.
        let lights = members.len();
        if lights == 0 {
            return Some((
                Some(format!("\"{label}\" has no lights: add some first.")),
                Some(reply),
            ));
        }
        let (name, number, next) = match &existing {
            Some((_, name)) => (name.clone(), number, reply),
            None => {
                let form = Step::form(
                    "A new scene",
                    Some(format!(
                        "Its label, and the number the lights store it under in \"{label}\"."
                    )),
                    json!({"type": "object", "required": ["label", "number"], "order": ["label", "number"], "properties": {
                        "label": {"type": "string", "title": "Label", "minLength": 1, "maxLength": 64, "default": format!("Scene {number}")},
                        "number": {"type": "integer", "title": "Scene number", "minimum": 1, "maximum": 255, "default": number}}}),
                );
                let (input, next) = self.ask(reply, form).await?;
                let name = text_input(&input, "label", 64);
                let number = input
                    .get("number")
                    .and_then(Value::as_u64)
                    .filter(|n| (1..=255).contains(n));
                match (name.is_empty(), number) {
                    (false, Some(number)) => (name, number, next),
                    _ => {
                        return Some((
                            Some("Give the scene a label and a number from 1 to 255.".into()),
                            Some(next),
                        ));
                    }
                }
            }
        };
        let confirm = Step::choice(
            format!("Store \"{name}\" in {lights} light(s)?"),
            Some(format!(
                "Each light of \"{label}\" stores its on/off, brightness and colour as they are now, as scene {number}."
            )),
            vec![
                choice("store", "Store it", None),
                choice("back", "Back", None),
            ],
        );
        let (input, next) = self.ask(next, confirm).await?;
        if chosen(&input).as_deref() != Some("store") {
            return Some((None, Some(next)));
        }
        self.progress(
            next,
            "Storing the scene",
            "Each light stores how it is now.",
        );
        let arguments = json!({"name": name, "execution": "device", "group_id": group["id"],
            "zigbee_scene_id": number, "capture": true});
        let target = match &existing {
            Some((id, _)) => ("scene", *id),
            None => ("network", network),
        };
        let said = match self
            .run_on(target, "scene.store", arguments, 60_000, None)
            .await
        {
            Ok(_) => format!("\"{name}\" was stored in the lights."),
            Err(message) => format!("\"{name}\" was not stored: {message}"),
        };
        Some((Some(said), None))
    }

    // ------------------------------------------------------------ bindings

    pub async fn bindings(mut self, reply: Reply<SetupStep>) {
        let Some((network, _, reply)) = self.managed(reply, true).await else {
            return;
        };
        let mut reply = Some(reply);
        let mut note: Option<String> = None;
        loop {
            let (bindings, groups) = match (
                self.list("bindings", None).await,
                self.list("groups", None).await,
            ) {
                (Ok(b), Ok(g)) => (b, g),
                (Err(message), _) | (_, Err(message)) => {
                    self.close(
                        reply.take(),
                        Step::done("The bindings cannot be read now", Some(message)),
                    );
                    return;
                }
            };
            let known: Vec<Known> = self
                .known()
                .await
                .into_iter()
                .filter(|k| k.network == network)
                .collect();
            let groups: Vec<Value> = groups
                .into_iter()
                .filter(|g| g["network_id"] == network.to_string())
                .collect();
            let endpoint_name = |component: &str| -> String {
                known
                    .iter()
                    .find_map(|k| {
                        let e = k
                            .endpoints
                            .iter()
                            .find(|e| e.components.iter().any(|c| c.to_string() == component))?;
                        Some(k.endpoint_label(e, k.endpoints.len() > 1))
                    })
                    .unwrap_or_else(|| "A device that left the network".to_owned())
            };
            // Bindings to a light or a group; those to the coordinator carry reports.
            let shown: Vec<&Value> = bindings
                .iter()
                .filter(|b| {
                    b["network_id"] == network.to_string() && b["destination"]["kind"] != "network"
                })
                .collect();
            let mut table = Table::new(vec![
                Column::new("from", "From"),
                Column::new("sends", "Sends"),
                Column::new("to", "To"),
                Column::new("state", "State").key("result"),
            ]);
            let mut choices = vec![choice("bind", "Bind a remote or switch", None)];
            for b in &shown {
                let from = endpoint_name(b["source"].as_str().unwrap_or_default());
                let cluster = b["cluster"].as_u64().unwrap_or_default();
                let sends = BOUND
                    .iter()
                    .find(|(c, _, _)| u64::from(*c) == cluster)
                    .map_or_else(
                        || format!("Cluster 0x{cluster:04x}"),
                        |(_, _, name)| (*name).to_owned(),
                    );
                let to_id = b["destination"]["id"].as_str().unwrap_or_default();
                let to = if b["destination"]["kind"] == "group" {
                    groups
                        .iter()
                        .find(|g| g["id"] == to_id)
                        .and_then(|g| g["name"].as_str())
                        .map_or_else(|| "A group".to_owned(), |n| format!("Group \"{n}\""))
                } else {
                    endpoint_name(to_id)
                };
                table.push([
                    ("from", Cell::text(&from)),
                    ("sends", Cell::text(&sends)),
                    ("to", Cell::text(&to)),
                    (
                        "state",
                        record_status(b["status"].as_str().unwrap_or_default()),
                    ),
                ]);
                if let Some(id) = b["id"].as_str() {
                    choices.push(choice(
                        &format!("binding:{id}"),
                        &format!("Remove: {from} to {to}"),
                        Some(&sends),
                    ));
                }
            }
            let mut text = "A binding makes a remote or switch send its commands straight to a light or a group, without HomeSM: it keeps working while HomeSM is off.".to_owned();
            if shown.is_empty() {
                text.push_str(" This network has no binding yet.");
            }
            if let Some(note) = note.take() {
                text = format!("{note} {text}");
            }
            let list =
                Step::choice("Bindings", Some(clip_to(text, 600)), choices).with_table(table);
            let Some((input, next)) = self.show(reply.take(), list).await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("bind") => match self.bind(network, &known, next).await {
                    Some((said, back)) => {
                        note = said;
                        reply = back;
                    }
                    None => return,
                },
                Some(id) if id.starts_with("binding:") => {
                    let Some(binding) = shown.iter().find(|b| b["id"] == id[8..]) else {
                        reply = Some(next);
                        continue;
                    };
                    let binding_id: Option<Uuid> =
                        binding["id"].as_str().and_then(|s| s.parse().ok());
                    let from = endpoint_name(binding["source"].as_str().unwrap_or_default());
                    let confirm = Step::choice(
                        "Remove this binding?",
                        Some(format!(
                            "{from} stops sending these commands straight to it. A battery remote must be awake: press a button on it just before."
                        )),
                        vec![
                            choice("remove", "Remove it", None),
                            choice("back", "Back", None),
                        ],
                    );
                    let Some((input, next)) = self.ask(next, confirm).await else {
                        return;
                    };
                    match (chosen(&input).as_deref(), binding_id) {
                        (Some("remove"), Some(binding_id)) => {
                            self.progress(
                                next,
                                "Removing the binding",
                                "The remote or switch is told to forget it.",
                            );
                            note = Some(
                                match self
                                    .run_on(
                                        ("binding", binding_id),
                                        "binding.remove",
                                        json!({}),
                                        30_000,
                                        None,
                                    )
                                    .await
                                {
                                    Ok(_) => "The binding was removed.".to_owned(),
                                    Err(message) => {
                                        format!("The binding was not removed: {message}")
                                    }
                                },
                            );
                        }
                        _ => reply = Some(next),
                    }
                }
                _ => reply = Some(next),
            }
        }
    }

    /// Binds a remote's or switch's endpoint to a light or a group, as zeesm's direct control
    /// offers them (`direct_control::query`, the API's `direct-control` collection): the
    /// endpoints that send On/Off (with Level and Colour where they send them), the lights that
    /// take them with the commands both have, and the groups whose lights it reaches.
    async fn bind(
        &mut self,
        network: Uuid,
        known: &[Known],
        reply: Reply<SetupStep>,
    ) -> Option<(Option<String>, Option<Reply<SetupStep>>)> {
        let controllers = match self.list("direct-control", None).await {
            Ok(items) => items,
            Err(message) => {
                let (_, back) = self
                    .ask(
                        reply,
                        Step::error("The remotes cannot be read now", Some(message)),
                    )
                    .await?;
                return Some((None, Some(back)));
            }
        };
        // Sources: each controlling endpoint of the network's devices.
        let mut sources: Vec<(String, String, Value)> = Vec::new();
        for item in controllers
            .iter()
            .filter(|i| i["network_id"] == network.to_string())
        {
            let controls = item["controls"].as_array().map_or(&[][..], Vec::as_slice);
            for control in controls {
                let component = control["component_id"].as_str().unwrap_or_default();
                sources.push((
                    endpoint_label(known, component, controls.len() > 1),
                    item["resource_id"].as_str().unwrap_or_default().to_owned(),
                    control.clone(),
                ));
            }
        }
        if sources.is_empty() {
            let (_, back) = self
                .ask(
                    reply,
                    Step::error(
                        "No remote or switch can be bound",
                        Some(
                            "None of this network's devices sends on/off commands of its own."
                                .into(),
                        ),
                    ),
                )
                .await?;
            return Some((None, Some(back)));
        }
        let choices = sources
            .iter()
            .enumerate()
            .map(|(i, (label, _, control))| {
                let what: Vec<&str> = BOUND
                    .iter()
                    .filter(|(c, _, _)| clusters(&control["clusters"]).contains(c))
                    .map(|(_, _, n)| *n)
                    .collect();
                choice(
                    &format!("from:{i}"),
                    label,
                    Some(&format!("Sends: {}", what.join(", "))),
                )
            })
            .chain([choice("back", "Back", None)])
            .collect();
        let (input, next) = self
            .ask(
                reply,
                Step::choice(
                    "Which remote or switch?",
                    Some("Choose what sends the commands.".into()),
                    choices,
                ),
            )
            .await?;
        let Some((from, resource, control)) = chosen(&input)
            .and_then(|id| {
                id.strip_prefix("from:")
                    .and_then(|i| i.parse::<usize>().ok())
            })
            .and_then(|i| sources.get(i))
            .cloned()
        else {
            return Some((None, Some(next)));
        };
        let source = control["component_id"].clone();
        let sent = clusters(&control["clusters"]);
        // Destinations: the groups whose lights it reaches, then each light that takes what it
        // sends, with the commands both have.
        let view = match self.ctx.query("direct-control", resource).await {
            Ok(view) => view,
            Err(message) => {
                let (_, back) = self
                    .ask(
                        next,
                        Step::error("The remote cannot be read now", Some(message)),
                    )
                    .await?;
                return Some((None, Some(back)));
            }
        };
        let offered = view["controls"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["component_id"] == source)
            .cloned()
            .unwrap_or(Value::Null);
        let mut targets: Vec<(String, &'static str, Value, Vec<u16>)> = Vec::new();
        for g in offered["groups"].as_array().into_iter().flatten() {
            let label = format!("Group \"{}\"", g["name"].as_str().unwrap_or("Group"));
            targets.push((label, "group", g["id"].clone(), sent.clone()));
        }
        let lights = offered["targets"].as_array().map_or(&[][..], Vec::as_slice);
        for t in lights {
            let component = t["component_id"].as_str().unwrap_or_default();
            let several = lights
                .iter()
                .filter(|o| o["resource_id"] == t["resource_id"])
                .count()
                > 1;
            targets.push((
                endpoint_label(known, component, several),
                "component",
                t["component_id"].clone(),
                clusters(&t["clusters"]),
            ));
        }
        targets.truncate(homesm_protocol::MAX_TABLE_ROWS);
        if targets.is_empty() {
            let (_, back) = self
                .ask(
                    next,
                    Step::error(
                        "Nothing to bind it to",
                        Some("Pair a light or make a group first.".into()),
                    ),
                )
                .await?;
            return Some((None, Some(back)));
        }
        let choices = targets
            .iter()
            .enumerate()
            .map(|(i, (label, _, _, _))| choice(&format!("to:{i}"), label, None))
            .chain([choice("back", "Back", None)])
            .collect();
        let (input, next) = self
            .ask(
                next,
                Step::choice(
                    format!("Bind {from} to what?"),
                    Some("A light, a plug or a group.".into()),
                    choices,
                ),
            )
            .await?;
        let Some((to, kind, destination, serves)) = chosen(&input)
            .and_then(|id| id.strip_prefix("to:").and_then(|i| i.parse::<usize>().ok()))
            .and_then(|i| targets.get(i))
            .cloned()
        else {
            return Some((None, Some(next)));
        };
        let both: Vec<(u16, &str, &str)> = BOUND
            .iter()
            .filter(|(c, _, _)| sent.contains(c) && serves.contains(c))
            .copied()
            .collect();
        if both.is_empty() {
            return Some((
                Some(format!("{from} sends nothing {to} takes.")),
                Some(next),
            ));
        }
        let mut properties = Map::new();
        for (_, key, name) in &both {
            properties.insert(
                (*key).into(),
                json!({"type": "boolean", "title": name, "default": true}),
            );
        }
        let form = Step::form(
            "What should it send?",
            Some(format!("The commands {from} sends straight to {to}.")),
            json!({"type": "object", "properties": properties, "order": both.iter().map(|(_, k, _)| *k).collect::<Vec<_>>()}),
        );
        let (input, next) = self.ask(next, form).await?;
        let clusters: Vec<(u16, &str)> = both
            .iter()
            .filter(|(_, key, _)| input.get(*key).and_then(Value::as_bool) != Some(false))
            .map(|(c, _, n)| (*c, *n))
            .collect();
        if clusters.is_empty() {
            return Some((None, Some(next)));
        }
        let names: Vec<&str> = clusters.iter().map(|(_, n)| *n).collect();
        let confirm = Step::choice(
            format!("Bind {from} to {to}?"),
            Some(format!(
                "{from} then sends {} straight to {to}. A battery remote must be awake: press a button on it just before you confirm.",
                names.join(", ").to_lowercase()
            )),
            vec![
                choice("bind", "Bind them", None),
                choice("back", "Back", None),
            ],
        );
        let (input, next) = self.ask(next, confirm).await?;
        if chosen(&input).as_deref() != Some("bind") {
            return Some((None, Some(next)));
        }
        self.progress(
            next,
            "Binding",
            "The remote or switch is told where to send its commands.",
        );
        let mut failed = Vec::new();
        for (cluster, name) in &clusters {
            let arguments = json!({"source": source, "cluster": cluster,
                "destination": {"kind": kind, "id": destination}});
            if let Err(message) = self
                .run_on(("network", network), "binding.set", arguments, 30_000, None)
                .await
            {
                failed.push(format!("{name}: {message}"));
            }
        }
        let said = if failed.is_empty() {
            format!("{from} is bound to {to}.")
        } else {
            clip_to(
                format!("Not every binding was made. {}", failed.join(" ")),
                300,
            )
        };
        Some((Some(said), None))
    }

    // ------------------------------------------------------------ the check-up

    pub async fn checkup(mut self, reply: Reply<SetupStep>) {
        let Some((network, _, reply)) = self.managed(reply, false).await else {
            return;
        };
        let mut reply = Some(reply);
        loop {
            let step = match self.ctx.query("checkup", network.to_string()).await {
                Ok(record) => {
                    let known: Vec<Known> = self
                        .known()
                        .await
                        .into_iter()
                        .filter(|k| k.network == network)
                        .collect();
                    checkup_step(&record, &known)
                }
                Err(message) => Step::error("The check-up did not run", Some(message)),
            };
            let Some((input, next)) = self.show(reply.take(), step).await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("map") => {
                    self.progress(
                        next,
                        "Reading the network map",
                        "The coordinator and every router say which devices they hear. Nothing is changed.",
                    );
                    if let Err(message) = self
                        .run_network(network, "network.map.scan", json!({}), 120_000)
                        .await
                    {
                        self.later(Step::error("The map was not read", Some(message)));
                        let Some((_, back)) = self.next().await else {
                            return;
                        };
                        reply = Some(back);
                    }
                }
                Some("done") => {
                    let _ = next.send(Ok(self.step(Step::done("The check-up is done", None))));
                    return;
                }
                _ => reply = Some(next),
            }
        }
    }

    // ------------------------------------------------------------ the map

    pub async fn map(mut self, reply: Reply<SetupStep>) {
        let Some((network, record, reply)) = self.managed(reply, true).await else {
            return;
        };
        // The coordinator as zeesm records it.
        let coordinator = record["coordinator_identity"]["coordinator_ieee"]
            .as_str()
            .map(str::to_owned);
        let known: Vec<Known> = self
            .known()
            .await
            .into_iter()
            .filter(|k| k.network == network)
            .collect();
        let pages = self
            .list("topology", Some(network.to_string()))
            .await
            .unwrap_or_default();
        let read_at = pages
            .iter()
            .find(|p| p["kind"] == "summary")
            .and_then(|p| p["completed_at"].as_str())
            .map(str::to_owned);
        let mut choices = vec![choice(
            "scan",
            "Read the map now",
            Some("Nothing is changed; on a large network this takes up to a minute."),
        )];
        if read_at.is_some() {
            choices.push(choice("show", "Show the map read before", None));
        }
        let mut text = "HomeSM asks the coordinator and every router which devices they hear, and how well (their neighbour tables).".to_owned();
        if let Some(at) = &read_at {
            text.push_str(&format!(" The map was last read at {at}."));
        }
        let intro = Step::choice("Who is connected to whom", Some(text), choices);
        let mut reply = Some(reply);
        loop {
            let Some((input, next)) = self.show(reply.take(), intro.clone()).await else {
                return;
            };
            match chosen(&input).as_deref() {
                Some("scan") => {
                    self.progress(
                        next,
                        "Reading the network map",
                        "The coordinator and every router say which devices they hear.",
                    );
                    let step = match self
                        .run_network(network, "network.map.scan", json!({}), 120_000)
                        .await
                    {
                        Ok(_) => match self.list("topology", Some(network.to_string())).await {
                            Ok(pages) => map_step(&pages, &known, coordinator.as_deref()),
                            Err(message) => Step::error("The map cannot be read", Some(message)),
                        },
                        Err(message) => Step::error("The map was not read", Some(message)),
                    };
                    let error = step.kind == homesm_protocol::StepKind::Error;
                    self.later(step);
                    if !error {
                        return;
                    }
                    let Some((_, back)) = self.next().await else {
                        return;
                    };
                    reply = Some(back);
                }
                Some("show") if read_at.is_some() => {
                    let _ = next.send(Ok(self.step(map_step(
                        &pages,
                        &known,
                        coordinator.as_deref(),
                    ))));
                    return;
                }
                _ => reply = Some(next),
            }
        }
    }
}

// ---------------------------------------------------------------- steps from records

/// What a scan of the network's channels advises, by zeesm's recommendation and levels.
#[derive(Debug, PartialEq)]
enum Advice {
    /// The channel the network runs on is zeesm's recommendation, or quiet already.
    Good,
    /// zeesm recommends channel `to`; `quieter` where it measured less energy there.
    Move { to: u64, quieter: bool },
    /// The radio gave no readings.
    Unmeasured,
}

fn channel_advice(result: &Value, current: u64) -> Advice {
    let Some(to) = result["recommended_channel"].as_u64() else {
        return Advice::Unmeasured;
    };
    let reading = |channel: u64| {
        result["channels"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|c| c["channel"].as_u64() == Some(channel))
    };
    let energy = |channel: u64| reading(channel).and_then(|c| c["energy"].as_u64());
    let quiet = reading(current).is_some_and(|c| c["level"] == "quiet");
    if to == current || quiet {
        return Advice::Good;
    }
    Advice::Move {
        to,
        quieter: matches!((energy(to), energy(current)), (Some(to), Some(now)) if to < now),
    }
}

/// A Touchlink device for people: its kind and the end of its address.
fn touchlink_name(device: &Value) -> String {
    let kind = match device["logical_type"].as_str() {
        Some("end_device") => "Remote",
        Some("coordinator") => "Coordinator",
        _ if device["profile_id"] == 0xc05e || device["rx_on_when_idle"] == true => "Light",
        _ => "Device",
    };
    format!(
        "{kind} {}",
        short(device["ieee"].as_str().unwrap_or_default())
    )
}

/// What a Touchlink scan found, as a table and a choice; each entry's id is the device's
/// IEEE address, its id in this module once it joins.
fn found_step(found: &[Value], own: Option<&str>) -> Step {
    let mut table = Table::new(vec![
        Column::new("device", "Device"),
        Column::new("channel", "Channel"),
        Column::new("signal", "Signal"),
        Column::new("network", "Network").key("result"),
    ]);
    let mut choices = Vec::new();
    for d in found {
        let Some(ieee) = d["ieee"].as_str() else {
            continue;
        };
        let name = touchlink_name(d);
        let (status, where_) = if own.is_some_and(|o| d["extended_pan_id"].as_str() == Some(o)) {
            (CellStatus::Ok, "This network")
        } else if d["factory_new"] == true {
            (CellStatus::Ok, "None (factory new)")
        } else {
            (CellStatus::Warning, "Another network")
        };
        let mut row = vec![
            ("device", Cell::text(&name)),
            ("network", Cell::status(status, Some(where_.into()))),
        ];
        if let Some(channel) = d["channel"].as_f64() {
            row.push(("channel", Cell::number(channel, None)));
        }
        if let Some(rssi) = d["rssi_dbm"].as_f64() {
            row.push(("signal", Cell::number(rssi, Some("dbm"))));
        }
        table.push(row);
        choices.push(choice(
            ieee,
            &name,
            Some(&format!("{where_}, channel {}", d["channel"])),
        ));
    }
    let text = if found.is_empty() {
        "Nothing answered. Hold the device within 10 cm of the radio, switch it on (a light: off and on again), and look again.".to_owned()
    } else {
        format!(
            "{} device(s) answered. Choose one to make it blink, add it or reset it.",
            found.len()
        )
    };
    choices.push(choice("scan", "Look again", None));
    choices.push(choice(
        "address",
        "A Philips Hue light by its serial number",
        Some("For a light that did not answer."),
    ));
    Step::choice("Devices found by Touchlink", Some(text), choices).with_table(table)
}

/// The check-up as a table of the devices it names, with what was found.
fn checkup_step(record: &Value, known: &[Known]) -> Step {
    let label = |resource: &Value| -> String {
        let id = resource["id"].as_str().unwrap_or_default();
        known
            .iter()
            .find(|k| k.resource.to_string() == id)
            .map_or_else(
                || "A device that left the network".to_owned(),
                |k| k.label.clone(),
            )
    };
    let mut table = Table::new(vec![
        Column::new("device", "Device"),
        Column::new("found", "What was found").key("result"),
        Column::new("lqi", "Link quality"),
        Column::new("signal", "Signal"),
    ]);
    let mut notes = Vec::new();
    let mut listed = BTreeSet::new();
    let mut map_old = false;
    for f in record["findings"].as_array().into_iter().flatten() {
        let params = &f["params"];
        // zeesm's own rating: a finding that needs attention is a warning, a tip is fine.
        let status = match f["severity"].as_str() {
            Some("attention") => CellStatus::Warning,
            _ => CellStatus::Ok,
        };
        let text = match f["code"].as_str().unwrap_or_default() {
            "offline_now" => "Not heard from: offline".to_owned(),
            "unstable_device" => String::new(),
            "weak_signal" => "Weak link".to_owned(),
            "not_in_map" => "No router lists it in the map".to_owned(),
            "single_parent" => {
                notes.push(format!(
                    "{} carries {} battery device(s) alone; a plugged-in device near them would share the load.",
                    label(&params["router"]),
                    params["count"]
                ));
                continue;
            }
            "few_routers" => {
                notes.push(format!(
                    "{} battery device(s) rely on {} router(s): plugged-in lights or plugs relay for them.",
                    params["battery_devices"], params["routers"]
                ));
                continue;
            }
            "stale_or_missing_map" => {
                map_old = true;
                notes.push(if params["map"] == "missing" {
                    "No network map was read yet: read it to see weak links between routers."
                        .to_owned()
                } else {
                    "The network map is more than a week old.".to_owned()
                });
                continue;
            }
            "network_not_running" => {
                notes.push("The network is not running: devices cannot be heard.".to_owned());
                continue;
            }
            _ => continue,
        };
        for r in f["resources"].as_array().into_iter().flatten() {
            let text = if text.is_empty() {
                format!(
                    "Went offline {} times since the module started",
                    r["offline_count"]
                )
            } else {
                text.clone()
            };
            let mut row = vec![
                ("device", Cell::text(label(r))),
                ("found", Cell::status(status, Some(text))),
            ];
            if let Some(lqi) = r["lqi"].as_f64() {
                row.push(("lqi", Cell::number(lqi, None)));
            }
            if let Some(rssi) = r["rssi"].as_f64() {
                row.push(("signal", Cell::number(rssi, Some("dbm"))));
            }
            table.push(row);
            if let Some(id) = r["id"].as_str() {
                listed.insert(id.to_owned());
            }
        }
    }
    // Devices not heard from since the network started have no availability yet; zeesm's
    // check-up has no such finding.
    let unheard = table.rows.len();
    for k in known {
        if k.availability == Availability::Unknown && !listed.contains(&k.resource.to_string()) {
            table.push([
                ("device", Cell::text(&k.label)),
                (
                    "found",
                    Cell::status(
                        CellStatus::Warning,
                        Some("Not heard from since the network started".into()),
                    ),
                ),
            ]);
        }
    }
    let attention = record["attention"].as_u64().unwrap_or_default();
    let tips = record["tips"].as_u64().unwrap_or_default();
    let unheard = table.rows.len() - unheard;
    let mut said = vec![];
    if attention > 0 {
        said.push(format!("{attention} finding(s) need attention"));
    }
    if tips > 0 {
        said.push(format!("{tips} tip(s)"));
    }
    if unheard > 0 {
        said.push(format!("{unheard} device(s) not heard from yet"));
    }
    let mut text = format!(
        "{} device(s) checked: {}.",
        record["devices"].as_u64().unwrap_or(known.len() as u64),
        if said.is_empty() {
            "every one is heard well".to_owned()
        } else {
            said.join(", ")
        }
    );
    for note in notes {
        text.push(' ');
        text.push_str(&note);
    }
    let mut choices = vec![choice("again", "Check again", None)];
    if map_old {
        choices.insert(
            0,
            choice(
                "map",
                "Read the network map, then check again",
                Some("Nothing is changed; on a large network this takes up to a minute."),
            ),
        );
    }
    choices.push(choice("done", "Done", None));
    let step = Step::choice("The network's check-up", Some(clip_to(text, 900)), choices);
    if table.rows.is_empty() {
        step
    } else {
        step.with_table(table)
    }
}

/// The network map as a table: each device a router or the coordinator hears, how they are
/// related, and how well it hears it. `coordinator` is the coordinator's IEEE address, as
/// zeesm's record of the network names it.
fn map_step(pages: &[Value], known: &[Known], coordinator: Option<&str>) -> Step {
    let name = |ieee: &str| -> String {
        known
            .iter()
            .find(|k| k.device.eq_ignore_ascii_case(ieee))
            .map_or_else(|| format!("Device {}", short(ieee)), |k| k.label.clone())
    };
    let who = |ieee: &str| -> String {
        if coordinator.is_some_and(|c| c.eq_ignore_ascii_case(ieee)) {
            "The coordinator".to_owned()
        } else {
            name(ieee)
        }
    };
    let mut table = Table::new(vec![
        Column::new("device", "Device"),
        Column::new("role", "Role"),
        Column::new("relation", "Is the"),
        Column::new("to", "Of"),
        Column::new("lqi", "Link quality"),
    ]);
    let mut routers = 0;
    let mut links = 0;
    let mut silent = Vec::new();
    for o in pages
        .iter()
        .filter(|p| p["kind"] == "neighbors")
        .map(|p| &p["observation"])
    {
        let source = o["source_ieee"].as_str().unwrap_or_default();
        if o["error"].is_string() {
            silent.push(who(source));
            continue;
        }
        routers += 1;
        for n in o["neighbors"].as_array().into_iter().flatten() {
            let ieee = n["ieee"].as_str().unwrap_or_default();
            let role = match n["device_type"].as_u64() {
                Some(0) => "Coordinator",
                Some(1) => "Router",
                Some(2) => "End device",
                _ => "Unknown",
            };
            // What the code means is zeesm's (`topology::relationship`); the words are HomeSM's.
            let code = n["relationship"]
                .as_u64()
                .and_then(|c| u8::try_from(c).ok());
            let relation = match code.and_then(crate::topology::relationship) {
                Some("parent") => "Parent",
                Some("child") => "Child",
                Some("sibling") => "Sibling",
                Some("previous_child") => "Former child",
                Some("unauthenticated_child") => "Child not yet authenticated",
                _ => "Neighbour",
            };
            links += 1;
            table.push([
                ("device", Cell::text(who(ieee))),
                ("role", Cell::text(role)),
                ("relation", Cell::text(relation)),
                ("to", Cell::text(who(source))),
                (
                    "lqi",
                    Cell::number(n["lqi"].as_f64().unwrap_or_default(), None),
                ),
            ]);
        }
    }
    let at = pages
        .iter()
        .find(|p| p["kind"] == "summary")
        .and_then(|p| p["completed_at"].as_str())
        .unwrap_or("an unknown time");
    let mut text = format!(
        "Read at {at}: {routers} router(s) answered with {links} link(s). Each row is a device and one that hears it; link quality runs from 0 to 255, higher is better."
    );
    if table.is_full() {
        text.push_str(" Only the first 200 links are shown.");
    }
    if !silent.is_empty() {
        text.push_str(&format!(" Did not answer: {}.", silent.join(", ")));
    }
    Step::done("Who is connected to whom", Some(clip_to(text, 900))).with_table(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(step: &Step) -> Value {
        serde_json::to_value(step).unwrap()
    }

    #[test]
    fn a_device_is_shown_by_maker_model_and_the_end_of_its_address() {
        assert_eq!(
            label(Some("IKEA"), Some("LED1545G12"), "0x000b57fffe8a1c22"),
            "IKEA LED1545G12 · 8a:1c:22"
        );
        // A model that repeats the maker is said once; nothing known is a Zigbee device.
        assert_eq!(
            label(Some("Aqara"), Some("Aqara SJCGQ11LM"), "0x00158d0001020304"),
            "Aqara SJCGQ11LM · 02:03:04"
        );
        assert_eq!(
            label(None, Some(""), "0x00124B0000000003"),
            "Zigbee device · 00:00:03"
        );
    }

    #[test]
    fn a_channel_that_is_recommended_or_quiet_stays_and_a_busy_one_is_offered_the_quieter() {
        let result = |recommended: Value| {
            json!({"channels": [
                {"channel": 11, "energy": 200, "level": "busy"},
                {"channel": 15, "energy": 20, "level": "quiet"},
                {"channel": 22, "energy": 110, "level": "moderate"},
                {"channel": 25, "energy": 10, "level": "quiet"},
                {"channel": 26, "energy": 150, "level": "busy"}],
                "recommended_channel": recommended, "reason": "preferred"})
        };
        // A quiet channel stays, also where zeesm ranks another first.
        assert_eq!(channel_advice(&result(json!(25)), 15), Advice::Good);
        assert_eq!(channel_advice(&result(json!(25)), 25), Advice::Good);
        // A busy channel zeesm advises against is offered the quieter one.
        assert_eq!(
            channel_advice(&result(json!(25)), 22),
            Advice::Move {
                to: 25,
                quieter: true
            }
        );
        // zeesm keeps a busy channel when nothing is clearly better.
        assert_eq!(channel_advice(&result(json!(22)), 22), Advice::Good);
        // An advice to move to a channel that measured no less is not called quieter.
        assert_eq!(
            channel_advice(&result(json!(26)), 11),
            Advice::Move {
                to: 26,
                quieter: true
            }
        );
        assert_eq!(
            channel_advice(&result(json!(11)), 26),
            Advice::Move {
                to: 11,
                quieter: false
            }
        );
        assert_eq!(
            channel_advice(
                &json!({"channels": [], "recommended_channel": null, "reason": "no_readings"}),
                15
            ),
            Advice::Unmeasured
        );
    }

    #[test]
    fn touchlink_finds_are_offered_by_their_address_with_a_way_to_name_a_hue_light() {
        let own = "0x00124b0000abcdef";
        let found = [
            json!({"ieee": "0x0017880100abcdef", "channel": 11, "rssi_dbm": -45, "factory_new": false,
                "logical_type": "router", "rx_on_when_idle": true, "extended_pan_id": "0x1111111111111111"}),
            json!({"ieee": "0x0017880100000001", "channel": 15, "factory_new": false,
                "logical_type": "router", "extended_pan_id": own}),
        ];
        let v = step(&found_step(&found, Some(own)));
        let ids: Vec<&str> = v["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            [
                "0x0017880100abcdef",
                "0x0017880100000001",
                "scan",
                "address"
            ]
        );
        assert_eq!(v["choices"][0]["title"], "Light ab:cd:ef");
        assert_eq!(v["table"]["rows"][0]["network"]["text"], "Another network");
        assert_eq!(v["table"]["rows"][1]["network"]["text"], "This network");
        let none = step(&found_step(&[], Some(own)));
        assert!(
            none["text"]
                .as_str()
                .unwrap()
                .starts_with("Nothing answered")
        );
    }

    fn known(resource: u128, ieee: &str, label: &str) -> Known {
        Known {
            resource: Uuid::from_u128(resource),
            network: Uuid::from_u128(99),
            device: ieee.into(),
            label: label.into(),
            availability: Availability::Online,
            endpoints: vec![],
        }
    }

    #[test]
    fn the_check_up_lists_weak_and_silent_devices_by_what_homesm_shows() {
        let lamp = known(1, "0x0000000000000001", "IKEA LED1545G12 · 00:00:01");
        let mut sensor = known(2, "0x0000000000000002", "Aqara WSDCGQ11LM · 00:00:02");
        sensor.availability = Availability::Unknown;
        let record = json!({"devices": 2, "attention": 1, "tips": 1, "findings": [
            {"code": "weak_signal", "severity": "attention", "params": {"count": 1},
             "resources": [{"id": Uuid::from_u128(1), "name": "zeesm's own name", "lqi": 40, "rssi": -88}]},
            {"code": "stale_or_missing_map", "severity": "tip", "params": {"map": "missing"}, "resources": []}]});
        let v = step(&checkup_step(&record, &[lamp, sensor]));
        let rows = v["table"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2, "{v}");
        assert_eq!(rows[0]["device"]["text"], "IKEA LED1545G12 · 00:00:01");
        assert_eq!(
            rows[0]["found"],
            json!({"kind": "status", "status": "warning", "text": "Weak link"})
        );
        assert_eq!(rows[0]["lqi"]["number"], 40.0);
        assert_eq!(
            rows[1]["found"]["text"],
            "Not heard from since the network started"
        );
        // zeesm's own device names never reach HomeSM.
        assert!(!v.to_string().contains("zeesm's own name"));
        assert_eq!(v["choices"][0]["id"], "map");
        // The counts are zeesm's: one finding needs attention, one is a tip.
        assert!(
            v["text"].as_str().unwrap().starts_with(
                "2 device(s) checked: 1 finding(s) need attention, 1 tip(s), 1 device(s) not heard from yet."
            ),
            "{v}"
        );
        assert!(
            v["text"]
                .as_str()
                .unwrap()
                .contains("No network map was read yet")
        );
    }

    #[test]
    fn the_map_names_the_coordinator_and_each_link_by_its_relation() {
        let lamp = known(1, "0x0000000000000001", "IKEA LED1545G12 · 00:00:01");
        let pages = [
            json!({"kind": "summary", "completed_at": "2026-11-08T10:00:00.000Z"}),
            json!({"kind": "neighbors", "observation": {"source_ieee": "0x00124b0000000000", "source_address": 0,
                "neighbors": [{"ieee": "0x0000000000000001", "device_type": 1, "relationship": 2, "lqi": 200},
                              {"ieee": "0x0000000000000009", "device_type": 2, "relationship": 1, "lqi": 90}]}}),
            json!({"kind": "neighbors", "observation": {"source_ieee": "0x0000000000000001", "source_address": 1234,
                "error": "unreachable", "neighbors": []}}),
        ];
        let v = step(&map_step(&pages, &[lamp], Some("0x00124B0000000000")));
        let rows = v["table"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["device"]["text"], "IKEA LED1545G12 · 00:00:01");
        assert_eq!(rows[0]["to"]["text"], "The coordinator");
        assert_eq!(rows[0]["relation"]["text"], "Sibling");
        assert_eq!(rows[1]["device"]["text"], "Device 00:00:09");
        assert_eq!(rows[1]["relation"]["text"], "Child");
        assert_eq!(rows[1]["role"]["text"], "End device");
        let text = v["text"].as_str().unwrap();
        assert!(
            text.contains("1 router(s) answered with 2 link(s)"),
            "{text}"
        );
        assert!(
            text.contains("Did not answer: IKEA LED1545G12 · 00:00:01."),
            "{text}"
        );
    }

    #[test]
    fn an_endpoint_form_answers_with_the_entries_chosen() {
        let form = pick_form("", &[("A".into(), false), ("B".into(), true)]);
        assert_eq!(form["properties"]["e1"]["default"], true);
        assert_eq!(form["order"], json!(["e0", "e1"]));
        let input = json!({"e0": false, "e1": true, "e7": true});
        assert_eq!(picked(input.as_object().unwrap(), 2), [1]);
    }
}
