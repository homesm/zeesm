//! Device OTA operations: admission, one bounded job per network, Zigbee OTA request
//! routing and durable terminal outcomes. Transfers are device-driven; a restart leaves
//! the operation interrupted and a fresh request resumes only the same validated image.
use super::*;
use crate::device_events::CommandReply;

pub(super) struct Job {
    pub operation: Uuid,
    pub ieee: String,
    pub endpoint: u8,
    request: OperationRequest,
    deadline: tokio::time::Instant,
    requests: mpsc::Sender<crate::ota::Message>,
    task: tokio::task::JoinHandle<()>,
    /// The radio command sending the rest of an Image Page, while it runs.
    page: Option<Uuid>,
    /// Where the transfer job is, from its progress reports.
    stage: Stage,
    /// When the device last sent an OTA request, and when Image Notify last followed one of
    /// its other frames.
    last_request: Option<tokio::time::Instant>,
    frame_notify: Option<tokio::time::Instant>,
    contact: Contact,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Job {
    fn new(
        operation: Uuid,
        (ieee, endpoint): (String, u8),
        request: OperationRequest,
        deadline: tokio::time::Instant,
        requests: mpsc::Sender<crate::ota::Message>,
        task: tokio::task::JoinHandle<()>,
    ) -> Self {
        Self {
            operation,
            ieee,
            endpoint,
            request,
            deadline,
            requests,
            task,
            page: None,
            stage: Stage::Preparing,
            last_request: None,
            frame_notify: None,
            contact: Contact::default(),
        }
    }
    /// Whether one of the device's frames, heard `now`, is followed by Image Notify: while the
    /// job waits for the device to ask (before its first request and after it restarted with
    /// the image) or after the device stopped asking mid-transfer, at most once per
    /// [`FRAME_NOTIFY_GAP`].
    fn frame_notify_due(&self, now: tokio::time::Instant) -> bool {
        let waiting = match self.stage {
            Stage::Preparing => false,
            Stage::Waiting | Stage::Confirming => true,
            Stage::Transferring => self.last_request.is_none_or(|at| now >= at + STALLED),
        };
        waiting
            && self
                .frame_notify
                .is_none_or(|at| now >= at + FRAME_NOTIFY_GAP)
    }
    /// The device check-ins ask to poll fast: while the job waits for it or transfers.
    fn fast_poll_target(&self) -> Option<(String, tokio::time::Instant)> {
        matches!(self.stage, Stage::Waiting | Stage::Transferring)
            .then(|| (self.ieee.clone(), self.deadline))
    }
}

/// A sleepy device polls its parent right after it transmits, so Image Notify sent then is
/// collected from the parent's queue instead of expiring there (7.68 s on EmberZNet, Z-Stack
/// and the host stack). One notify per this period per update bounds the frames a chatty
/// device causes.
pub(super) const FRAME_NOTIFY_GAP: std::time::Duration = std::time::Duration::from_secs(5);
/// A device that asked for nothing this long in the middle of a transfer stopped asking.
pub(super) const STALLED: std::time::Duration = std::time::Duration::from_secs(10);
/// The device's last frame is shown at most this often while nothing else changes.
const CONTACT_REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

/// Fast Poll Stop commands remembered until the radio reports them: one per finished update,
/// so this many covers every network's last one.
const OTA_STOPS: usize = 16;
/// Show the device contact with the running operation's result.
fn show_contact(op: &mut Operation, contact: Value) {
    let mut result = op
        .result
        .take()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    result["device_contact"] = contact;
    op.result = Some(result);
}

/// The transfer job's stage, from its progress reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Downloading or validating the image; nothing is offered yet.
    Preparing,
    Waiting,
    Transferring,
    Confirming,
}
impl Stage {
    fn reported(stage: &str) -> Option<Self> {
        match stage {
            "waiting_for_device" => Some(Self::Waiting),
            "transferring" => Some(Self::Transferring),
            "confirming_version" => Some(Self::Confirming),
            _ => None,
        }
    }
}

