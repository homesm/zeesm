//! Firmware update checks: which devices to look up, their OTA identities (known from the
//! device's own Query Next Image, otherwise read from its OTA client attributes one device at
//! a time through the ordinary radio queue), one bounded index lookup outside the actor and
//! the durable outcome. Only one check runs at a time; nothing runs without a request.
use super::*;
use crate::ota_index::{Device, Finding, Identity, Report};

/// Identity reads stop this long before the deadline, leaving time for the index lookup.
const LOOKUP: std::time::Duration = std::time::Duration::from_secs(20);
/// One device's OTA attribute read.
pub(super) const READ: std::time::Duration = std::time::Duration::from_secs(10);
/// OTA client attributes: current file version, manufacturer ID and image type ID.
const ATTRIBUTES: [u16; 3] = [0x0002, 0x0007, 0x0008];

/// The read of a device's OTA client attributes, an ordinary bounded radio request that no
/// operation record owns: a firmware check's, or a version read's ([`super::ota_versions`]).
pub(super) fn identity_read(
    resource: Uuid,
    ieee: String,
    endpoint: u8,
    deadline: tokio::time::Instant,
) -> radio::Command {
    let command = Uuid::new_v4();
    radio::Command {
        _reservation: None,
        id: command,
        request: OperationRequest {
            request_id: command,
            admit_before: now(),
            target: Target {
                kind: "resource".into(),
                id: resource.to_string(),
            },
            action: "device.ota.check".into(),
            arguments: json!({"op":"zcl.read","groups":[{"cluster":crate::ota::CLUSTER,"attributes":ATTRIBUTES,"client":true}]}),
            timeout_ms: READ.as_millis() as u64,
            expected_revision: None,
            confirm_within_ms: None,
        },
        ieee: Some(ieee),
        endpoint: Some(endpoint),
        address: None,
        deadline,
    }
}

/// The OTA identity in the answer to [`identity_read`].
pub(super) fn read_identity(result: &Value) -> Result<Identity, &'static str> {
    let values = &result["values"];
    let number = |name: &str| values[name].as_u64();
    match (
        number("current_file_version").and_then(|v| u32::try_from(v).ok()),
        number("manufacturer_id").and_then(|v| u16::try_from(v).ok()),
        number("image_type_id").and_then(|v| u16::try_from(v).ok()),
    ) {
        (Some(file_version), Some(manufacturer_code), Some(image_type)) => Ok(Identity {
            manufacturer_code,
            image_type,
            file_version,
            hardware_version: None,
        }),
        _ => Err("version_unknown"),
    }
}

