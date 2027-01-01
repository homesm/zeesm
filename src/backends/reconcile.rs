//! `device.reconcile` on the native backends. The check reads first, the device's group
//! memberships, then its binding table, then its stored scenes, and only afterwards changes
//! what differs from the records, groups first because a device stores a group's scenes only
//! while it belongs to the group, and reads each change back. The device answers one request
//! before the next is sent, and a request it leaves unanswered ends the check: nothing more is
//! sent to a device that is not listening, and the entries not yet answered stay `unknown`.
use super::{
    groups::{membership_answer, membership_frame, mutation_answer, mutation_frame},
    protocol::{Failure, Manager as Session, NetworkSession},
    scene_fields::{self, Field},
    scenes::{REMOVE, Target, UNSUPPORTED, mutated},
};
use crate::radio::{Command, Event};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The requests of one device check. Once the device leaves one unanswered, no further request
/// is sent: each would wait out its own retries at a device that does not answer.
#[derive(Default)]
pub(super) struct Check {
    unanswered: bool,
}
/// The evidence of an entry the check did not reach.
pub(super) const NOT_CHECKED: &str = "not checked: the device did not answer an earlier request";
const GROUPS: &str = "ZCL group membership readback";
const BINDINGS: &str = "ZDO binding table readback";
const SCENES: &str = "View Scene readback";