/// What the gateway knows about reaching the device during the update, shown with the running
/// operation as `result.device_contact`: why a sleepy device has not started yet.
#[derive(Default)]
struct Contact {
    /// The device's last frame since the update started.
    heard_at: Option<String>,
    /// The last Image Notify the radio reported transmitted; how many it did and did not.
    notify_sent_at: Option<String>,
    notifies_sent: u32,
    notifies_not_confirmed: u32,
    /// The last check-in answered with fast polling, its fast poll timeout and until when the
    /// device may poll fast.
    fast_poll_at: Option<String>,
    fast_poll_seconds: f32,
    fast_poll_until: Option<tokio::time::Instant>,
    /// The Poll Control endpoint the device checked in from.
    poll_control_endpoint: u8,
    /// Fast Poll Stop went out when the update ended.
    fast_poll_stop_sent: bool,
    /// When `heard_at` was last shown.
    shown: Option<tokio::time::Instant>,
}
impl Contact {
    fn json(&self) -> Value {
        json!({"last_heard_at":self.heard_at,"notify_sent_at":self.notify_sent_at,
            "notifies_sent":self.notifies_sent,"notifies_not_confirmed":self.notifies_not_confirmed,
            "fast_poll_requested":self.fast_poll_at.is_some(),"fast_poll_requested_at":self.fast_poll_at,
            "fast_poll_seconds":self.fast_poll_at.as_ref().map(|_| self.fast_poll_seconds),
            "fast_poll_stop_sent":self.fast_poll_stop_sent})
    }
}

