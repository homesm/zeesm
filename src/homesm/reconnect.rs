//! The reconnect conversation (`docs/homesm-module.md`, "Reconnecting a device"): HomeSM starts
//! it for one device that does not answer, with `setup.start`'s `device`. The module opens the
//! device's network for joining once, for Zigbee's longest permit to join, says how to make
//! the device join again, and waits for the same device (by its IEEE address) or another one
//! to join; when the time runs out it asks, and opens again only when the person chooses it.

use super::setup::{Conversation, choice, chosen, working};
use super::{Back, Internal};
use homesm_modkit::Reply;
use homesm_protocol::{RpcError, SetupStep, Step};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;

pub const RECONNECT_FLOW: &str = "reconnect";
/// How long the network opens: Zigbee's longest permit to join.
const SECONDS: u64 = crate::model::MAX_PAIRING_SECONDS;
/// How long the network stays open is told again at most this often.
const TELL_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// What makes a device join its network again, for one without reset steps in zeesm's
/// device catalogue: a mains device starts again at the wall, a battery device without its
/// battery.
fn what_to_do(mains: bool) -> &'static str {
    if mains {
        "Switch it off at the wall and on again"
    } else {
        "Take its battery out and put it back"
    }
}

/// "4 minutes", "1 minute": the time left to the nearest minute, at least one.
fn minutes(left: std::time::Duration) -> String {
    let n = left.as_secs().saturating_add(30).div_euclid(60).max(1);
    format!("{n} {}", if n == 1 { "minute" } else { "minutes" })
}

impl Conversation {
    pub(super) async fn reconnect(mut self, reply: Reply<SetupStep>) {
        let Some(device) = self.device.clone() else {
            let _ = reply.send(Ok(self.step(Step::error(
                "No device was named",
                Some(
                    "HomeSM starts this conversation from the page of the device to reconnect."
                        .into(),
                ),
            ))));
            return;
        };
        let found = match self
            .ctx
            .ask(|reply| Internal::Reconnecting {
                device: device.clone(),
                reply,
            })
            .await
        {
            Some(Ok(found)) => found,
            Some(Err(error)) => {
                let _ = reply.send(Err(error));
                return;
            }
            None => return,
        };
        let name = format!("“{}”", found.model);
        if found.online {
            let _ = reply.send(Ok(self.step(
                Step::done(
                    format!("{name} answers"),
                    Some("It is connected to its Zigbee network; nothing needed doing.".into()),
                )
                .device(device),
            )));
            return;
        }
        if !found.running {
            let _ = reply.send(Ok(self.step(Step::error(
                "The Zigbee network is not running",
                Some("The device can join it again once it runs.".into()),
            ))));
            return;
        }
        if found.pairing {
            let _ = reply.send(Err(RpcError::new(
                homesm_protocol::code::BUSY,
                "a pairing window is open on the device's network: try again once it closed",
            )));
            return;
        }
        let what = what_to_do(found.mains);
        let mut reply = reply;
        loop {
            // The module watches before the network opens, so that a device that is quick to
            // join is not missed.
            let (tx, mut back) = oneshot::channel();
            if self
                .ctx
                .module
                .send(Internal::Comeback {
                    resource: found.resource,
                    network: found.network,
                    reply: tx,
                })
                .await
                .is_err()
            {
                return;
            }
            let until = match self
                .ctx
                .run(
                    found.network,
                    "network.permit_join",
                    json!({"seconds": SECONDS}),
                    20_000,
                )
                .await
            {
                Ok(record) => opened_until(&record),
                Err(message) => {
                    let _ = reply.send(Ok(self.step(Step::error(
                        "The network could not be opened",
                        Some(message),
                    ))));
                    return;
                }
            };
            let title = format!("Waiting for {name}");
            let waiting = |left: std::time::Duration| {
                working(
                    &title,
                    &format!(
                        "{what}. The Zigbee network stays open for it for {}.",
                        minutes(left)
                    ),
                )
            };
            let mut current = waiting(until.saturating_duration_since(Instant::now()));
            let _ = reply.send(Ok(self.step(current.clone())));
            let mut tell = Instant::now() + TELL_EVERY;
            loop {
                tokio::select! {
                    joined = &mut back => {
                        let Ok(joined) = joined else {
                            return;
                        };
                        self.close_joining(found.network).await;
                        self.later(match joined {
                            Back::Same => Step::done(
                                format!("{name} is back"),
                                Some("It joined its Zigbee network again, with its groups and bindings.".into()),
                            )
                            .device(device),
                            Back::New(new) => Step::done(
                                "Another device joined",
                                Some(format!("A device that is not {name} joined the Zigbee network and was added.")),
                            )
                            .device(new),
                        });
                        return;
                    }
                    () = tokio::time::sleep_until(until) => break,
                    () = tokio::time::sleep_until(tell), if tell < until => {
                        tell += TELL_EVERY;
                        current = waiting(until.saturating_duration_since(Instant::now()));
                        self.later(current.clone());
                    }
                    input = self.inputs.recv() => {
                        let Some((input, answer)) = input else {
                            return;
                        };
                        if input.get("cancel").and_then(Value::as_bool) == Some(true)
                            || chosen(&input).as_deref() == Some("stop")
                        {
                            self.close_joining(found.network).await;
                            let _ = answer.send(Ok(self.step(Step::done("Stopped", None))));
                            return;
                        }
                        let _ = answer.send(Ok(self.step(current.clone())));
                    }
                }
            }
            // The permit to join ended by itself.
            let Some((input, next)) = self
                .ask_later(Step::choice(
                    format!("{name} did not come back"),
                    Some(format!(
                        "The Zigbee network was open for it for {}. Check that it has power and is close enough to a Zigbee device on mains power.",
                        minutes(std::time::Duration::from_secs(SECONDS))
                    )),
                    vec![
                        choice("again", "Open again", Some("The network opens for it once more.")),
                        choice("stop", "Stop", None),
                    ],
                ))
                .await
            else {
                return;
            };
            if chosen(&input).as_deref() == Some("again") {
                reply = next;
                continue;
            }
            let _ = next.send(Ok(self.step(Step::done("Stopped", None))));
            return;
        }
    }

