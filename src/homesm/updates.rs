//! HomeSM's firmware updates in the module's loop (`docs/homesm-module.md`, "Firmware
//! updates"): `firmware.check` as zeesm's `device.ota.check` or `network.ota.check` of each
//! running network in turn, and the `firmware_update` operation as `device.ota.schedule` of the
//! check that found the version HomeSM names, with a window from now, so that zeesm starts the
//! update once no other runs on the network and the device asks for it. An offer a network
//! check found names no check: the device is looked up again first. What is known ends up in
//! each device's `firmware` ([`firmware::report`]).

use super::firmware::{self, Found};
use super::{Module, Pending, error_text, operation_request, refusal};
use crate::app::Action;
use homesm_protocol::{
    FirmwareCheckParams, OpState, Operation, OperationStartParams, RpcError, code,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::time::Instant;
use uuid::Uuid;

/// zeesm's longest check of one device, and of a network.
const CHECK_MS: u64 = 120_000;
const NETWORK_CHECK_MS: u64 = 30 * 60 * 1000;
/// A running update's progress is told at most this often.
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// The file in the module's data folder that names the updates HomeSM started and zeesm keeps
/// scheduled, so that they are followed again after a restart
/// (`{"updates": [{"op", "device", "version", "check"}]}`).
pub(super) const KEPT_FILE: &str = "firmware-updates.json";
/// Updates read back from it at most.
const MAX_KEPT: usize = 256;

/// HomeSM's firmware check that runs.
pub(super) struct Checking {
    op: String,
    /// The networks still to check after the one checked now.
    networks: Vec<Uuid>,
    checked: u64,
    found: u64,
    /// Why it cannot be relied on: a check that did not finish, or no source could be read.
    failure: Option<String>,
}

/// A firmware update HomeSM started.
pub(super) struct Install {
    resource: Uuid,
    version: u32,
    /// zeesm's look-up of the device for the check the schedule names.
    lookup: Option<Uuid>,
    /// The check the schedule installs, once it was scheduled.
    scheduled: Option<Uuid>,
    /// zeesm's update, once the schedule started it.
    update: Option<Uuid>,
    /// The device installs the image: the update can no longer be stopped.
    installing: bool,
    /// HomeSM cancelled it while zeesm was still looking the device up or starting it.
    cancelled: bool,
    /// What was told last: the state, the whole per cent and when.
    shown: Option<(OpState, u8, Instant)>,
}

/// What a zeesm operation of a firmware check or update is for.
pub(super) enum Wait {
    /// A `firmware.check`'s look-up of one device or network.
    Check,
    /// An install's look-up of its device.
    Lookup { op: String },
    /// An install's update, as zeesm runs it.
    Update { op: String },
    /// zeesm's re-interview after an update, which reads the device's new software build.
    Reinterview { resource: Uuid },
}

/// "1 device", "23 devices".
fn count(n: u64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl Module {
    /// Whether the device takes firmware updates: it has an OTA Upgrade client.
    pub(super) fn updatable(&self, resource: Uuid) -> bool {
        self.endpoints.get(&resource).is_some_and(|i| i.updatable())
    }

    /// The device's `firmware`, for a device that takes updates.
    pub(super) fn firmware_of(&self, resource: Uuid) -> Option<homesm_protocol::Firmware> {
        self.updatable(resource).then(|| {
            firmware::report(
                self.firmware.get(&resource),
                self.sleeps(resource),
                !self.on_battery(resource),
            )
        })
    }

    /// Submits a zeesm operation the module follows to its end through the change stream.
    async fn follow(
        &mut self,
        request: crate::model::OperationRequest,
        wait: Wait,
    ) -> Result<Uuid, RpcError> {
        self.submit(request, Pending::Firmware(wait)).await
    }

    /// HomeSM's `firmware.check`: one device, or every running network in turn.
    pub(super) async fn firmware_check(
        &mut self,
        params: FirmwareCheckParams,
    ) -> Result<(), RpcError> {
        if self.checking.is_some() {
            return Err(RpcError::new(code::BUSY, "a firmware check runs already"));
        }
        let mut checking = Checking {
            op: params.op,
            networks: Vec::new(),
            checked: 0,
            found: 0,
            failure: None,
        };
        match params.device.as_deref() {
            Some(device) => {
                let resource = self.by_device.get(device).copied().ok_or_else(|| {
                    RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
                })?;
                if !self.updatable(resource) {
                    return Err(RpcError::new(
                        code::UNSUPPORTED_COMMAND,
                        "the device takes no firmware updates: it has no OTA Upgrade client",
                    ));
                }
                if !self
                    .mapped
                    .get(&resource)
                    .is_some_and(|m| self.running(m.network))
                {
                    return Err(RpcError::new(
                        code::NOT_READY,
                        "the device's Zigbee network is not running",
                    ));
                }
                let request = operation_request(
                    ("resource", resource.to_string()),
                    "device.ota.check",
                    json!({}),
                    CHECK_MS,
                );
                self.follow(request, Wait::Check).await?;
            }
            None => {
                let mut networks: Vec<Uuid> = self
                    .listed()
                    .iter()
                    .map(|n| n.id)
                    .filter(|n| self.running(*n))
                    .collect();
                if networks.is_empty() {
                    return Err(RpcError::new(
                        code::NOT_READY,
                        "no Zigbee network is running",
                    ));
                }
                let first = networks.remove(0);
                checking.networks = networks;
                self.check_network(first).await?;
            }
        }
        self.checking = Some(checking);
        Ok(())
    }

    async fn check_network(&mut self, network: Uuid) -> Result<Uuid, RpcError> {
        let request = operation_request(
            ("network", network.to_string()),
            "network.ota.check",
            json!({}),
            NETWORK_CHECK_MS,
        );
        self.follow(request, Wait::Check).await
    }

    /// One look-up of the check ended: what it found goes to the devices, and the next network
    /// is looked up, or the check ends.
    async fn check_ended(&mut self, id: Uuid, record: &Value) {
        let Some(mut checking) = self.checking.take() else {
            return;
        };
        if record["status"] == "succeeded" {
            let result = &record["result"];
            if let Some(why) = firmware::sources_failed(result) {
                checking.failure.get_or_insert(why);
            }
            let target = record["target"]["id"]
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok());
            let now = homesm_base::time::now_ms();
            match (record["target"]["kind"].as_str(), target) {
                (Some("resource"), Some(resource)) => {
                    let (installed, found) = firmware::device_check(result, id);
                    checking.checked += 1;
                    checking.found += u64::from(matches!(found, Found::Update(_)));
                    self.learned(resource, now, installed, found);
                }
                (Some("network"), Some(network)) => {
                    let found = firmware::network_check(result);
                    checking.checked += found.checked;
                    checking.found += found.found;
                    let offers: HashMap<Uuid, (Option<u32>, firmware::Offer)> = found
                        .updates
                        .into_iter()
                        .map(|(resource, from, offer)| (resource, (from, offer)))
                        .collect();
                    let devices: Vec<Uuid> = self
                        .mapped
                        .values()
                        .filter(|m| m.network == network)
                        .map(|m| m.resource)
                        .filter(|r| self.updatable(*r))
                        .collect();
                    for resource in devices {
                        match offers.get(&resource) {
                            Some((from, offer)) => {
                                self.learned(resource, now, *from, Found::Update(offer.clone()))
                            }
                            // A check that could tell for every device lists each that has an
                            // update: the others run the newest version.
                            None if found.complete => {
                                self.learned(resource, now, None, Found::Current)
                            }
                            None => self.learned(resource, now, None, Found::Unknown),
                        }
                    }
                }
                _ => {}
            }
        } else {
            checking
                .failure
                .get_or_insert_with(|| error_text(record, "The firmware check did not finish."));
        }
        if !checking.networks.is_empty() {
            let next = checking.networks.remove(0);
            match self.check_network(next).await {
                Ok(_) => {
                    self.checking = Some(checking);
                    return;
                }
                Err(error) => {
                    checking.failure.get_or_insert(error.message);
                }
            }
        }
        self.notifier.operation(match checking.failure {
            Some(error) => Operation::new(&checking.op, OpState::Failed).error(error),
            None => Operation::new(&checking.op, OpState::Done)
                .progress(100.0)
                .evidence(format!(
                    "{} looked up; {} found.",
                    count(checking.checked, "device", "devices"),
                    count(checking.found, "update", "updates")
                )),
        });
    }

    /// A device that shows an OTA client for the first time: its `installed` is the version
    /// zeesm knows the client runs, or zeesm reads it ([`Action::ReadOtaVersion`]: at once for a
    /// device that stays awake, when it is next heard for one that sleeps) and it arrives with
    /// [`Self::versions_changed`].
    pub(super) async fn first_version(&mut self, resource: Uuid) {
        let known = self
            .ota_versions
            .as_ref()
            .and_then(|v| v.borrow().get(&resource).map(|i| i.file_version));
        if let Some(version) = known {
            self.firmware.entry(resource).or_default().installed = Some(version);
            return;
        }
        if let Err(error) = self.call(Action::ReadOtaVersion(resource)).await {
            tracing::warn!(%resource, code = %error.code, error = %error.message, "zeesm did not read the device's firmware version");
        }
    }

    /// zeesm learned the version a device's OTA client runs, or it changed: it is the device's
    /// `installed`.
    pub(super) fn versions_changed(&mut self) {
        let Some(mut versions) = self.ota_versions.take() else {
            return;
        };
        let changed: Vec<(Uuid, u32)> = versions
            .borrow_and_update()
            .iter()
            .filter(|(resource, identity)| {
                self.updatable(**resource)
                    && self.firmware.get(resource).and_then(|k| k.installed)
                        != Some(identity.file_version)
            })
            .map(|(resource, identity)| (*resource, identity.file_version))
            .collect();
        self.ota_versions = Some(versions);
        for (resource, version) in changed {
            self.firmware.entry(resource).or_default().installed = Some(version);
            self.rereport.insert(resource);
        }
    }

    /// What a check found for a device: when it looked, the version the device runs, and its
    /// update as it is now. An offer a device's own check found, naming its check, stays for a
    /// network check that lists the same version.
    fn learned(&mut self, resource: Uuid, at: i64, installed: Option<u32>, found: Found) {
        let known = self.firmware.entry(resource).or_default();
        known.checked_at = Some(at);
        if installed.is_some() {
            known.installed = installed;
        }
        match found {
            Found::Update(offer) => {
                if known
                    .offer
                    .as_ref()
                    .is_none_or(|o| o.version != offer.version || offer.check.is_some())
                {
                    known.offer = Some(offer);
                }
            }
            Found::Current => known.offer = None,
            Found::Unknown => {}
        }
        self.rereport.insert(resource);
    }

    /// HomeSM's `firmware_update` of the version `options.version` names.
    pub(super) async fn install(&mut self, params: OperationStartParams) -> Result<(), RpcError> {
        let device = params.device.as_deref().ok_or_else(|| {
            RpcError::new(code::INVALID_PARAMS, "a firmware update names a device")
        })?;
        let resource =
            self.by_device.get(device).copied().ok_or_else(|| {
                RpcError::new(code::UNKNOWN_DEVICE, format!("no device {device}"))
            })?;
        if !self.updatable(resource) {
            return Err(RpcError::new(
                code::UNSUPPORTED_COMMAND,
                "the device takes no firmware updates: it has no OTA Upgrade client",
            ));
        }
        let wanted = params.firmware_version().ok_or_else(|| {
            RpcError::new(
                code::INVALID_ARGUMENTS,
                "options.version names the version to install",
            )
        })?;
        if self.installs.values().any(|i| i.resource == resource) {
            return Err(RpcError::new(code::BUSY, "the device is updated already"));
        }
        let known = self.firmware.get(&resource);
        let offer = known
            .and_then(|k| {
                k.offer
                    .clone()
                    .filter(|o| k.installed.is_none_or(|i| o.version > i))
            })
            .filter(|o| firmware::parse(wanted) == Some(o.version))
            .ok_or_else(|| {
                RpcError::new(
                    code::INVALID_ARGUMENTS,
                    format!(
                        "no update to {wanted} is offered for this device now: look for updates again"
                    ),
                )
            })?;
        if !self
            .mapped
            .get(&resource)
            .is_some_and(|m| self.running(m.network))
        {
            return Err(RpcError::new(
                code::NOT_READY,
                "the device's Zigbee network is not running",
            ));
        }
        let mut install = Install {
            resource,
            version: offer.version,
            lookup: None,
            scheduled: None,
            update: None,
            installing: false,
            cancelled: false,
            shown: None,
        };
        match offer.check {
            Some(check) => {
                self.schedule(resource, check).await?;
                install.scheduled = Some(check);
                self.keep_due = true;
            }
            None => {
                let request = operation_request(
                    ("resource", resource.to_string()),
                    "device.ota.check",
                    json!({}),
                    CHECK_MS,
                );
                install.lookup = Some(
                    self.follow(
                        request,
                        Wait::Lookup {
                            op: params.op.clone(),
                        },
                    )
                    .await?,
                );
            }
        }
        self.firmware.entry(resource).or_default().updating =
            Some((params.op.clone(), offer.version));
        self.installs.insert(params.op.clone(), install);
        self.rereport.insert(resource);
        self.notifier.operation(self.waiting(&params.op, resource));
        Ok(())
    }

    /// An update that waits for its start: for its device when it sleeps, or its turn.
    fn waiting(&self, op: &str, resource: Uuid) -> Operation {
        Operation::new(op, OpState::Queued).evidence(if self.sleeps(resource) {
            "Waiting for the device to wake up; it fetches the update then."
        } else {
            "Waiting for its turn: one update runs on a network at a time."
        })
    }

    /// Has zeesm install the image `check` found, from now on, within its longest update.
    async fn schedule(&mut self, resource: Uuid, check: Uuid) -> Result<(), RpcError> {
        let start = chrono::Utc::now();
        let end = start
            + chrono::Duration::milliseconds(
                i64::try_from(crate::ota_schedule::WINDOW_MAX_MS).unwrap_or(i64::MAX),
            );
        let at = |t: chrono::DateTime<chrono::Utc>| {
            t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let request = self.managed(
            ("resource", resource),
            "device.ota.schedule",
            json!({"check_id": check, "start": at(start), "end": at(end)}),
            30_000,
        );
        let accepted = self
            .call(Action::Submit(request))
            .await
            .map_err(|e| refusal(&e))?;
        if accepted["status"] != "succeeded" {
            return Err(RpcError::new(
                code::INTERNAL,
                "zeesm did not keep the update's schedule",
            ));
        }
        Ok(())
    }

    /// An update zeesm started from a schedule HomeSM made: the install follows it.
    pub(super) async fn adopt(&mut self, id: Uuid, record: &Value) {
        if record["action"] != "device.ota.update" {
            return;
        }
        let (Some(check), Some(resource)) = (
            firmware::scheduled_check(record),
            record["target"]["id"]
                .as_str()
                .and_then(|s| s.parse::<Uuid>().ok()),
        ) else {
            return;
        };
        let Some((op, install)) = self.installs.iter_mut().find(|(_, i)| {
            i.resource == resource && i.scheduled == Some(check) && i.update.is_none()
        }) else {
            return;
        };
        install.update = Some(id);
        let (op, cancelled) = (op.clone(), install.cancelled);
        self.pending
            .insert(id, Pending::Firmware(Wait::Update { op: op.clone() }));
        // HomeSM stopped it while it was starting.
        if cancelled && let Err(error) = self.cancel(id).await {
            tracing::warn!(%op, error = %error.message, "a firmware update HomeSM stopped could not be stopped");
        }
    }

    /// A running update's progress, told when its state or whole per cent changes, at most
    /// once a second.
    pub(super) fn install_progress(&mut self, op: &str, record: &Value) {
        let Some(resource) = self.installs.get(op).map(|i| i.resource) else {
            return;
        };
        let update = firmware::running(op, record, self.sleeps(resource));
        let Some(install) = self.installs.get_mut(op) else {
            return;
        };
        install.installing = firmware::installing(record);
        let percent = update.progress.unwrap_or(0.0) as u8;
        let now = Instant::now();
        let due = match install.shown {
            None => true,
            Some((state, shown, at)) => {
                state != update.state
                    || (shown != percent && now.duration_since(at) >= PROGRESS_EVERY)
            }
        };
        if due {
            install.shown = Some((update.state, percent, now));
            self.notifier.operation(update);
        }
    }

    /// `operation.cancel` of a firmware update: one that waits ends at once, one zeesm sends is
    /// stopped, and one the device installs already goes on (1004).
    pub(super) async fn install_cancel(&mut self, op: &str) -> Result<(), RpcError> {
        let Some(install) = self.installs.get_mut(op) else {
            return Err(RpcError::new(
                code::INVALID_PARAMS,
                format!("no operation {op} is running"),
            ));
        };
        if install.installing {
            return Err(RpcError::new(
                code::BUSY,
                "the device installs the update already: it cannot be stopped",
            ));
        }
        if let Some(update) = install.update {
            // Its end reports it cancelled; zeesm stops no transfer the device installs.
            if self.cancel_record(update).await?["result"]["cancelled"] == true {
                return Ok(());
            }
            return Err(RpcError::new(
                code::BUSY,
                "the device installs the update already: it cannot be stopped",
            ));
        }
        if install.lookup.is_some() {
            // The look-up ends by itself; nothing is scheduled after it.
            install.cancelled = true;
            return Ok(());
        }
        let resource = install.resource;
        let request = self.managed(
            ("resource", resource),
            "device.ota.unschedule",
            json!({}),
            30_000,
        );
        let accepted = self
            .call(Action::Submit(request))
            .await
            .map_err(|e| refusal(&e))?;
        let removed = self.record(&accepted).await?["result"]["removed"] == true;
        if !removed {
            // zeesm started the update just now: it is stopped once the module sees it.
            if let Some(install) = self.installs.get_mut(op) {
                install.cancelled = true;
            }
            return Ok(());
        }
        self.install_over(op, Operation::new(op, OpState::Cancelled));
        Ok(())
    }

    /// Asks zeesm to stop an operation, and gives its record of the request.
    async fn cancel_record(&self, operation: Uuid) -> Result<Value, RpcError> {
        let request = crate::model::CancellationRequest {
            request_id: Uuid::new_v4(),
            admit_before: super::admit_before(10_000),
        };
        let accepted = self
            .call(Action::Cancel { operation, request })
            .await
            .map_err(|e| refusal(&e))?;
        self.record(&accepted).await
    }

    /// zeesm's record of an operation it admitted.
    async fn record(&self, accepted: &Value) -> Result<Value, RpcError> {
        let id = accepted["operation_id"].as_str().ok_or_else(|| {
            RpcError::new(code::INTERNAL, "zeesm admitted the operation without an id")
        })?;
        self.call(Action::Query {
            collection: "operations".into(),
            id: Some(id.to_owned()),
            limit: 1,
            cursor: None,
        })
        .await
        .map_err(|e| refusal(&e))
    }

    /// The install ends with `outcome`; the device no longer reports it updating.
    fn install_over(&mut self, op: &str, outcome: Operation) {
        if let Some(install) = self.installs.remove(op) {
            if let Some(known) = self.firmware.get_mut(&install.resource) {
                known.updating = None;
            }
            self.rereport.insert(install.resource);
            self.keep_due |= install.scheduled.is_some();
        }
        self.notifier.operation(outcome);
    }

    /// Saves the scheduled updates ([`KEPT_FILE`]) off the async threads.
    pub(super) async fn keep(&mut self) {
        self.keep_due = false;
        let updates: Vec<Value> = self
            .installs
            .iter()
            .filter_map(|(op, i)| {
                Some(
                    json!({"op": op, "device": self.mapped.get(&i.resource)?.device.device,
                    "version": firmware::version(i.version), "check": i.scheduled?}),
                )
            })
            .collect();
        let text = json!({ "updates": updates }).to_string();
        let path = self.data.join(KEPT_FILE);
        let saved = tokio::task::spawn_blocking(move || {
            if path.exists() {
                crate::configuration_file::replace(&path, &text)
            } else {
                std::fs::write(&path, &text).map_err(anyhow::Error::from)
            }
        })
        .await;
        match saved {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(error = %format!("{error:#}"), "the scheduled firmware updates were not saved")
            }
            Err(error) => {
                tracing::warn!(%error, "the scheduled firmware updates were not saved")
            }
        }
    }

    /// After the module started again: the updates it had scheduled that zeesm still keeps
    /// are followed again with the same operations; the others are gone.
    pub(super) async fn restore_installs(&mut self) {
        let path = self.data.join(KEPT_FILE);
        let text = match tokio::task::spawn_blocking(move || std::fs::read_to_string(path)).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => return,
            Ok(Err(error)) => {
                tracing::warn!(%error, "the scheduled firmware updates could not be read");
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "the scheduled firmware updates could not be read");
                return;
            }
        };
        let kept: Value = match serde_json::from_str(&text) {
            Ok(kept) => kept,
            Err(error) => {
                tracing::warn!(%error, "the scheduled firmware updates could not be read");
                Value::Null
            }
        };
        for entry in kept["updates"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_KEPT)
        {
            let (Some(op), Some(resource), Some(version), Some(check)) = (
                entry["op"].as_str(),
                entry["device"]
                    .as_str()
                    .and_then(|d| self.by_device.get(d).copied()),
                entry["version"].as_str().and_then(firmware::parse),
                entry["check"].as_str().and_then(|c| c.parse::<Uuid>().ok()),
            ) else {
                continue;
            };
            let scheduled = self
                .call(Action::Query {
                    collection: "ota-schedules".into(),
                    id: Some(resource.to_string()),
                    limit: 1,
                    cursor: None,
                })
                .await
                .is_ok_and(|s| s["check_id"] == check.to_string());
            if !scheduled || self.installs.contains_key(op) {
                continue;
            }
            self.installs.insert(
                op.to_owned(),
                Install {
                    resource,
                    version,
                    lookup: None,
                    scheduled: Some(check),
                    update: None,
                    installing: false,
                    cancelled: false,
                    shown: None,
                },
            );
            self.firmware.entry(resource).or_default().updating = Some((op.to_owned(), version));
            self.rereport.insert(resource);
            self.notifier.operation(self.waiting(op, resource));
        }
        // The file holds what is followed now.
        self.keep_due = true;
    }

    /// A device the module no longer has: an update of it that zeesm has not started ends.
    pub(super) fn installs_gone(&mut self, resource: Uuid) {
        let gone: Vec<String> = self
            .installs
            .iter()
            .filter(|(_, i)| i.resource == resource && i.update.is_none())
            .map(|(op, _)| op.clone())
            .collect();
        for op in gone {
            self.install_over(
                &op,
                Operation::new(&op, OpState::Failed)
                    .error("The device is no longer on the network."),
            );
        }
        self.firmware.remove(&resource);
    }

    /// A zeesm operation of a firmware check or update ended.
    pub(super) async fn firmware_ended(&mut self, id: Uuid, wait: Wait, record: &Value) {
        match wait {
            Wait::Check => self.check_ended(id, record).await,
            Wait::Lookup { op } => self.lookup_ended(id, &op, record).await,
            Wait::Update { op } => {
                let resource = self.installs.get(&op).map(|i| i.resource);
                self.install_over(&op, firmware::ended(&op, record));
                let Some(resource) = resource else {
                    return;
                };
                if let Some(version) = firmware::updated_to(record) {
                    let known = self.firmware.entry(resource).or_default();
                    known.installed = Some(version);
                    if known.offer.as_ref().is_some_and(|o| o.version <= version) {
                        known.offer = None;
                    }
                }
                if let Some(reinterview) = firmware::reinterview(record) {
                    self.pending.insert(
                        reinterview,
                        Pending::Firmware(Wait::Reinterview { resource }),
                    );
                }
            }
            Wait::Reinterview { resource } => {
                // The device's software build is read again from its new interview.
                self.endpoints.remove(&resource);
                self.rereport.insert(resource);
            }
        }
    }

    /// An install's look-up of its device ended: the version HomeSM named is scheduled, or the
    /// install fails saying what the look-up found.
    async fn lookup_ended(&mut self, id: Uuid, op: &str, record: &Value) {
        let Some(install) = self.installs.get_mut(op) else {
            return;
        };
        install.lookup = None;
        let (resource, version, cancelled) = (install.resource, install.version, install.cancelled);
        if record["status"] != "succeeded" {
            self.install_over(
                op,
                if cancelled {
                    Operation::new(op, OpState::Cancelled)
                } else {
                    Operation::new(op, OpState::Failed).error(error_text(
                        record,
                        "The device could not be looked up for the update.",
                    ))
                },
            );
            return;
        }
        let result = &record["result"];
        let (installed, found) = firmware::device_check(result, id);
        // What the look-up found holds also when HomeSM stopped the update meanwhile.
        self.learned(
            resource,
            homesm_base::time::now_ms(),
            installed,
            found.clone(),
        );
        if cancelled {
            self.install_over(op, Operation::new(op, OpState::Cancelled));
            return;
        }
        let failure = match found {
            Found::Update(offer) if offer.version == version => {
                match self.schedule(resource, id).await {
                    Ok(()) => {
                        if let Some(install) = self.installs.get_mut(op) {
                            install.scheduled = Some(id);
                        }
                        self.keep_due = true;
                        return;
                    }
                    Err(error) => error.message,
                }
            }
            Found::Update(offer) => format!(
                "The update sources offer firmware {} for the device now; look for updates again.",
                firmware::version(offer.version)
            ),
            Found::Current => "The device runs this firmware, or a newer one, already.".into(),
            Found::Unknown => result["reason"]["message"]
                .as_str()
                .unwrap_or("The update sources list no firmware for the device now.")
                .to_owned(),
        };
        self.install_over(op, Operation::new(op, OpState::Failed).error(failure));
    }

    /// Whether `op` is a firmware update HomeSM started.
    pub(super) fn is_install(&self, op: &str) -> bool {
        self.installs.contains_key(op)
    }
}