pub(super) struct Check {
    operation: Uuid,
    network: Uuid,
    single: bool,
    deadline: tokio::time::Instant,
    total: u16,
    pending: VecDeque<Read>,
    reading: Option<(Uuid, Read)>,
    devices: Vec<Device>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Check {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}
struct Read {
    resource: Uuid,
    ieee: String,
    endpoint: u8,
    model: String,
    manufacturer: String,
}
impl Read {
    fn device(self, identity: Result<Identity, &'static str>) -> Device {
        Device {
            resource: self.resource,
            identity,
            model: self.model,
            manufacturer: self.manufacturer,
            ieee: Some(self.ieee),
        }
    }
}

/// The endpoint carrying the device's OTA Upgrade client (an output cluster).
pub(super) fn ota_client_endpoint(descriptor: &radio::Descriptor) -> Option<u8> {
    if descriptor.output_clusters.contains(&crate::ota::CLUSTER) {
        return Some(descriptor.endpoint);
    }
    descriptor
        .additional_endpoints
        .iter()
        .find(|e| e.output_clusters.contains(&crate::ota::CLUSTER))
        .map(|e| e.id)
}

impl Actor {
    pub(super) async fn submit_ota_check(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        target: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        if principal == "mqtt" && !self.config.mqtt.ota_updates {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT firmware updates are disabled.",
            ));
        }
        if self.ota_check.is_some() {
            return Err(ApiError::new(
                409,
                "ota_check_busy",
                "Another firmware check is running; try again when it finishes.",
            ));
        }
        let single = request.target.kind == "resource";
        let (network, resources): (Uuid, Vec<Uuid>) = if single {
            let resource = self
                .inventory
                .resources
                .get(&target)
                .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
            (resource.network_id, vec![resource.id])
        } else {
            if !self.inventory.networks.contains_key(&target) {
                return Err(ApiError::new(404, "not_found", "network not found"));
            }
            (
                target,
                self.inventory
                    .resources
                    .values()
                    .filter(|r| r.network_id == target)
                    .map(|r| r.id)
                    .collect(),
            )
        };
        let configured = self.config.ota.enabled();
        let readable = self.radios.contains_key(&network)
            && self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| n.state == "ready");
        let mut devices = vec![];
        let mut pending = VecDeque::new();
        for id in resources {
            let Some(resource) = self.inventory.resources.get(&id) else {
                continue;
            };
            let descriptor = self.inventory.descriptors.get(&id);
            // Index entries restrict by the raw Basic-cluster names the device reported.
            let (model, manufacturer) = descriptor.map_or_else(
                || (resource.model.clone(), resource.manufacturer.clone()),
                |d| (d.model.clone(), d.manufacturer.clone()),
            );
            let endpoint = descriptor.and_then(ota_client_endpoint);
            let known = self.ota_identities.borrow().get(&id).copied();
            let identity = match (known, endpoint) {
                (Some(_), _) | (None, Some(_)) if !configured => Err("no_source"),
                (Some(identity), _) => Ok(identity),
                (None, None) => Err("ota_unsupported"),
                (None, Some(endpoint)) => match resource.external_ids.ieee() {
                    Some(ieee) if readable => {
                        pending.push_back(Read {
                            resource: id,
                            ieee: ieee.into(),
                            endpoint,
                            model,
                            manufacturer,
                        });
                        continue;
                    }
                    _ => Err("network_unavailable"),
                },
            };
            devices.push(Device {
                resource: id,
                identity,
                model,
                manufacturer,
                ieee: resource.external_ids.ieee().map(String::from),
            });
        }
        let total = (devices.len() + pending.len()).clamp(1, usize::from(u16::MAX)) as u16;
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        let created = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "reading_versions".into(),
                completed: devices.len() as u16,
                total,
            }),
            state_expectations: vec![],
            operation_id: Uuid::new_v4(),
            request_id: request.request_id,
            target: request.target.clone(),
            action: request.action.clone(),
            status: "running".into(),
            created_at: created.clone(),
            updated_at: created,
            deadline: (Utc::now() + Duration::milliseconds(request.timeout_ms as i64))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        let result = accepted(&op);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        self.ota_check = Some(Check {
            operation: op.operation_id,
            network,
            single,
            deadline,
            total,
            pending,
            reading: None,
            devices,
            task: None,
        });
        self.advance_ota_check();
        Ok(result)
    }

    /// Read the next unknown identity, or start the index lookup once none remain.
    fn advance_ota_check(&mut self) {
        let Some(check) = self.ota_check.as_mut() else {
            return;
        };
        if check.reading.is_some() || check.task.is_some() {
            return;
        }
        while let Some(read) = check.pending.pop_front() {
            let at = tokio::time::Instant::now();
            if at + LOOKUP >= check.deadline {
                check.devices.push(read.device(Err("time_limit")));
                continue;
            }
            let command = identity_read(
                read.resource,
                read.ieee.clone(),
                read.endpoint,
                (at + READ).min(check.deadline),
            );
            let id = command.id;
            let sent = self
                .radios
                .get(&check.network)
                .is_some_and(|worker| worker.commands.try_send(command).is_ok());
            if sent {
                check.reading = Some((id, read));
                return;
            }
            check.devices.push(read.device(Err("network_unavailable")));
        }
        // Every identity is known or settled: look the devices up outside the actor.
        let (network, id) = (check.network, check.operation);
        let (single, deadline) = (check.single, check.deadline);
        let devices = std::mem::take(&mut check.devices);
        let settings = self.config.ota.clone();
        let events = self.radio_events.network();
        check.task = Some(tokio::spawn(async move {
            let report = crate::ota_index::check(settings, devices, single, deadline).await;
            let _ = events
                .send(radio::Event::Ota {
                    network,
                    id,
                    update: crate::ota::Update::Checked { report },
                })
                .await;
        }));
        let total = check.total;
        self.ota_check_progress("checking_update_source", total);
    }

    fn ota_check_progress(&mut self, stage: &str, completed: u16) {
        let Some(check) = self.ota_check.as_ref() else {
            return;
        };
        let (id, total) = (check.operation, check.total);
        if let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) {
            op.progress = Some(Progress {
                stage: stage.into(),
                completed: completed.min(total),
                total,
            });
            op.updated_at = now();
            let op = op.clone();
            self.operations.insert(id, op.clone());
            self.emit("operation", op.target.clone(), json!(op));
        }
    }

    /// Whether a radio event belongs to the version read in flight.
    pub(super) fn ota_check_read(&self, id: Uuid) -> bool {
        self.ota_check
            .as_ref()
            .and_then(|c| c.reading.as_ref())
            .is_some_and(|(command, _)| *command == id)
    }

    /// The device answered the version read, or did not (`None`).
    pub(super) async fn ota_check_answered(&mut self, result: Option<Value>) -> anyhow::Result<()> {
        let Some(check) = self.ota_check.as_mut() else {
            return Ok(());
        };
        let Some((_, read)) = check.reading.take() else {
            return Ok(());
        };
        let identity = match &result {
            None => Err("device_unreachable"),
            Some(result) => read_identity(result),
        };
        let resource = read.resource;
        check.devices.push(read.device(identity));
        let done = check.devices.len() as u16;
        if let Ok(identity) = identity {
            self.remember_ota_identity(resource, identity);
        }
        self.ota_check_progress("reading_versions", done);
        self.advance_ota_check();
        Ok(())
    }

    /// The index lookup finished: record the durable outcome.
    pub(super) async fn ota_checked(&mut self, id: Uuid, report: Report) -> anyhow::Result<()> {
        if self.ota_check.as_ref().is_none_or(|c| c.operation != id) {
            return Ok(());
        }
        let Some(check) = self.ota_check.take() else {
            return Ok(());
        };
        let (single, total) = (check.single, check.total);
        drop(check);
        let mut result = if single {
            crate::ota_index::device_result(&report)
        } else {
            crate::ota_index::network_result(&report)
        };
        // Name the listed devices as they are called now, bounded per entry, with the software
        // build each one reported, which is the version people recognise.
        if let Some(updates) = result["updates"].as_array_mut() {
            for update in updates {
                let Some(device) = update["resource_id"]
                    .as_str()
                    .and_then(|id| id.parse::<Uuid>().ok())
                else {
                    continue;
                };
                if let Some(resource) = self.inventory.resources.get(&device) {
                    update["name"] = json!(resource.name.chars().take(64).collect::<String>());
                }
                if let Some(build) = self.software_build(device) {
                    update["software_build"] = json!(build);
                }
            }
        }
        if single
            && result["current"].is_object()
            && let Some(build) = report
                .outcomes
                .first()
                .and_then(|o| self.software_build(o.resource))
        {
            result["current"]["software_build"] = json!(build);
        }
        if single && let Some(outcome) = report.outcomes.first() {
            if matches!(outcome.finding, Finding::Available { .. }) {
                self.remember_ota_check(outcome.resource, id);
            } else {
                self.ota_checks.remove(&outcome.resource);
            }
        }
        let Some(mut op) = self.operations.get(&id).filter(|o| o.active()).cloned() else {
            return Ok(());
        };
        op.status = "succeeded".into();
        op.updated_at = now();
        op.progress = Some(Progress {
            stage: "complete".into(),
            completed: total,
            total,
        });
        op.evidence
            .push(json!({"kind":"index_lookup","at":now(),"sources":result["sources"]}));
        op.result = Some(result);
        self.store.operation(op.clone()).await?;
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }

    /// A stopped network cannot answer version reads; look up the devices already known.
    pub(super) fn end_ota_check(&mut self, network: Uuid) {
        let Some(check) = self
            .ota_check
            .as_mut()
            .filter(|c| c.network == network && c.task.is_none())
        else {
            return;
        };
        if let Some((_, read)) = check.reading.take() {
            check.devices.push(read.device(Err("network_unavailable")));
        }
        while let Some(read) = check.pending.pop_front() {
            check.devices.push(read.device(Err("network_unavailable")));
        }
        self.advance_ota_check();
    }

    /// The software build a device reported in its interview (Basic cluster `SWBuildID`),
    /// bounded; device text is shown as given, never parsed.
    fn software_build(&self, resource: Uuid) -> Option<String> {
        let build = self
            .inventory
            .descriptors
            .get(&resource)?
            .firmware
            .as_deref()?
            .trim();
        (!build.is_empty()).then(|| build.chars().take(32).collect())
    }
    /// Bounded by the device limit; entries of devices no longer registered make room. Those
    /// who follow the identities ([`App::ota_identities`]) hear of a new or changed one.
    pub(super) fn remember_ota_identity(&mut self, resource: Uuid, identity: Identity) {
        let limit = self.config.device_limit();
        let resources = &self.inventory.resources;
        self.ota_identities.send_if_modified(|known| {
            let mut removed = false;
            if !known.contains_key(&resource) && known.len() >= limit {
                let before = known.len();
                known.retain(|id, _| resources.contains_key(id));
                removed = known.len() != before;
                if known.len() >= limit {
                    return removed;
                }
            }
            known.insert(resource, identity) != Some(identity) || removed
        });
    }
    fn remember_ota_check(&mut self, resource: Uuid, check: Uuid) {
        let limit = self.config.device_limit();
        if !self.ota_checks.contains_key(&resource) && self.ota_checks.len() >= limit {
            let resources = &self.inventory.resources;
            self.ota_checks.retain(|id, _| resources.contains_key(id));
            if self.ota_checks.len() >= limit {
                return;
            }
        }
        self.ota_checks.insert(resource, check);
    }
    /// The latest check of this device that found an update, if any (MQTT update requests).
    #[cfg(feature = "mqtt")]
    pub(super) fn latest_ota_check(&self, resource: Uuid) -> Option<Uuid> {
        self.ota_checks.get(&resource).copied()
    }
}
