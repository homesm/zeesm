//! A network's radio commands in flight. Commands for different devices overlap up to the
//! backend's limit, one device's commands run one at a time in queue order, and a command
//! without a device (network, group and scene work) runs alone. A device that does not answer
//! therefore holds only its own commands until their deadlines, not the whole network.
use super::protocol::Failure;
use crate::radio::{Command, Event, events::Sender, queue::Busy};
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::{future::Future, pin::Pin};
use uuid::Uuid;

/// A backend session that executes one radio command.
pub(crate) trait Execute: Sync {
    fn execute_command(
        &self,
        command: &Command,
    ) -> impl Future<Output = Result<serde_json::Value, Failure>> + Send;
}

type Task<'a> = Pin<Box<dyn Future<Output = anyhow::Result<Option<String>>> + Send + 'a>>;

/// The running commands; each yields the device it held once its outcome is reported.
#[derive(Default)]
pub(crate) struct Flight<'a>(FuturesUnordered<Task<'a>>);
impl<'a> Flight<'a> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Start `command`: admission by the gateway, then execution and its outcome event.
    pub(crate) fn start<S: Execute>(
        &mut self,
        busy: &mut Busy,
        session: &'a S,
        network: Uuid,
        events: &'a Sender,
        command: Command,
    ) {
        busy.start(&command);
        self.0
            .push(Box::pin(run(session, network, events, command)));
    }
    /// The next finished command's device. Pending while nothing runs.
    pub(crate) async fn finished(&mut self) -> anyhow::Result<Option<String>> {
        match self.0.next().await {
            Some(done) => done,
            None => std::future::pending().await,
        }
    }
    /// Let the running commands finish, so each still reports its outcome after the link
    /// failed (they fail fast then) or the queue closed.
    pub(crate) async fn drain(&mut self) {
        while self.0.next().await.is_some() {}
    }
}