    /// Sends `step` as `setup.updated` and waits for the answer to it.
    async fn ask_later(&mut self, step: Step) -> Option<super::setup::Input> {
        self.later(step);
        self.next().await
    }

    /// Closes the network for joining. One that stays open closes at its time.
    async fn close_joining(&self, network: uuid::Uuid) {
        if let Err(message) = self
            .ctx
            .run(
                network,
                "network.permit_join",
                json!({"seconds": 0}),
                20_000,
            )
            .await
        {
            tracing::warn!(%message, "the network was not closed for joining; it closes at its time");
        }
    }
}

/// When the permit to join zeesm opened ends, from its operation's record.
fn opened_until(record: &Value) -> Instant {
    let opened = std::time::Duration::from_secs(SECONDS);
    record["result"]["permit_join_until"]
        .as_str()
        .and_then(homesm_base::time::parse_rfc3339)
        .map(|at| {
            let left = at - homesm_base::time::now_ms();
            Instant::now()
                + std::time::Duration::from_millis(u64::try_from(left).unwrap_or(0)).min(opened)
        })
        .unwrap_or_else(|| Instant::now() + opened)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steps_say_what_to_do_and_how_long_the_network_stays_open() {
        assert_eq!(what_to_do(true), "Switch it off at the wall and on again");
        assert_eq!(what_to_do(false), "Take its battery out and put it back");
        assert_eq!(minutes(std::time::Duration::from_secs(254)), "4 minutes");
        assert_eq!(minutes(std::time::Duration::from_secs(90)), "2 minutes");
        assert_eq!(minutes(std::time::Duration::from_secs(89)), "1 minute");
        assert_eq!(minutes(std::time::Duration::from_secs(0)), "1 minute");
    }

    #[test]
    fn the_permit_to_join_ends_when_zeesm_says_and_never_later_than_it_opened() {
        let soon = homesm_base::time::now_ms() + 100_000;
        let record = json!({"result":{"permit_join_until":
            chrono::DateTime::from_timestamp_millis(soon).unwrap().to_rfc3339()}});
        let left = opened_until(&record).saturating_duration_since(Instant::now());
        assert!(
            left <= std::time::Duration::from_secs(100)
                && left > std::time::Duration::from_secs(95),
            "{left:?}"
        );
        let left = opened_until(&json!({})).saturating_duration_since(Instant::now());
        assert!(left > std::time::Duration::from_secs(250), "{left:?}");
    }
}
