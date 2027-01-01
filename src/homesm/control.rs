//! Stopping, starting and restarting a network on HomeSM's request (`docs/homesm-module.md`,
//! "Stopping and starting a network"): `operation.start` with `network_stop`, `network_start`
//! or `network_restart` and the network's id in `options.network`, as zeesm's `network.stop`,
//! `network.start` and `network.restart`. A network HomeSM stopped stays stopped when the
//! module or the machine starts again: the stop also takes it out of the networks that start
//! with the module (zeesm's `autostart`, through `network.settings.set`, first), and a start or
//! a restart puts it back first. The operation ends `done` once zeesm's record shows the
//! network as asked: stopped with nothing of its radio held (a checkpoint capture the stop
//! continues included), or running.

use super::{Module, Pending, error_text, refusal};
use crate::app::Action;
use homesm_protocol::{OpState, Operation, OperationStartParams, RpcError, code};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// zeesm's longest change of a network's settings.
const SETTINGS_MS: u64 = 60_000;
/// zeesm's longest stop: draining the radio's queue (10 s) and capturing the checkpoint (30 s).
const STOP_MS: u64 = 60_000;
/// zeesm's longest start and restart, as its web UI gives them.
const START_MS: u64 = 120_000;
/// How long a network may take, once zeesm's operations ended, to be as asked: a checkpoint
/// capture a stop continues after it (at most two minutes), or a start inspection the stop
/// overtook.
const SETTLE: Duration = Duration::from_secs(180);

/// What HomeSM asked of the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Stop,
    Start,
    Restart,
}

impl Ask {
    /// Whether the network starts with the module afterwards.
    fn autostart(self) -> bool {
        self != Ask::Stop
    }
}

/// The zeesm operation a control waits for.
pub(super) enum Wait {
    /// The network's `autostart`.
    Settings,
    /// Its `network.stop`, `network.start` or `network.restart`.
    Lifecycle,
}

/// A stop, start or restart HomeSM asked for, one per network at a time.
pub(super) struct Control {
    pub(super) op: String,
    pub(super) network: Uuid,
    ask: Ask,
    /// What zeesm said when its lifecycle operation ended: the network was as asked already.
    already: bool,
    /// zeesm's operations ended: the network must be as asked by then.
    pub(super) settle_until: Option<Instant>,
}

/// Whether HomeSM may stop, start and restart the network: zeesm knows its coordinator. A
/// network zeesm never ran is set up only by starting with the module, so stopping it for good
/// would leave nothing that says it is set up; it holds nothing of its radio while it does not
/// run.
pub(super) fn controllable(record: &Value) -> bool {
    record["coordinator_identity"].is_object()
}

/// Why a start or restart did not end with the network running, in plain words, with zeesm's
/// own words at the end.
pub(super) fn start_failure(record: &Value, title: &str) -> String {
    let said = error_text(record, "zeesm did not say why");
    let reason = record["error"]["code"].as_str().unwrap_or_default();
    super::clip(match reason {
        "network_start_timeout"
        | "coordinator_inspection_failed"
        | "connection_failed"
        | "operation_expired" => format!(
            "The radio did not answer, so the {title} did not start: check that it is plugged in or switched on, can be reached, and runs Zigbee coordinator firmware. zeesm: {said}"
        ),
        "blank_radio" | "no_saved_network" => format!(
            "The radio holds no Zigbee network: the set-up \"Set up the Zigbee network\" restores the network onto it. zeesm: {said}"
        ),
        "coordinator_identity_mismatch" | "radio_changed" => format!(
            "The radio runs another Zigbee network now, so the {title} did not start on it. zeesm: {said}"
        ),
        _ => format!("The {title} did not start. zeesm: {said}"),
    })
}