/// An entry's status and evidence.
type Outcome = (&'static str, String);
fn outcome_of(error: &Failure) -> Outcome {
    (
        if error.uncertain { "unknown" } else { "failed" },
        error.message.clone(),
    )
}
fn endpoint(value: &Value) -> Option<u8> {
    value
        .as_u64()
        .filter(|v| (1..=240).contains(v))
        .map(|v| v as u8)
}
fn zigbee_group(value: &Value) -> Option<u16> {
    value
        .as_u64()
        .filter(|v| (1..=0xfff7).contains(v))
        .map(|v| v as u16)
}

struct GroupEntry {
    endpoint: u8,
    group: u16,
    wanted: bool,
    /// What the first read found, when it differs from the wanted state.
    differs: bool,
    changed: bool,
    outcome: Option<Outcome>,
}
struct BindingEntry {
    bytes: Vec<u8>,
    wanted: bool,
    differs: bool,
    changed: bool,
    outcome: Option<Outcome>,
}
struct SceneEntry {
    target: Target,
    /// The values to store; `None` when the scene should be gone.
    fields: Option<Vec<Field>>,
    differs: bool,
    changed: bool,
    outcome: Option<Outcome>,
}

impl<T: NetworkSession> Session<'_, T> {
    /// One request of a check: refused without transmission once the device left one
    /// unanswered, and an unanswered one ends the check. A refusal is an answer.
    pub(super) async fn ask<R>(
        &self,
        check: &mut Check,
        request: impl std::future::Future<Output = Result<R, Failure>>,
    ) -> Result<R, Failure> {
        if check.unanswered {
            return Err(Failure::unknown(NOT_CHECKED));
        }
        let answer = request.await;
        if answer.as_ref().is_err_and(|error| error.uncertain) {
            check.unanswered = true;
        }
        answer
    }
    pub(super) async fn reconcile_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let ieee = command
            .ieee
            .as_deref()
            .ok_or_else(|| Failure::rejected("missing device address"))?;
        let (address, descriptor) = self.device(ieee)?;
        let entries = |kind: &str| {
            args[kind]
                .as_array()
                .filter(|v| v.len() <= crate::reconcile::MAX_ENTRIES)
                .ok_or_else(|| Failure::rejected("invalid reconciliation plan"))
        };
        let (group_plan, binding_plan, scene_plan) =
            (entries("groups")?, entries("bindings")?, entries("scenes")?);
        let serves = |endpoint: u8, cluster: u16| {
            descriptor
                .endpoints()
                .iter()
                .any(|e| e.id == endpoint && e.input_clusters.contains(&cluster))
        };
        // A malformed entry is the planner's error and refuses the plan before anything is
        // sent; an entry the device cannot hold fails without a request.
        let invalid = || Failure::rejected("invalid reconciliation plan");
        let mut groups = group_plan
            .iter()
            .map(|entry| {
                let (Some(endpoint), Some(group)) = (
                    endpoint(&entry["endpoint"]),
                    zigbee_group(&entry["zigbee_group_id"]),
                ) else {
                    return Err(invalid());
                };
                Ok(GroupEntry {
                    endpoint,
                    group,
                    wanted: entry["present"] == true,
                    differs: false,
                    changed: false,
                    outcome: (!serves(endpoint, 4))
                        .then(|| ("failed", "endpoint does not support Groups cluster".into())),
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        let mut bindings = binding_plan
            .iter()
            .map(|entry| {
                let found = self.binding_entry(entry).and_then(|(source, bytes)| {
                    if source == address {
                        Ok(bytes)
                    } else {
                        Err(Failure::rejected("binding source is another device"))
                    }
                });
                // An entry refused here has no table bytes and is never sent.
                let (bytes, outcome) = match found {
                    Ok(bytes) => (bytes, None),
                    Err(error) => (Vec::new(), Some(outcome_of(&error))),
                };
                BindingEntry {
                    bytes,
                    wanted: entry["present"] == true,
                    differs: false,
                    changed: false,
                    outcome,
                }
            })
            .collect::<Vec<_>>();
        let mut scenes = scene_plan
            .iter()
            .map(|entry| {
                let (Some(endpoint), Some(group), Some(scene)) = (
                    endpoint(&entry["endpoint"]),
                    zigbee_group(&entry["zigbee_group_id"]),
                    entry["zigbee_scene_id"].as_u64().filter(|v| *v <= 255),
                ) else {
                    return Err(invalid());
                };
                let wanted = (entry["present"] == true)
                    .then(|| scene_fields::fields(&entry["values"]))
                    .transpose();
                let (fields, outcome) = match wanted {
                    _ if !serves(endpoint, 5) => (
                        None,
                        Some(("failed", "endpoint does not support Scenes cluster".into())),
                    ),
                    Ok(fields) => (fields, None),
                    Err(error) => (None, Some(outcome_of(&error))),
                };
                Ok(SceneEntry {
                    target: Target {
                        address,
                        endpoint,
                        group,
                        scene: scene as u8,
                    },
                    fields,
                    differs: false,
                    changed: false,
                    outcome,
                })
            })
            .collect::<Result<Vec<_>, Failure>>()?;
        self.events()
            .send(Event::Transmitted {
                id: command.id,
                network: self.network_id(),
            })
            .await
            .map_err(Failure::unknown)?;
        let mut check = Check::default();

        // Reads: what the device holds now.
        for g in groups.iter_mut().filter(|g| g.outcome.is_none()) {
            let read = self
                .ask(
                    &mut check,
                    self.exchange(
                        address,
                        g.endpoint,
                        4,
                        membership_frame(g.group),
                        command.deadline,
                        Some(command.id),
                    ),
                )
                .await
                .and_then(|response| membership_answer(&response, g.group));
            match read {
                Ok(held) if held == g.wanted => g.outcome = Some(("confirmed", GROUPS.into())),
                Ok(_) => g.differs = true,
                Err(error) => g.outcome = Some(outcome_of(&error)),
            }
        }
        if bindings.iter().any(|b| b.outcome.is_none()) {
            match self.binding_table(address, command, &mut check).await {
                Ok(table) => {
                    for b in bindings.iter_mut().filter(|b| b.outcome.is_none()) {
                        if table.contains(&b.bytes) == b.wanted {
                            b.outcome = Some(("confirmed", BINDINGS.into()));
                        } else {
                            b.differs = true;
                        }
                    }
                }
                Err(error) => {
                    // A device that refuses to list its bindings has not said it lacks one.
                    let outcome = if error.uncertain {
                        outcome_of(&error)
                    } else {
                        (
                            "unknown",
                            format!("the device did not list its bindings: {}", error.message),
                        )
                    };
                    for b in bindings.iter_mut().filter(|b| b.outcome.is_none()) {
                        b.outcome = Some(outcome.clone());
                    }
                }
            }
        }
        // A device that left a group holds none of its scenes there: they are put back after
        // the membership without being viewed first.
        let left = groups
            .iter()
            .filter(|g| g.wanted && g.differs)
            .map(|g| (g.endpoint, g.group))
            .collect::<BTreeSet<_>>();
        for s in scenes.iter_mut().filter(|s| s.outcome.is_none()) {
            if s.fields.is_some() && left.contains(&(s.target.endpoint, s.target.group)) {
                s.differs = true;
                continue;
            }
            match self.view_scene(s.target, command, &mut check).await {
                Ok(stored) if holds(&stored, s.fields.as_deref()) => {
                    s.outcome = Some(("confirmed", SCENES.into()));
                }
                Ok(_) => s.differs = true,
                Err(error) => s.outcome = Some(outcome_of(&error)),
            }
        }

        // Changes: only what differs, groups first.
        for g in groups
            .iter_mut()
            .filter(|g| g.differs && g.outcome.is_none())
        {
            let removal = !g.wanted;
            let changed = self
                .ask(
                    &mut check,
                    self.exchange(
                        address,
                        g.endpoint,
                        4,
                        mutation_frame(g.group, removal),
                        command.deadline,
                        Some(command.id),
                    ),
                )
                .await
                .and_then(|response| mutation_answer(&response, g.group, removal));
            match changed {
                Ok(()) => g.changed = true,
                Err(error) => g.outcome = Some(outcome_of(&error)),
            }
        }
        for b in bindings
            .iter_mut()
            .filter(|b| b.differs && b.outcome.is_none())
        {
            match self
                .change_binding(address, &b.bytes, b.wanted, command, &mut check)
                .await
            {
                Ok(()) => b.changed = true,
                Err(error) => b.outcome = Some(outcome_of(&error)),
            }
        }
        for s in scenes
            .iter_mut()
            .filter(|s| s.differs && s.outcome.is_none())
        {
            let changed = match &s.fields {
                // Never the store-from-state fallback: an automatic check does not change a
                // light.
                Some(fields) => match self.add_scene(s.target, fields, command, &mut check).await {
                    Ok(_) => Ok(()),
                    Err(error) if error.status == Some(UNSUPPORTED) => Err(Failure::rejected(
                        "the device takes no scene values (it refused Add Scene and Enhanced Add Scene); storing the scene again from Scenes sets the light and stores its state",
                    )),
                    Err(error) => Err(error),
                },
                None => self
                    .ask(
                        &mut check,
                        self.scene_request(s.target, REMOVE, None, command),
                    )
                    .await
                    .and_then(|response| mutated(&response, s.target, REMOVE)),
            };
            match changed {
                Ok(()) => s.changed = true,
                Err(error) => s.outcome = Some(outcome_of(&error)),
            }
        }

        // Readbacks of what changed.
        for g in groups.iter_mut().filter(|g| g.changed) {
            let read = self
                .ask(
                    &mut check,
                    self.exchange(
                        address,
                        g.endpoint,
                        4,
                        membership_frame(g.group),
                        command.deadline,
                        Some(command.id),
                    ),
                )
                .await
                .and_then(|response| membership_answer(&response, g.group));
            g.outcome = Some(match read {
                Ok(held) if held == g.wanted => ("reapplied", GROUPS.into()),
                Ok(_) => (
                    "failed",
                    "membership readback differs after the change".into(),
                ),
                Err(error) => outcome_of(&error),
            });
        }
        if bindings.iter().any(|b| b.changed) {
            let table = self.binding_table(address, command, &mut check).await;
            for b in bindings.iter_mut().filter(|b| b.changed) {
                b.outcome = Some(match &table {
                    Ok(table) if table.contains(&b.bytes) == b.wanted => {
                        ("reapplied", BINDINGS.into())
                    }
                    Ok(_) => (
                        "failed",
                        "binding table readback differs after the change".into(),
                    ),
                    Err(error) => outcome_of(error),
                });
            }
        }
        for s in scenes.iter_mut().filter(|s| s.changed) {
            s.outcome = Some(match self.view_scene(s.target, command, &mut check).await {
                Ok(stored) if holds(&stored, s.fields.as_deref()) => ("reapplied", SCENES.into()),
                Ok(_) => ("failed", "stored scene differs after the change".into()),
                Err(error) => outcome_of(&error),
            });
        }

        // An entry without an outcome is one the check did not reach.
        let reached =
            |outcome: Option<Outcome>| outcome.unwrap_or_else(|| ("unknown", NOT_CHECKED.into()));
        let groups = group_plan
            .iter()
            .zip(groups)
            .map(|(entry, g)| {
                let (status, evidence) = reached(g.outcome);
                json!({"group_id":entry["group_id"],"endpoint":entry["endpoint"],"status":status,"evidence":evidence})
            })
            .collect::<Vec<_>>();
        let bindings = binding_plan
            .iter()
            .zip(bindings)
            .map(|(entry, b)| {
                let (status, evidence) = reached(b.outcome);
                json!({"binding_id":entry["binding_id"],"status":status,"evidence":evidence})
            })
            .collect::<Vec<_>>();
        let scenes = scene_plan
            .iter()
            .zip(scenes)
            .map(|(entry, s)| {
                let (status, evidence) = reached(s.outcome);
                json!({"scene_id":entry["scene_id"],"endpoint":entry["endpoint"],"status":status,"evidence":evidence})
            })
            .collect::<Vec<_>>();
        Ok(
            json!({"groups":groups,"bindings":bindings,"scenes":scenes,"truncated":args["truncated"],"source":self.backend_name()}),
        )
    }
}
/// Whether a View Scene answer is what the entry wants: the values stored, or no scene.
fn holds(
    stored: &Option<std::collections::BTreeMap<u16, Vec<u8>>>,
    fields: Option<&[Field]>,
) -> bool {
    match (stored, fields) {
        (Some(stored), Some(fields)) => scene_fields::holds(stored, fields),
        (None, None) => true,
        _ => false,
    }
}