async fn run<S: Execute>(
    session: &S,
    network: Uuid,
    events: &Sender,
    command: Command,
) -> anyhow::Result<Option<String>> {
    let device = command.ieee.clone();
    if tokio::time::Instant::now() >= command.deadline {
        events.send(Event::Expired { id: command.id }).await?;
        return Ok(device);
    }
    // A Touchlink procedure is registered before its operation is reported running, so a
    // cancellation reaches it while the session still waits for the air and readies the radio.
    let _cancellable = crate::touchlink::ACTIONS
        .contains(&command.request.action.as_str())
        .then(|| crate::touchlink::begin(command.id));
    let (permit, gate) = tokio::sync::oneshot::channel();
    events
        .send(Event::Started {
            id: command.id,
            permit,
        })
        .await?;
    if !gate.await.unwrap_or(false) {
        return Ok(device);
    }
    if tokio::time::Instant::now() >= command.deadline {
        events.send(Event::Expired { id: command.id }).await?;
        return Ok(device);
    }
    match session.execute_command(&command).await {
        Ok(result) => {
            events
                .send(Event::Completed {
                    network,
                    id: command.id,
                    reports: vec![],
                    result,
                })
                .await?
        }
        Err(error) => {
            // Counted evidence only: a full event queue leaves the failure uncounted, never
            // the command's outcome unreported.
            if let (Some(cause), Some(ieee)) = (error.cause, device.clone())
                && let Err(error) = events.try_send(Event::Undelivered {
                    network,
                    ieee,
                    cause,
                })
            {
                tracing::debug!(%error, "delivery failure left uncounted");
            }
            events
                .send(Event::Failed {
                    id: command.id,
                    uncertain: error.uncertain,
                    message: error.message,
                    code: error.code,
                })
                .await?
        }
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{OperationRequest, Target},
        radio::{events, queue::Queue},
    };
    use tokio::sync::Semaphore;
    /// Commands for device "slow" wait for a permit; the others finish at once.
    struct Fake(Semaphore);
    impl Execute for Fake {
        fn execute_command(
            &self,
            command: &Command,
        ) -> impl Future<Output = Result<serde_json::Value, Failure>> + Send {
            let slow = command.ieee.as_deref() == Some("slow");
            async move {
                if slow {
                    self.0.acquire().await.unwrap().forget();
                }
                Ok(serde_json::json!({}))
            }
        }
    }
    fn command(id: u128, ieee: &str) -> Command {
        Command {
            _reservation: None,
            id: Uuid::from_u128(id),
            ieee: Some(ieee.into()),
            endpoint: Some(1),
            address: None,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
            request: OperationRequest {
                request_id: Uuid::from_u128(id),
                admit_before: String::new(),
                target: Target {
                    kind: "component".into(),
                    id: id.to_string(),
                },
                action: "device.read".into(),
                arguments: serde_json::json!({}),
                timeout_ms: 10000,
                expected_revision: None,
                confirm_within_ms: None,
            },
        }
    }
    #[tokio::test]
    async fn a_device_that_does_not_answer_holds_only_its_own_commands() {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        for (id, ieee) in [(1, "slow"), (2, "fast"), (3, "slow"), (4, "other")] {
            tx.send(command(id, ieee)).await.unwrap();
        }
        drop(tx);
        let mut queue = Queue::new(rx);
        let (hub, mut received) = events::channel();
        let sender = hub.network();
        let fake = Fake(Semaphore::new(0));
        let network = Uuid::nil();
        let gateway = async {
            let mut completed = vec![];
            while let Some(queued) = received.recv().await {
                match queued.event {
                    Event::Started { permit, .. } => {
                        let _ = permit.send(true);
                    }
                    Event::Completed { id, .. } => {
                        completed.push(id.as_u128());
                        // The slow device answers only after both others finished.
                        if completed.len() == 2 {
                            fake.0.add_permits(2);
                        }
                        if completed.len() == 4 {
                            return completed;
                        }
                    }
                    _ => {}
                }
            }
            completed
        };
        let radio = async {
            let mut busy = Busy::new(8);
            let mut flight = Flight::default();
            loop {
                tokio::select! {
                    done=flight.finished(),if !flight.is_empty()=>busy.finish(done.unwrap()),
                    command=queue.next_ready(&busy),if busy.open()=>match command {
                        Some(command)=>flight.start(&mut busy,&fake,network,&sender,command),
                        None=>break,
                    }
                }
            }
            flight.drain().await;
        };
        let (completed, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(gateway, radio)
        })
        .await
        .expect("the slow device held the other devices' commands");
        let mut first = completed[..2].to_vec();
        first.sort();
        assert_eq!(first, [2, 4]);
        // The slow device's commands keep their order.
        assert_eq!(completed[2..], [1, 3]);
    }
    /// Reports whether its command was asked to stop.
    struct Cancellable;
    impl Execute for Cancellable {
        fn execute_command(
            &self,
            command: &Command,
        ) -> impl Future<Output = Result<serde_json::Value, Failure>> + Send {
            let cancelled = crate::touchlink::cancelled(command.id);
            async move { Ok(serde_json::json!({ "cancelled": cancelled })) }
        }
    }
    #[tokio::test]
    async fn a_touchlink_command_can_be_cancelled_as_soon_as_its_operation_runs() {
        let mut scan = command(7, "unused");
        scan.ieee = None;
        scan.request.action = crate::touchlink::SCAN.into();
        let id = scan.id;
        let (hub, mut received) = events::channel();
        let sender = hub.network();
        let gateway = async {
            while let Some(queued) = received.recv().await {
                match queued.event {
                    Event::Started { permit, .. } => {
                        // A cancellation that arrives as the operation starts running.
                        assert!(crate::touchlink::cancel(id));
                        let _ = permit.send(true);
                    }
                    Event::Completed { result, .. } => return result,
                    _ => {}
                }
            }
            panic!("the command reported no outcome");
        };
        let (result, device) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(gateway, run(&Cancellable, Uuid::nil(), &sender, scan))
        })
        .await
        .expect("the command did not finish");
        assert_eq!(result, serde_json::json!({ "cancelled": true }));
        assert_eq!(device.unwrap(), None);
        // The finished command no longer accepts a cancellation.
        assert!(!crate::touchlink::cancel(id));
        assert!(!crate::touchlink::registered(id));
    }
}