impl Module {
    /// The network a control names by its id in `health`: 1001 for one the module does not
    /// report; without one, the only network.
    pub(super) fn controlled(&self, named: Option<&str>) -> Result<super::Listed, RpcError> {
        let mut listed = self.listed();
        match named {
            Some(id) => listed
                .into_iter()
                .find(|n| n.id.to_string() == id)
                .ok_or_else(|| {
                    RpcError::new(
                        code::UNKNOWN_DEVICE,
                        format!("options.network names no Zigbee network of this module: {id}"),
                    )
                }),
            None if listed.len() == 1 => Ok(listed.remove(0)),
            None if listed.is_empty() => Err(RpcError::new(
                code::UNKNOWN_DEVICE,
                "no Zigbee network is set up yet",
            )),
            None => Err(RpcError::new(
                code::INVALID_ARGUMENTS,
                format!(
                    "this module has {} Zigbee networks: options.network names the one",
                    listed.len()
                ),
            )),
        }
    }

    /// `operation.start` of `network_stop`, `network_start` or `network_restart`: answered once
    /// zeesm admitted its first step, refused with zeesm's refusal (1004 while zeesm is busy
    /// with the network), 1001, 1002, or 1004 while another control or a set-up conversation
    /// works on it.
    pub(super) async fn control_start(
        &mut self,
        params: OperationStartParams,
        ask: Ask,
    ) -> Result<(), RpcError> {
        let listed = self.controlled(params.network_id())?;
        let network = listed.id;
        if !controllable(&listed.record) {
            return Err(RpcError::new(
                code::UNSUPPORTED_COMMAND,
                format!(
                    "the {} has not run yet: it starts with the module, and the set-up \"Set up the Zigbee network\" reaches its radio",
                    listed.title
                ),
            ));
        }
        if self.controls.iter().any(|c| c.network == network) {
            return Err(RpcError::new(
                code::BUSY,
                format!(
                    "the {} is being stopped or started already: wait for it",
                    listed.title
                ),
            ));
        }
        if let Some(open) = self.setup.as_ref().filter(|s| {
            !s.finished()
                && !s.waiting()
                && !s.abandoned()
                && s.network().is_none_or(|n| n == network)
        }) {
            return Err(RpcError::new(
                code::BUSY,
                format!(
                    "the set-up conversation \"{}\" is working on the {}: wait for it",
                    open.title(),
                    listed.title
                ),
            ));
        }
        let op = params.op;
        let first = if self.autostart(network) == Some(ask.autostart()) {
            self.lifecycle(&op, network, ask).await?
        } else {
            self.control_submit(
                &op,
                network,
                "network.settings.set",
                json!({"autostart": ask.autostart()}),
                SETTINGS_MS,
                Wait::Settings,
            )
            .await?
        };
        tracing::debug!(%op, %network, zeesm = %first, ?ask, "network control accepted");
        self.start_failed.remove(&network);
        self.controls.push(Control {
            op: op.clone(),
            network,
            ask,
            already: false,
            settle_until: None,
        });
        self.notifier.operation(
            Operation::new(&op, OpState::Running)
                .progress(0.0)
                .evidence(match ask {
                    Ask::Stop => format!("Stopping the {}.", listed.title),
                    Ask::Start => format!("Starting the {}.", listed.title),
                    Ask::Restart => format!("Restarting the {}.", listed.title),
                }),
        );
        Ok(())
    }

    /// Whether the network starts with the module, as its settings say.
    pub(super) fn autostart(&self, network: Uuid) -> Option<bool> {
        self.config
            .networks
            .iter()
            .find(|n| n.id == network)
            .map(|n| n.autostart)
    }