impl Actor {
    pub(super) async fn submit_ota(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        target: Uuid,
    ) -> ApiResult<Value> {
        crate::actions::validate(&request)?;
        let policy = self.policy(principal)?;
        if principal == "mqtt" && !self.config.mqtt.ota_updates {
            return Err(ApiError::new(
                403,
                "permission_denied",
                "MQTT firmware updates are disabled.",
            ));
        }
        // MQTT cannot upload artifacts; its explicit opt-in may offer any staged image.
        let shared = principal == "mqtt";
        let resource = self
            .inventory
            .resources
            .get(&target)
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        if request.expected_revision.as_ref() != Some(&resource.revision) {
            return Err(ApiError::new(
                409,
                "revision_conflict",
                "Device revision changed.",
            ));
        }
        let network = resource.network_id;
        let ieee = resource
            .external_ids
            .ieee()
            .map(String::from)
            .ok_or_else(|| ApiError::new(409, "interview_required", "device interview required"))?;
        if !self.radios.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "ready")
        {
            return Err(ApiError::new(
                409,
                "network_not_ready",
                "Start this network before updating device firmware.",
            ));
        }
        if self.ota_jobs.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "ota_busy",
                "Another firmware update is active on this network.",
            ));
        }
        let descriptor =
            self.inventory.descriptors.get(&target).ok_or_else(|| {
                ApiError::new(409, "interview_required", "device interview required")
            })?;
        let endpoint = super::ota_check::ota_client_endpoint(descriptor).ok_or_else(|| {
            ApiError::new(
                422,
                "ota_unsupported",
                "The device did not advertise an OTA Upgrade client.",
            )
        })?;
        if let Some(check) = request.arguments.get("check_id") {
            let check = check
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok())
                .ok_or_else(|| ApiError::invalid("check_id"))?;
            let (entry, _) = self
                .checked_image(principal, policy.admin || shared, check, &request.target)
                .await?;
            return self
                .start_index_ota(principal, request, hash, (network, ieee, endpoint), entry)
                .await;
        }
        let artifact_id = request.arguments["artifact_id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .ok_or_else(|| ApiError::invalid("artifact_id"))?;
        let metadata = self
            .artifacts
            .store
            .artifact(crate::artifacts::Request::Get(artifact_id))
            .await?
            .filter(|m| {
                m.ready
                    && m.kind == crate::artifacts::Kind::Ota
                    && (policy.admin || shared || m.principal == principal)
                    && m.expires_at > Utc::now().timestamp()
            })
            .ok_or_else(|| ApiError::new(404, "not_found", "OTA image not found"))?;
        let lease = self.artifacts.lease(artifact_id)?;
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        let created = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "validating_image".into(),
                completed: 0,
                total: 1000,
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
        let (requests, receiver) = mpsc::channel(4);
        let task = tokio::spawn(crate::ota::run(
            crate::ota::Job {
                id: op.operation_id,
                network,
                ieee: ieee.clone(),
                path: self.artifacts.path(artifact_id),
                length: metadata.length,
                sha256: metadata.sha256,
                allow_downgrade: request.arguments["allow_downgrade"] == true,
                data: None,
                deadline,
                events: self.radio_events.network(),
                lease: Box::new(lease),
            },
            receiver,
        ));
        self.ota_jobs.insert(
            network,
            Job::new(
                op.operation_id,
                (ieee, endpoint),
                request,
                deadline,
                requests,
                task,
            ),
        );
        let result = accepted(&op);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(result)
    }

    /// Upload a W600 weekly schedule: the schedule is an OTA data image the device fetches
    /// after Image Notify, through the network's one transfer job. The operation succeeds
    /// on the device's successful Upgrade End; the schedule is not read back.
    pub(super) async fn submit_schedule_upload(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        component: Uuid,
    ) -> ApiResult<Value> {
        let resource = self
            .inventory
            .resources
            .values()
            .find(|r| r.components.iter().any(|c| c.id == component))
            .cloned()
            .ok_or_else(|| ApiError::new(404, "not_found", "component not found"))?;
        if !self
            .lumi_vendor(resource.id)
            .is_some_and(|(id, v)| id == component && v.has(crate::vendor_lumi_reports::W600))
        {
            return Err(ApiError::new(
                422,
                "unsupported_action",
                "Only the W600 thermostat takes a weekly schedule upload.",
            ));
        }
        let (bytes, records) = crate::vendor::w600_schedule_image(&request.arguments)
            .map_err(|e| ApiError::invalid(format!("{e:#}")))?;
        let network = resource.network_id;
        let ieee = resource
            .external_ids
            .ieee()
            .map(String::from)
            .ok_or_else(|| ApiError::new(409, "interview_required", "device interview required"))?;
        if !self.radios.contains_key(&network)
            || self
                .inventory
                .networks
                .get(&network)
                .is_none_or(|n| n.state != "ready")
        {
            return Err(ApiError::new(
                409,
                "network_not_ready",
                "Start this network before uploading the schedule.",
            ));
        }
        if self.ota_jobs.contains_key(&network) {
            return Err(ApiError::new(
                409,
                "ota_busy",
                "A firmware update or schedule upload is active on this network.",
            ));
        }
        let endpoint = self
            .inventory
            .descriptors
            .get(&resource.id)
            .and_then(super::ota_check::ota_client_endpoint)
            .unwrap_or(1);
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        let created = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "waiting_for_device".into(),
                completed: 0,
                total: 1000,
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
            result: Some(json!({"records":records})),
            error: None,
            principal_id: principal.into(),
            request_hash: hash,
        };
        self.store
            .operation(op.clone())
            .await
            .map_err(|_| ApiError::unavailable())?;
        let (requests, receiver) = mpsc::channel(4);
        let task = tokio::spawn(crate::ota::run(
            crate::ota::Job {
                id: op.operation_id,
                network,
                ieee: ieee.clone(),
                path: Default::default(),
                length: bytes.len() as u64,
                sha256: String::new(),
                allow_downgrade: false,
                data: Some(bytes.into()),
                deadline,
                events: self.radio_events.network(),
                lease: Box::new(()),
            },
            receiver,
        ));
        // Image Notify goes out as the backends' OTA offer.
        let mut notify = request;
        notify.action = "device.ota.update".into();
        self.ota_jobs.insert(
            network,
            Job::new(
                op.operation_id,
                (ieee, endpoint),
                notify,
                deadline,
                requests,
                task,
            ),
        );
        let result = accepted(&op);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(result)
    }

    /// Route a device-originated OTA Upgrade request. Without an active job for the
    /// device, answer queries with "no image available" as an idle OTA server.
    pub(super) fn ota_command(
        &mut self,
        network: Uuid,
        command: crate::device_events::ClusterCommand,
        response: Option<oneshot::Sender<CommandReply>>,
    ) {
        // The device's own query is the freshest report of its running image.
        if command.command == 0x01
            && let Ok(query) = crate::ota::parse_query(&command.payload)
            && let Some(resource) = self
                .radio_index
                .get(&(network, command.ieee.clone()))
                .copied()
        {
            self.remember_ota_identity(
                resource,
                crate::ota_index::Identity {
                    manufacturer_code: query.manufacturer_code,
                    image_type: query.image_type,
                    file_version: query.file_version,
                    hardware_version: query.hardware_version,
                },
            );
        }
        let Some(reply) = response else {
            return;
        };
        let idle = match command.command {
            0x01 => crate::ota::query_response(None),
            0x03 | 0x04 => crate::ota::abort_response(),
            _ => CommandReply::Status(0x81),
        };
        let Some(job) = self
            .ota_jobs
            .get_mut(&network)
            .filter(|j| j.ieee.eq_ignore_ascii_case(&command.ieee) && !j.requests.is_closed())
        else {
            let _ = reply.send(idle);
            return;
        };
        // The device is awake and asking: no Image Notify follows its frames until it stops.
        job.last_request = Some(tokio::time::Instant::now());
        job.contact.heard_at = Some(now());
        if let Err(mpsc::error::TrySendError::Full(crate::ota::Message::Command {
            reply, ..
        })) = job
            .requests
            .try_send(crate::ota::Message::Command { command, reply })
        {
            // The job is busy serving earlier requests; ask the device to retry shortly.
            let _ = reply.send(crate::ota::wait_response(1));
        }
    }

    /// Ask a running transfer to stop; it refuses once the device was told to apply.
    pub(super) async fn cancel_ota(&self, id: Uuid) -> bool {
        let Some(requests) = self
            .ota_jobs
            .values()
            .find(|j| j.operation == id)
            .map(|j| j.requests.clone())
        else {
            return false;
        };
        let (reply, answer) = oneshot::channel();
        let wait = std::time::Duration::from_secs(2);
        tokio::time::timeout(wait, requests.send(crate::ota::Message::Cancel { reply }))
            .await
            .is_ok_and(|sent| sent.is_ok())
            && matches!(tokio::time::timeout(wait, answer).await, Ok(Ok(true)))
    }

    /// Queue Image Notify through the network's ordinary radio queue.
    fn ota_notify(&mut self, network: Uuid) {
        let Some(job) = self.ota_jobs.get(&network) else {
            return;
        };
        let Some(worker) = self.radios.get(&network) else {
            return;
        };
        let deadline = job
            .deadline
            .min(tokio::time::Instant::now() + std::time::Duration::from_secs(30));
        let _ = worker.commands.try_send(radio::Command {
            _reservation: None,
            id: job.operation,
            request: job.request.clone(),
            ieee: Some(job.ieee.clone()),
            endpoint: Some(job.endpoint),
            address: None,
            deadline,
        });
    }

    /// Send the rest of an Image Page through the network's ordinary radio queue. A page that
    /// does not fit the queue is not sent; the device asks for the missing data again.
    fn ota_page(&mut self, network: Uuid, sequence: u8, spacing_ms: u16, blocks: Vec<Vec<u8>>) {
        // One page in flight per transfer: a later page waits for the device to ask again.
        let Some(job) = self.ota_jobs.get_mut(&network).filter(|j| j.page.is_none()) else {
            return;
        };
        let Some(worker) = self.radios.get(&network) else {
            return;
        };
        let id = Uuid::new_v4();
        let mut request = job.request.clone();
        request.request_id = id;
        request.action = "device.ota.page".into();
        request.arguments = crate::ota::page_arguments_json(sequence, spacing_ms, &blocks);
        let deadline = job.deadline.min(
            tokio::time::Instant::now()
                + std::time::Duration::from_millis(
                    u64::from(spacing_ms) * (blocks.len() as u64 + 1),
                )
                + std::time::Duration::from_secs(10),
        );
        if worker
            .commands
            .try_send(radio::Command {
                _reservation: None,
                id,
                request,
                ieee: Some(job.ieee.clone()),
                endpoint: Some(job.endpoint),
                address: None,
                deadline,
            })
            .is_ok()
        {
            job.page = Some(id);
        }
    }

    /// Radio notifications for an active job's Image Notify or page never finish the operation.
    pub(super) fn ota_radio_owned(&self, id: Uuid) -> bool {
        self.ota_jobs
            .values()
            .any(|j| j.operation == id || j.page == Some(id))
    }

    pub(super) async fn ota_notified(
        &mut self,
        id: Uuid,
        result: Option<Value>,
    ) -> anyhow::Result<()> {
        // A page's blocks are not evidence of their own; the device's next request is.
        if let Some(job) = self.ota_jobs.values_mut().find(|j| j.page == Some(id)) {
            job.page = None;
            return Ok(());
        }
        let source = result
            .as_ref()
            .and_then(|r| r["source"].as_str())
            .unwrap_or("unknown")
            .to_owned();
        let status = if result.is_some() {
            "transmitted"
        } else {
            "not_confirmed"
        };
        let Some(job) = self.ota_jobs.values_mut().find(|j| j.operation == id) else {
            return Ok(());
        };
        if result.is_some() {
            job.contact.notify_sent_at = Some(now());
            job.contact.notifies_sent = job.contact.notifies_sent.saturating_add(1);
        } else {
            job.contact.notifies_not_confirmed =
                job.contact.notifies_not_confirmed.saturating_add(1);
        }
        let contact = job.contact.json();
        let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) else {
            return Ok(());
        };
        // The first notify of each status is evidence; later ones are counted in the device
        // contact, so a long wait for a sleepy device does not grow the record.
        let first = !op
            .evidence
            .iter()
            .any(|e| e["kind"] == "image_notify" && e["status"] == status);
        if first {
            op.evidence
                .push(json!({"kind":"image_notify","at":now(),"source":source,"status":status}));
        }
        show_contact(op, contact);
        let op = op.clone();
        if first {
            self.store.operation(op.clone()).await?;
        }
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }

    /// One of the device's frames other than an OTA request arrived: while the update waits
    /// for the device to ask, or the device stopped asking mid-transfer, Image Notify follows
    /// at once, while the device polls its parent after transmitting.
    pub(super) fn ota_heard(&mut self, id: Uuid) {
        if self.ota_jobs.is_empty() {
            return;
        }
        let Some(resource) = self.inventory.resources.get(&id) else {
            return;
        };
        let network = resource.network_id;
        let Some(job) = self.ota_jobs.get_mut(&network).filter(|j| {
            resource
                .external_ids
                .ieee()
                .is_some_and(|ieee| ieee.eq_ignore_ascii_case(&j.ieee))
        }) else {
            return;
        };
        let at = tokio::time::Instant::now();
        job.contact.heard_at = Some(now());
        // Nothing is offered or shown while the image is downloaded or validated.
        if job.stage == Stage::Preparing {
            return;
        }
        let notify = job.frame_notify_due(at);
        if notify {
            job.frame_notify = Some(at);
        }
        let refresh = job
            .contact
            .shown
            .is_none_or(|shown| at >= shown + CONTACT_REFRESH);
        if notify {
            self.ota_notify(network);
        }
        if notify || refresh {
            self.ota_show_contact(network);
        }
    }

    /// A Poll Control check-in arrived; the radio session already answered it from the
    /// network's fast-poll target. Record a fast-polling answer for the update's device.
    pub(super) fn ota_check_in(&mut self, network: Uuid, ieee: &str, endpoint: u8) {
        let Some(answer) = self
            .fast_poll
            .get(&network)
            .map(|target| target.check_in_response(ieee, tokio::time::Instant::now()))
            .filter(|answer| answer[0] == 1)
        else {
            return;
        };
        let Some(job) = self
            .ota_jobs
            .get_mut(&network)
            .filter(|j| j.ieee.eq_ignore_ascii_case(ieee))
        else {
            return;
        };
        let quarters = u16::from_le_bytes([answer[1], answer[2]]);
        job.contact.fast_poll_at = Some(now());
        job.contact.fast_poll_seconds = f32::from(quarters) / 4.0;
        job.contact.fast_poll_until = Some(
            tokio::time::Instant::now()
                + std::time::Duration::from_millis(u64::from(quarters) * 250),
        );
        job.contact.poll_control_endpoint = endpoint;
        self.ota_show_contact(network);
    }

    /// The transfer job reported its stage: frames are followed by Image Notify and check-ins
    /// ask for fast polling accordingly. The device contact goes out with the progress.
    pub(super) fn ota_stage(&mut self, id: Uuid, stage: &str) {
        let Some(stage) = Stage::reported(stage) else {
            return;
        };
        let Some((network, job)) = self.ota_jobs.iter_mut().find(|(_, j)| j.operation == id) else {
            return;
        };
        job.stage = stage;
        let target = job.fast_poll_target();
        let contact = job.contact.json();
        let network = *network;
        if let Some(fast_poll) = self.fast_poll.get(&network) {
            fast_poll.set(target);
        }
        if let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) {
            show_contact(op, contact);
        }
    }

    /// Show the update's device contact with its running operation.
    fn ota_show_contact(&mut self, network: Uuid) {
        let Some(job) = self.ota_jobs.get_mut(&network) else {
            return;
        };
        job.contact.shown = Some(tokio::time::Instant::now());
        let (id, contact) = (job.operation, job.contact.json());
        if let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) {
            show_contact(op, contact);
            op.updated_at = now();
            let op = op.clone();
            self.emit("operation", op.target.clone(), json!(op));
        }
    }

    /// The update ended: check-ins no longer ask for fast polling, and a device that may
    /// still poll fast because of it is told to stop. Returns the final device contact once
    /// the image was offered.
    fn ota_release(&mut self, network: Uuid, job: &mut Job) -> Option<Value> {
        if let Some(fast_poll) = self.fast_poll.get(&network) {
            fast_poll.set(None);
        }
        let now_at = tokio::time::Instant::now();
        if job
            .contact
            .fast_poll_until
            .is_some_and(|until| now_at < until)
            && let Some(worker) = self.radios.get(&network)
        {
            let id = Uuid::new_v4();
            let mut request = job.request.clone();
            request.request_id = id;
            request.action = crate::ota::FAST_POLL_STOP.into();
            request.arguments = json!({});
            let sent = worker
                .commands
                .try_send(radio::Command {
                    _reservation: None,
                    id,
                    request,
                    ieee: Some(job.ieee.clone()),
                    endpoint: Some(job.contact.poll_control_endpoint),
                    address: None,
                    deadline: now_at + std::time::Duration::from_secs(10),
                })
                .is_ok();
            if sent {
                if self.ota_stops.len() == OTA_STOPS {
                    self.ota_stops.pop_front();
                }
                self.ota_stops.push_back(id);
            }
            job.contact.fast_poll_stop_sent = sent;
        }
        (job.stage != Stage::Preparing).then(|| job.contact.json())
    }

    /// Fast Poll Stop commands still in the radio queue; no operation record owns them.
    pub(super) fn ota_stop_owned(&self, id: Uuid) -> bool {
        self.ota_stops.contains(&id)
    }
    pub(super) fn ota_stop_done(&mut self, id: Uuid) {
        self.ota_stops.retain(|stop| *stop != id);
    }

    pub(super) async fn ota_event(
        &mut self,
        network: Uuid,
        id: Uuid,
        update: crate::ota::Update,
    ) -> anyhow::Result<()> {
        // A firmware check runs outside the transfer jobs.
        let update = match update {
            crate::ota::Update::Checked { report } => return self.ota_checked(id, report).await,
            update => update,
        };
        if self
            .ota_jobs
            .get(&network)
            .is_none_or(|j| j.operation != id)
        {
            return Ok(());
        }
        match update {
            crate::ota::Update::Staged {
                artifact,
                provenance,
            } => {
                if let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) {
                    let mut evidence = provenance.clone();
                    evidence["kind"] = json!("image_downloaded");
                    evidence["at"] = json!(now());
                    evidence["artifact_id"] = artifact["artifact_id"].clone();
                    evidence["sha256"] = artifact["sha256"].clone();
                    op.evidence.push(evidence);
                    // A scheduled update keeps its window beside the download provenance.
                    let mut result = op
                        .result
                        .take()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    result["artifact"] = artifact;
                    result["source"] = provenance;
                    op.result = Some(result);
                    op.progress = Some(Progress {
                        stage: "validating_image".into(),
                        completed: 0,
                        total: 1000,
                    });
                    op.updated_at = now();
                    let op = op.clone();
                    self.store.operation(op.clone()).await?;
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
            }
            crate::ota::Update::Checked { .. } => {}
            crate::ota::Update::Validated { image } => {
                if let Some(op) = self.operations.get_mut(&id).filter(|o| o.active()) {
                    // Keep the provenance of an index image beside the validated header.
                    let mut result = op
                        .result
                        .take()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({}));
                    result["image"] = json!(image);
                    op.result = Some(result);
                    op.evidence
                        .push(json!({"kind":"image_validated","at":now(),"sha256":image.sha256}));
                    op.updated_at = now();
                    let op = op.clone();
                    self.store.operation(op.clone()).await?;
                    self.operations.insert(id, op.clone());
                    self.emit("operation", op.target.clone(), json!(op));
                }
                self.ota_notify(network);
            }
            crate::ota::Update::Notify => self.ota_notify(network),
            crate::ota::Update::Page {
                sequence,
                spacing_ms,
                blocks,
            } => self.ota_page(network, sequence, spacing_ms, blocks),
            crate::ota::Update::Finished {
                status,
                result,
                error,
            } => {
                // The job ends here: check-ins stop asking for fast polling and the final device
                // contact goes into the outcome.
                if let Some(mut job) = self.ota_jobs.remove(&network)
                    && let Some(contact) = self.ota_release(network, &mut job)
                    && let Some(op) = self.operations.get_mut(&id).filter(|o| o.active())
                {
                    show_contact(op, contact);
                }
                // The network's transfer slot is free for a scheduled update waiting on it.
                self.kick_ota_schedules();
                self.finish_ota(id, &status, result, error).await?;
            }
        }
        Ok(())
    }

    async fn finish_ota(
        &mut self,
        id: Uuid,
        status: &str,
        result: Value,
        error: Option<Value>,
    ) -> anyhow::Result<()> {
        let Some(mut op) = self.operations.get(&id).filter(|o| o.active()).cloned() else {
            return Ok(());
        };
        op.status = status.into();
        op.updated_at = now();
        let completed = status == "succeeded";
        // A data image (the W600 schedule) completes with the device's Upgrade End: it was
        // delivered, and nothing reads back whether the device applied it.
        let data_image = op.action != "device.ota.update";
        op.progress = Some(Progress {
            stage: match (data_image, completed) {
                (false, true) => "complete",
                (false, false) => "not_applied",
                (true, true) => "delivered",
                (true, false) => "not_delivered",
            }
            .into(),
            completed: if completed { 1000 } else { 0 },
            total: 1000,
        });
        if completed {
            op.evidence
                .push(json!({"kind":"protocol_response","at":now(),
                "source":if data_image { "upgrade_end" } else { "device_query" }}));
        }
        let mut result = result;
        // An index image keeps its download provenance in the final result.
        if result.is_object()
            && let Some(previous) = op.result.as_ref()
        {
            for key in [
                "source",
                "artifact",
                "records",
                "scheduled",
                "device_contact",
            ] {
                if result.get(key).is_none()
                    && let Some(value) = previous.get(key)
                {
                    result[key] = value.clone();
                }
            }
        }
        if completed && !data_image {
            // Reconcile capabilities, firmware identity and profile assignment through the
            // ordinary interview path; its own operation reports that outcome.
            result["reinterview"] = match self.ota_reinterview(&op).await {
                Ok(id) => json!({"operation_id":id}),
                Err(e) => json!({"error":{"code":e.code,"message":e.message}}),
            };
        }
        if !result.is_null() {
            op.result = Some(result);
        }
        op.error = error;
        self.store.operation(op.clone()).await?;
        self.operations.insert(id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(())
    }

    async fn ota_reinterview(&mut self, op: &Operation) -> ApiResult<Value> {
        let target = op
            .target
            .id
            .parse::<Uuid>()
            .map_err(|_| ApiError::unavailable())?;
        let revision = self
            .inventory
            .resources
            .get(&target)
            .map(|r| r.revision.clone())
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        let request = OperationRequest {
            request_id: Uuid::new_v4(),
            admit_before: (Utc::now() + Duration::seconds(30))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            target: op.target.clone(),
            action: "device.interview".into(),
            arguments: json!({}),
            timeout_ms: 60_000,
            expected_revision: Some(revision),
            confirm_within_ms: None,
        };
        let principal = op.principal_id.clone();
        let receipt = Box::pin(self.submit_inner(&principal, request)).await?;
        Ok(receipt["operation_id"].clone())
    }

    /// A stopped radio cannot continue the device's transfer; the device keeps its
    /// partial image only if it implements resumption for a later request.
    pub(super) async fn end_ota(&mut self, network: Uuid) -> anyhow::Result<()> {
        if let Some(mut job) = self.ota_jobs.remove(&network) {
            // The stopped radio cannot send Fast Poll Stop; the device's fast polling ends by
            // its own timeout, at most `crate::ota::FAST_POLL`.
            if let Some(contact) = self.ota_release(network, &mut job)
                && let Some(op) = self
                    .operations
                    .get_mut(&job.operation)
                    .filter(|o| o.active())
            {
                show_contact(op, contact);
            }
            self.finish_ota(
                job.operation,
                "unknown",
                Value::Null,
                Some(json!({"code":"network_stopped","message":"The network stopped during the firmware update; request it again after starting the network."})),
            )
            .await?;
        }
        self.end_ota_check(network);
        self.end_ota_version_reads(network);
        Ok(())
    }

    /// The image a retained check found for this device, revalidated against current settings,
    /// and the file version the device ran when it was checked.
    pub(super) async fn checked_image(
        &self,
        principal: &str,
        any: bool,
        id: Uuid,
        target: &Target,
    ) -> ApiResult<(crate::ota_index::Entry, u32)> {
        let gone = || {
            ApiError::new(
                404,
                "check_not_found",
                "That firmware check is no longer available; check for updates again.",
            )
        };
        // A check older than the recent window is read from its stored row.
        if self.operations.status(&id) != Some("succeeded") {
            return Err(gone());
        }
        let op = self.retained_operation(id).await?.ok_or_else(gone)?;
        if !(any || op.principal_id == principal)
            || !crate::operation_log::CompactTarget::new(&op.target).is(target)
            || op.action != "device.ota.check"
        {
            return Err(gone());
        }
        let result = op.result.unwrap_or_default();
        if result["status"] != "update_available" {
            return Err(ApiError::new(
                409,
                "no_update",
                "That firmware check found no update to install.",
            ));
        }
        let mut image = result["image"].clone();
        // The vendor name and a local image's directory are shown with a check's result; the
        // retained entry is the rest.
        if let Some(fields) = image.as_object_mut() {
            fields.remove("vendor");
            fields.remove("directory");
        }
        let entry: crate::ota_index::Entry = serde_json::from_value(image).map_err(|_| gone())?;
        let from = result["current"]["file_version"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(gone)?;
        if !self.config.ota.configured(&entry.index_url) {
            return Err(ApiError::new(
                409,
                "source_removed",
                "The update source of that check is no longer configured; check for updates again.",
            ));
        }
        entry
            .validate(&self.config.ota.image_hosts)
            .map_err(|e| ApiError::new(409, "image_not_allowed", format!("{e:#}")))?;
        Ok((entry, from))
    }

    /// Download the checked image and continue with the ordinary transfer job. The network's
    /// transfer slot is held from admission, so the download counts as the network's update.
    pub(super) async fn start_index_ota(
        &mut self,
        principal: &str,
        request: OperationRequest,
        hash: String,
        (network, ieee, endpoint): (Uuid, String, u8),
        entry: crate::ota_index::Entry,
    ) -> ApiResult<Value> {
        let artifact_id = Uuid::new_v4();
        let lease = self.artifacts.lease(artifact_id)?;
        let buffers = self
            .outbound_bytes
            .clone()
            .try_acquire_many_owned((2 * crate::artifacts::CHUNK) as u32)
            .map_err(|_| ApiError::new(429, "resource_limit", "download buffers exhausted"))?;
        let deadline =
            tokio::time::Instant::now() + std::time::Duration::from_millis(request.timeout_ms);
        let created = now();
        let op = Operation {
            progress: Some(Progress {
                stage: "downloading_image".into(),
                completed: 0,
                total: 1000,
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
        let (requests, receiver) = mpsc::channel(4);
        let task = tokio::spawn(crate::ota_index::install(
            crate::ota_index::Install {
                id: op.operation_id,
                network,
                ieee: ieee.clone(),
                artifact_id,
                principal: principal.into(),
                entry,
                hosts: self.config.ota.image_hosts.clone(),
                deadline,
                events: self.radio_events.network(),
                artifacts: self.artifacts.clone(),
                lease,
                buffers,
            },
            receiver,
        ));
        self.ota_jobs.insert(
            network,
            Job::new(
                op.operation_id,
                (ieee, endpoint),
                request,
                deadline,
                requests,
                task,
            ),
        );
        let result = accepted(&op);
        self.operations.insert(op.operation_id, op.clone());
        self.emit("operation", op.target.clone(), json!(op));
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration as Span;

    fn job(deadline: tokio::time::Instant) -> Job {
        let (requests, _) = mpsc::channel(1);
        Job::new(
            Uuid::nil(),
            ("0x00124b0000000001".into(), 1),
            OperationRequest {
                request_id: Uuid::nil(),
                admit_before: now(),
                target: Target {
                    kind: "resource".into(),
                    id: Uuid::nil().to_string(),
                },
                action: "device.ota.update".into(),
                arguments: json!({}),
                timeout_ms: 60_000,
                expected_revision: None,
                confirm_within_ms: None,
            },
            deadline,
            requests,
            tokio::spawn(async {}),
        )
    }

    #[tokio::test]
    async fn frames_are_followed_by_image_notify_only_while_the_update_waits_for_the_device() {
        let start = tokio::time::Instant::now();
        let mut job = job(start + Span::from_secs(3600));
        // Nothing is offered while the image is downloaded or validated.
        assert!(!job.frame_notify_due(start));
        for stage in [Stage::Waiting, Stage::Confirming] {
            job.stage = stage;
            job.frame_notify = None;
            assert!(job.frame_notify_due(start), "{stage:?}");
            // At most one notify per gap, however often the device transmits.
            job.frame_notify = Some(start);
            assert!(!job.frame_notify_due(start + FRAME_NOTIFY_GAP - Span::from_millis(1)));
            assert!(job.frame_notify_due(start + FRAME_NOTIFY_GAP));
        }
        // A device that keeps asking mid-transfer is left alone; one that stopped is notified.
        job.stage = Stage::Transferring;
        job.frame_notify = None;
        job.last_request = Some(start);
        assert!(!job.frame_notify_due(start + STALLED - Span::from_millis(1)));
        assert!(job.frame_notify_due(start + STALLED));
        // Without a request on record the device is not asking.
        job.last_request = None;
        assert!(job.frame_notify_due(start));
    }

    #[tokio::test]
    async fn check_ins_ask_for_fast_polling_only_while_the_update_waits_or_transfers() {
        let deadline = tokio::time::Instant::now() + Span::from_secs(3600);
        let mut job = job(deadline);
        assert_eq!(job.fast_poll_target(), None);
        for stage in [Stage::Waiting, Stage::Transferring] {
            job.stage = stage;
            assert_eq!(
                job.fast_poll_target(),
                Some(("0x00124b0000000001".into(), deadline)),
                "{stage:?}"
            );
        }
        // The device restarts with the image: it is not asked to poll fast any more.
        job.stage = Stage::Confirming;
        assert_eq!(job.fast_poll_target(), None);
    }

    #[test]
    fn reported_stages_map_to_the_job_stages() {
        assert_eq!(Stage::reported("waiting_for_device"), Some(Stage::Waiting));
        assert_eq!(Stage::reported("transferring"), Some(Stage::Transferring));
        assert_eq!(
            Stage::reported("confirming_version"),
            Some(Stage::Confirming)
        );
        assert_eq!(Stage::reported("validating_image"), None);
    }

    #[test]
    fn the_device_contact_shows_fast_polling_with_its_timeout() {
        let mut contact = Contact::default();
        let shown = contact.json();
        assert_eq!(shown["fast_poll_requested"], false);
        assert!(shown["fast_poll_seconds"].is_null());
        assert!(shown["last_heard_at"].is_null());
        contact.fast_poll_at = Some("2026-10-15T00:00:00.000Z".into());
        contact.fast_poll_seconds = 30.0;
        contact.notifies_sent = 2;
        let shown = contact.json();
        assert_eq!(shown["fast_poll_requested"], true);
        assert_eq!(shown["fast_poll_seconds"], 30.0);
        assert_eq!(shown["notifies_sent"], 2);
    }
}