    /// Submits one of a control's steps on the network at its revision as zeesm has it now,
    /// which a settings change just before moved on.
    async fn control_submit(
        &mut self,
        op: &str,
        network: Uuid,
        action: &str,
        arguments: Value,
        timeout_ms: u64,
        wait: Wait,
    ) -> Result<Uuid, RpcError> {
        let record = self
            .call(Action::Query {
                collection: "networks".into(),
                id: Some(network.to_string()),
                limit: 1,
                cursor: None,
            })
            .await
            .map_err(|e| refusal(&e))?;
        let mut request = super::operation_request(
            ("network", network.to_string()),
            action,
            arguments,
            timeout_ms,
        );
        request.expected_revision = record["revision"].as_str().map(str::to_owned);
        self.submit(
            request,
            Pending::Control {
                op: op.to_owned(),
                wait,
            },
        )
        .await
    }

    /// zeesm's operation for what was asked: a restart of a network that is stopped starts it.
    async fn lifecycle(&mut self, op: &str, network: Uuid, ask: Ask) -> Result<Uuid, RpcError> {
        let stopped = self
            .networks
            .get(&network)
            .is_some_and(|n| n["state"] == "stopped" && n["lifecycle_operation"].is_null());
        let (action, timeout_ms) = match ask {
            Ask::Stop => ("network.stop", STOP_MS),
            Ask::Restart if !stopped => ("network.restart", START_MS),
            Ask::Start | Ask::Restart => ("network.start", START_MS),
        };
        self.control_submit(op, network, action, json!({}), timeout_ms, Wait::Lifecycle)
            .await
    }

    /// One of a control's zeesm operations ended: the next step, or the end.
    pub(super) async fn control_ended(&mut self, op: &str, wait: Wait, record: &Value) {
        let Some(index) = self.controls.iter().position(|c| c.op == op) else {
            return;
        };
        let (network, ask) = (self.controls[index].network, self.controls[index].ask);
        let title = self.title_of(network);
        if record["status"] != "succeeded" {
            let error = match (wait, ask) {
                (Wait::Settings, _) => super::clip(format!(
                    "zeesm did not change whether the {title} starts with the module. zeesm: {}",
                    error_text(record, "zeesm did not say why")
                )),
                (Wait::Lifecycle, Ask::Stop) => super::clip(format!(
                    "The {title} did not stop. zeesm: {}",
                    error_text(record, "zeesm did not say why")
                )),
                (Wait::Lifecycle, _) => start_failure(record, &title),
            };
            self.control_over(index, Err(error));
            return;
        }
        match wait {
            Wait::Settings => {
                // The settings file changed: the module follows it, then the network goes.
                self.follow_memberships().await;
                if let Err(error) = self.lifecycle(op, network, ask).await {
                    let error = super::clip(match ask {
                        Ask::Stop => format!("The {title} did not stop. zeesm: {}", error.message),
                        _ => format!("The {title} did not start. zeesm: {}", error.message),
                    });
                    if let Some(index) = self.controls.iter().position(|c| c.op == op) {
                        self.control_over(index, Err(error));
                    }
                }
            }
            Wait::Lifecycle => {
                let control = &mut self.controls[index];
                control.already = record["result"]["already_in_state"] == true;
                control.settle_until = Some(Instant::now() + SETTLE);
                self.control_check(network);
            }
        }
    }

    /// A control whose zeesm operations ended ends once the network's record shows it as
    /// asked: stopped, with no checkpoint capture holding its radio any more, or running.
    pub(super) fn control_check(&mut self, network: Uuid) {
        let Some(index) = self
            .controls
            .iter()
            .position(|c| c.network == network && c.settle_until.is_some())
        else {
            return;
        };
        let title = self.title_of(network);
        let Some(record) = self.networks.get(&network) else {
            self.control_over(index, Err(format!("The {title} was removed.")));
            return;
        };
        let control = &self.controls[index];
        let done = match control.ask {
            Ask::Stop => {
                record["state"] == "stopped"
                    && record["lifecycle_operation"].is_null()
                    && record["progress"]["stage"] != "saving_checkpoint"
            }
            Ask::Start | Ask::Restart => self.running(network),
        };
        if !done {
            return;
        }
        let evidence = match (control.ask, control.already) {
            (Ask::Stop, true) => format!("The {title} was stopped already."),
            (Ask::Stop, false) => format!(
                "The {title} is stopped and stays stopped until it is started; its radio is free."
            ),
            (Ask::Start, true) => format!("The {title} runs already."),
            (Ask::Start | Ask::Restart, _) => format!("The {title} is running."),
        };
        self.control_over(index, Ok(evidence));
    }

    /// Controls whose network did not become as asked in time fail.
    pub(super) fn controls_overdue(&mut self) {
        let now = Instant::now();
        while let Some(index) = self
            .controls
            .iter()
            .position(|c| c.settle_until.is_some_and(|until| until <= now))
        {
            let title = self.title_of(self.controls[index].network);
            let error = match self.controls[index].ask {
                Ask::Stop => {
                    format!("zeesm stopped the {title} but did not let its radio go in time.")
                }
                Ask::Start | Ask::Restart => {
                    format!("zeesm started the {title}, but it does not run.")
                }
            };
            self.control_over(index, Err(error));
        }
    }

    /// The control ends with its evidence, or fails with why; a start or restart that failed
    /// leaves the network `failed` with why until it runs or is stopped or started again.
    fn control_over(&mut self, index: usize, outcome: Result<String, String>) {
        let control = self.controls.remove(index);
        let update = match outcome {
            Ok(evidence) => Operation::new(&control.op, OpState::Done)
                .progress(100.0)
                .evidence(evidence),
            Err(error) => {
                if control.ask != Ask::Stop {
                    self.start_failed.insert(control.network, error.clone());
                }
                Operation::new(&control.op, OpState::Failed).error(error)
            }
        };
        self.notifier.operation(update);
        self.report_health();
    }

    /// Whether `op` stops, starts or restarts a network for HomeSM.
    pub(super) fn is_control(&self, op: &str) -> bool {
        self.controls.iter().any(|c| c.op == op)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_zeesm_ran_is_controlled_and_one_it_never_ran_is_not() {
        let known = json!({"state": "stopped", "coordinator_identity": {"coordinator_ieee": "0x00124b0000000000"}});
        assert!(controllable(&known));
        assert!(!controllable(&json!({"state": "startup"})));
        assert!(!controllable(
            &json!({"state": "stopped", "coordinator_identity": null})
        ));
    }

    #[test]
    fn a_failed_start_says_why_in_plain_words() {
        let failed = |code: &str| json!({"status": "failed", "error": {"code": code, "message": "Coordinator startup deadline elapsed."}});
        let silent = start_failure(&failed("network_start_timeout"), "Zigbee network");
        assert!(
            silent.starts_with("The radio did not answer, so the Zigbee network did not start")
                && silent.ends_with("zeesm: Coordinator startup deadline elapsed."),
            "{silent}"
        );
        assert!(
            start_failure(&failed("blank_radio"), "Zigbee network")
                .starts_with("The radio holds no Zigbee network"),
        );
        assert!(
            start_failure(&failed("coordinator_identity_mismatch"), "Zigbee network")
                .starts_with("The radio runs another Zigbee network now"),
        );
        let other = start_failure(
            &json!({"status": "failed", "error": {"code": "recovery_storage_unavailable", "message": "storage"}}),
            "Zigbee network on SMHUB radio 1 (TI CC2652P)",
        );
        assert_eq!(
            other,
            "The Zigbee network on SMHUB radio 1 (TI CC2652P) did not start. zeesm: storage"
        );
        assert_eq!(
            start_failure(&json!({"status": "failed"}), "Zigbee network"),
            "The Zigbee network did not start. zeesm: zeesm did not say why"
        );
    }

    #[test]
    fn only_a_stop_takes_the_network_out_of_those_that_start_with_the_module() {
        assert!(!Ask::Stop.autostart());
        assert!(Ask::Start.autostart());
        assert!(Ask::Restart.autostart());
    }
}
