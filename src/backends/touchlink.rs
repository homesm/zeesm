//! The Touchlink procedure shared by the radio drivers that carry Inter-PAN frames. A driver
//! supplies the channel moves, one Inter-PAN transmission and the Touchlink frames it
//! receives; this module runs scan, identify, reset and the Hue reset, and always returns the
//! radio to the network's channel, after a failure or cancellation too. The session pauses its
//! own network traffic for the whole procedure before calling it.
use super::protocol::Failure;
use crate::{
    radio::{Command, Event},
    touchlink::{self, Destination, Heard, Request, Target},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, future::Future, sync::Arc};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
use uuid::Uuid;

pub(crate) trait InterPan: Sync {
    type Frame: Send + Sync + 'static;
    fn subscribe(&self) -> broadcast::Receiver<Arc<Self::Frame>>;
    fn health(&self) -> watch::Receiver<bool>;
    /// The Touchlink frame `frame` carries, if any.
    fn heard(&self, frame: &Self::Frame) -> Option<Heard>;
    /// The channel the network runs on, read from the radio.
    fn network_channel(&self, expires: Instant)
    -> impl Future<Output = Result<u8, Failure>> + Send;
    /// Ready the radio for Inter-PAN traffic while it is still on the network's channel.
    /// Firmware without Inter-PAN support fails with [`touchlink::UNAVAILABLE`].
    fn prepare(&self, expires: Instant) -> impl Future<Output = Result<(), Failure>> + Send;
    fn tune(
        &self,
        channel: u8,
        expires: Instant,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
    /// Return to the network's channel `channel` and its normal operation.
    fn restore(
        &self,
        channel: u8,
        expires: Instant,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
    /// Transmit one Inter-PAN Touchlink frame on the current channel.
    fn send(
        &self,
        destination: Destination,
        zcl: Vec<u8>,
        expires: Instant,
    ) -> impl Future<Output = Result<(), Failure>> + Send;
}

fn coded(code: &'static str, message: impl std::fmt::Display) -> Failure {
    Failure::rejected(message).with_code(code)
}

struct Procedure<'a, R: InterPan> {
    radio: &'a R,
    command: &'a Command,
    network: Uuid,
    events: &'a crate::radio::events::Sender,
    sequence: u8,
    /// Answers beyond the result bound, reported as `truncated`.
    dropped: usize,
}

/// Run one Touchlink operation through `radio`. The radio dispatcher has registered it
/// ([`touchlink::begin`]) before its operation was reported running.
pub(crate) async fn execute<R: InterPan>(
    radio: &R,
    command: &Command,
    network: Uuid,
    events: &crate::radio::events::Sender,
) -> Result<Value, Failure> {
    let request = touchlink::parse(&command.request.action, &command.request.arguments)
        .map_err(Failure::rejected)?;
    if !touchlink::registered(command.id) {
        return Err(Failure::rejected(
            "Touchlink procedure is not registered for cancellation",
        ));
    }
    let home = radio.network_channel(command.deadline).await?;
    radio.prepare(command.deadline).await?;
    let mut procedure = Procedure {
        radio,
        command,
        network,
        events,
        sequence: rand::random(),
        dropped: 0,
    };
    let outcome = procedure.run(&request).await;
    // The deadline may have passed; returning to the network's channel has its own bound.
    let mut restored = Err(Failure::unknown("not attempted"));
    for _ in 0..touchlink::RESTORE_ATTEMPTS {
        restored = radio
            .restore(home, Instant::now() + touchlink::RESTORE_TIMEOUT)
            .await;
        if restored.is_ok() {
            break;
        }
    }
    if let Err(error) = restored {
        tracing::error!(network=%network, %error, "Touchlink could not return the coordinator to its channel");
        return Err(Failure::unknown(format!(
            "The coordinator may still be on a Touchlink channel instead of channel {home}; restart the network ({error})"
        ))
        .with_code(touchlink::NOT_RESTORED));
    }
    let mut result = outcome?;
    result["network_channel"] = json!(home);
    result["channel_restored"] = json!(true);
    Ok(result)
}

impl<R: InterPan> Procedure<'_, R> {
    fn next(&mut self) -> u8 {
        self.sequence = self.sequence.wrapping_add(1);
        self.sequence
    }
    fn check(&self) -> Result<(), Failure> {
        if touchlink::cancelled(self.command.id) {
            return Err(coded(
                touchlink::CANCELLED,
                "Touchlink was cancelled; the coordinator is back on its channel",
            ));
        }
        Ok(())
    }
    /// Whether one more step of `length` still fits before the operation deadline.
    fn fits(&self, length: std::time::Duration) -> bool {
        Instant::now() + length + std::time::Duration::from_millis(200) < self.command.deadline
    }
    async fn run(&mut self, request: &Request) -> Result<Value, Failure> {
        match request {
            Request::Scan => self.scan().await,
            Request::Identify { target, duration } => {
                self.tune(target.channel).await?;
                let transaction = self.find(target).await?;
                let sequence = self.next();
                self.radio
                    .send(
                        Destination::Ieee(target.ieee),
                        touchlink::identify_request(sequence, transaction, *duration),
                        self.command.deadline,
                    )
                    .await?;
                Ok(
                    json!({"ieee":format!("0x{:016x}",target.ieee),"channel":target.channel,"duration":duration,"responded":true}),
                )
            }
            Request::Reset {
                target: Some(target),
            } => {
                self.tune(target.channel).await?;
                let transaction = self.find(target).await?;
                self.reset(target, transaction).await
            }
            Request::Reset { target: None } => {
                for channel in touchlink::CHANNELS {
                    self.check()?;
                    if !self.fits(touchlink::LISTEN) {
                        break;
                    }
                    self.tune(channel).await?;
                    let transaction = rand::random();
                    let heard = self.listen(transaction, None).await?;
                    if let Some((heard, _)) = heard.into_iter().next() {
                        let target = Target {
                            ieee: heard.source,
                            channel,
                        };
                        return self.reset(&target, transaction).await;
                    }
                }
                Err(coded(
                    touchlink::NOT_FOUND,
                    "No Touchlink device answered on any channel; bring the device close to the coordinator and try again",
                ))
            }
            Request::HueReset {
                serials,
                extended_pan_id,
            } => self.hue_reset(serials, *extended_pan_id).await,
        }
    }
    async fn tune(&self, channel: u8) -> Result<(), Failure> {
        self.radio.tune(channel, self.command.deadline).await
    }
    /// Broadcast a scan request with `transaction` and collect the answers heard within the
    /// listen window, at most [`touchlink::MAX_RESULTS`] senders, or only `only`.
    async fn listen(
        &mut self,
        transaction: u32,
        only: Option<u64>,
    ) -> Result<Vec<(Heard, touchlink::ScanResponse)>, Failure> {
        let mut frames = self.radio.subscribe();
        let mut health = self.radio.health();
        let sequence = self.next();
        self.radio
            .send(
                Destination::Broadcast,
                touchlink::scan_request(sequence, transaction),
                self.command.deadline,
            )
            .await?;
        let until = (Instant::now() + touchlink::LISTEN).min(self.command.deadline);
        let mut heard: Vec<(Heard, touchlink::ScanResponse)> = vec![];
        loop {
            if !*health.borrow() {
                return Err(Failure::rejected("radio link closed during Touchlink"));
            }
            tokio::select! {
                _ = tokio::time::sleep_until(until) => return Ok(heard),
                frame = frames.recv() => match frame {
                    Ok(frame) => {
                        let Some(h) = self.radio.heard(&frame) else { continue };
                        let Some(response) = touchlink::scan_response(&h.zcl) else { continue };
                        if response.transaction != transaction
                            || only.is_some_and(|ieee| ieee != h.source)
                            || heard.iter().any(|(seen, _)| seen.source == h.source)
                        {
                            continue;
                        }
                        if heard.len() < touchlink::MAX_RESULTS {
                            heard.push((h, response));
                        } else {
                            self.dropped += 1;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(Failure::rejected("radio frames ended during Touchlink"));
                    }
                },
                changed = health.changed() => if changed.is_err() || !*health.borrow() {
                    return Err(Failure::rejected("radio link closed during Touchlink"));
                },
            }
        }
    }
    /// The transaction the target answered on its channel; identify and reset must reuse it.
    async fn find(&mut self, target: &Target) -> Result<u32, Failure> {
        self.check()?;
        let transaction = rand::random();
        if self
            .listen(transaction, Some(target.ieee))
            .await?
            .is_empty()
        {
            return Err(coded(
                touchlink::NOT_FOUND,
                format!(
                    "0x{:016x} did not answer a Touchlink scan on channel {}; nothing was sent to it",
                    target.ieee, target.channel
                ),
            ));
        }
        Ok(transaction)
    }
    async fn scan(&mut self) -> Result<Value, Failure> {
        let mut found: BTreeMap<u64, Value> = BTreeMap::new();
        let mut truncated = 0usize;
        let mut scanned = vec![];
        for channel in touchlink::CHANNELS {
            self.check()?;
            if !self.fits(touchlink::LISTEN) {
                break;
            }
            self.tune(channel).await?;
            for (heard, response) in self.listen(rand::random(), None).await? {
                if found.contains_key(&heard.source) {
                    continue;
                }
                if found.len() >= touchlink::MAX_RESULTS {
                    truncated += 1;
                    continue;
                }
                found.insert(heard.source, response.describe(&heard, channel));
            }
            scanned.push(channel);
        }
        let mut devices: Vec<Value> = found.into_values().collect();
        devices.sort_by_key(|d| std::cmp::Reverse(d["rssi_dbm"].as_i64().unwrap_or(i64::MIN)));
        Ok(
            json!({"scanned_at":crate::model::now(),"complete":scanned.len()==touchlink::CHANNELS.len(),
            "channels_scanned":scanned,"devices":devices,"truncated":truncated+self.dropped}),
        )
    }
    async fn reset(&mut self, target: &Target, transaction: u32) -> Result<Value, Failure> {
        self.check()?;
        let sequence = self.next();
        self.radio
            .send(
                Destination::Ieee(target.ieee),
                touchlink::reset_request(sequence, transaction),
                self.command.deadline,
            )
            .await?;
        self.events
            .send(Event::Transmitted {
                id: self.command.id,
                network: self.network,
            })
            .await
            .map_err(Failure::unknown)?;
        // A device that reset itself answers a new scan as factory new; silence proves nothing.
        let mut factory_new = Value::Null;
        if self.fits(touchlink::VERIFY_DELAY + touchlink::LISTEN) {
            tokio::time::sleep(touchlink::VERIFY_DELAY).await;
            if let Some((_, response)) = self
                .listen(rand::random(), Some(target.ieee))
                .await?
                .into_iter()
                .next()
            {
                factory_new = json!(response.factory_new());
            }
        }
        Ok(
            json!({"ieee":format!("0x{:016x}",target.ieee),"channel":target.channel,"transmitted":true,"factory_new":factory_new}),
        )
    }
    async fn hue_reset(&mut self, serials: &[u32], extended_pan_id: u64) -> Result<Value, Failure> {
        let frame = touchlink::hue_reset_request(extended_pan_id, serials);
        let mut sent = vec![];
        let mut failed = vec![];
        for (index, channel) in touchlink::CHANNELS.into_iter().enumerate() {
            self.check()?;
            if !self.fits(std::time::Duration::ZERO) {
                break;
            }
            let attempt = async {
                self.tune(channel).await?;
                self.radio
                    .send(Destination::Broadcast, frame.clone(), self.command.deadline)
                    .await
            };
            match attempt.await {
                Ok(()) => {
                    if sent.is_empty() {
                        self.events
                            .send(Event::Transmitted {
                                id: self.command.id,
                                network: self.network,
                            })
                            .await
                            .map_err(Failure::unknown)?;
                    }
                    sent.push(channel);
                }
                Err(error) => {
                    tracing::debug!(channel, %error, "Hue reset broadcast not sent");
                    failed.push(channel);
                }
            }
            if index + 1 < touchlink::CHANNELS.len() && self.fits(touchlink::HUE_INTERVAL) {
                tokio::time::sleep(touchlink::HUE_INTERVAL).await;
            }
        }
        if sent.is_empty() {
            return Err(Failure::rejected(
                "The coordinator sent the Hue reset on no channel",
            ));
        }
        let serials: Vec<String> = serials.iter().map(|s| format!("{s:06x}")).collect();
        Ok(
            json!({"serial_numbers":serials,"extended_pan_id":format!("0x{extended_pan_id:016x}"),
            "channels_sent":sent,"channels_failed":failed}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OperationRequest, Target as OperationTarget};
    use std::sync::Mutex;
    /// A radio with Touchlink lights on given channels: a scan request heard on a light's
    /// channel queues its scan response. It records every channel move and transmission.
    struct Fake {
        log: Mutex<Vec<String>>,
        frames: broadcast::Sender<Arc<Heard>>,
        health: (watch::Sender<bool>, watch::Receiver<bool>),
        lights: Vec<(u64, u8)>,
        channel: Mutex<u8>,
        refuse_on: Option<u8>,
        cancel_on: Option<(Uuid, u8)>,
    }
    impl Fake {
        fn new(lights: Vec<(u64, u8)>) -> Self {
            Self {
                log: Mutex::new(vec![]),
                frames: broadcast::channel(256).0,
                health: watch::channel(true),
                lights,
                channel: Mutex::new(15),
                refuse_on: None,
                cancel_on: None,
            }
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }
    fn response(sequence: u8, transaction: u32) -> Vec<u8> {
        let mut z = vec![0x19, sequence, 0x01];
        z.extend(transaction.to_le_bytes());
        z.extend([0, 0x05, 0x02]);
        z.extend([0; 2 + 4 + 8 + 2 + 2 + 2]);
        z.extend([0, 0]);
        z
    }
    impl InterPan for Fake {
        type Frame = Heard;
        fn subscribe(&self) -> broadcast::Receiver<Arc<Heard>> {
            self.frames.subscribe()
        }
        fn health(&self) -> watch::Receiver<bool> {
            self.health.1.clone()
        }
        fn heard(&self, frame: &Heard) -> Option<Heard> {
            Some(frame.clone())
        }
        async fn network_channel(&self, _: Instant) -> Result<u8, Failure> {
            Ok(15)
        }
        async fn prepare(&self, _: Instant) -> Result<(), Failure> {
            Ok(())
        }
        async fn tune(&self, channel: u8, _: Instant) -> Result<(), Failure> {
            self.log.lock().unwrap().push(format!("tune {channel}"));
            if let Some((id, after)) = self.cancel_on
                && after == channel
            {
                assert!(touchlink::cancel(id));
            }
            if self.refuse_on == Some(channel) {
                return Err(Failure::rejected("refused"));
            }
            *self.channel.lock().unwrap() = channel;
            Ok(())
        }
        async fn restore(&self, channel: u8, _: Instant) -> Result<(), Failure> {
            self.log.lock().unwrap().push(format!("restore {channel}"));
            *self.channel.lock().unwrap() = channel;
            Ok(())
        }
        async fn send(
            &self,
            destination: Destination,
            zcl: Vec<u8>,
            _: Instant,
        ) -> Result<(), Failure> {
            let channel = *self.channel.lock().unwrap();
            self.log
                .lock()
                .unwrap()
                .push(format!("send {destination:?} {:#04x}", zcl[2]));
            if zcl[2] == 0 {
                let transaction = u32::from_le_bytes(zcl[3..7].try_into().unwrap());
                for (ieee, _) in self.lights.iter().filter(|(_, c)| *c == channel) {
                    self.frames
                        .send(Arc::new(Heard {
                            source: *ieee,
                            zcl: response(zcl[1], transaction),
                            rssi: Some(-50),
                            lqi: Some(200),
                        }))
                        .unwrap();
                }
            }
            Ok(())
        }
    }
    fn command(action: &str, arguments: Value) -> Command {
        let id = Uuid::new_v4();
        Command {
            _reservation: None,
            id,
            ieee: None,
            endpoint: None,
            address: None,
            deadline: Instant::now() + std::time::Duration::from_secs(30),
            request: OperationRequest {
                request_id: id,
                admit_before: String::new(),
                target: OperationTarget {
                    kind: "network".into(),
                    id: Uuid::nil().to_string(),
                },
                action: action.into(),
                arguments,
                timeout_ms: 30000,
                expected_revision: None,
                confirm_within_ms: None,
            },
        }
    }
    /// Runs `command` registered for cancellation, as the radio dispatcher does.
    async fn run(radio: &Fake, command: &Command) -> Result<Value, Failure> {
        let (hub, _received) = crate::radio::events::channel();
        let _registered = touchlink::begin(command.id);
        execute(radio, command, Uuid::nil(), &hub.network()).await
    }
    #[tokio::test]
    async fn a_scan_visits_every_channel_in_order_bounds_its_results_and_returns() {
        let mut lights: Vec<(u64, u8)> = (1..=touchlink::MAX_RESULTS as u64 + 3)
            .map(|i| (0x0017_8801_0000_0000 + i, 20))
            .collect();
        lights.push((0x0017_8801_00ab_cdef, 25));
        let radio = Fake::new(lights);
        let result = run(&radio, &command(touchlink::SCAN, json!({})))
            .await
            .unwrap();
        let tunes: Vec<String> = radio
            .log()
            .into_iter()
            .filter(|l| l.starts_with("tune"))
            .collect();
        let expected: Vec<String> = touchlink::CHANNELS
            .iter()
            .map(|c| format!("tune {c}"))
            .collect();
        assert_eq!(tunes, expected);
        assert_eq!(radio.log().last().unwrap(), "restore 15");
        assert_eq!(result["complete"], true);
        assert_eq!(result["channel_restored"], true);
        assert_eq!(result["network_channel"], 15);
        let devices = result["devices"].as_array().unwrap();
        // 35 lights answer on channel 20 and one on 25: 32 are kept, 4 counted as dropped.
        assert_eq!(devices.len(), touchlink::MAX_RESULTS);
        assert_eq!(result["truncated"], 4);
        assert!(devices.iter().all(|d| d["factory_new"] == false));
    }
    #[tokio::test]
    async fn a_failure_or_cancellation_still_returns_the_radio_to_its_channel() {
        let mut radio = Fake::new(vec![]);
        radio.refuse_on = Some(20);
        let error = run(&radio, &command(touchlink::SCAN, json!({})))
            .await
            .unwrap_err();
        assert_eq!(error.message, "refused");
        assert_eq!(
            radio.log().iter().filter(|l| l.starts_with("tune")).count(),
            3
        );
        assert_eq!(radio.log().last().unwrap(), "restore 15");

        let mut radio = Fake::new(vec![]);
        let cancelled = command(touchlink::SCAN, json!({}));
        radio.cancel_on = Some((cancelled.id, 15));
        let error = run(&radio, &cancelled).await.unwrap_err();
        assert_eq!(error.code, Some(touchlink::CANCELLED));
        assert!(!error.uncertain);
        // Cancelled during the second channel's move: the third is never visited.
        assert!(!radio.log().contains(&"tune 20".to_owned()));
        assert_eq!(radio.log().last().unwrap(), "restore 15");
        // The finished procedure no longer accepts a cancellation.
        assert!(!touchlink::cancel(cancelled.id));
    }
    #[tokio::test]
    async fn identify_and_reset_reach_only_a_target_that_answered_on_its_channel() {
        let radio = Fake::new(vec![(0x0017_8801_00ab_cdef, 20)]);
        let absent = run(
            &radio,
            &command(
                touchlink::RESET,
                json!({"ieee":"0x0017880100abcdef","channel":25}),
            ),
        )
        .await
        .unwrap_err();
        assert_eq!(absent.code, Some(touchlink::NOT_FOUND));
        assert!(!radio.log().iter().any(|l| l.ends_with("0x07")));
        assert_eq!(radio.log().last().unwrap(), "restore 15");

        let radio = Fake::new(vec![(0x0017_8801_00ab_cdef, 20)]);
        let done = run(
            &radio,
            &command(
                touchlink::IDENTIFY,
                json!({"ieee":"0x0017880100abcdef","channel":20,"duration":5}),
            ),
        )
        .await
        .unwrap();
        assert_eq!(done["responded"], true);
        assert_eq!(done["duration"], 5);
        assert!(
            radio
                .log()
                .contains(&"send Ieee(6623462351949295) 0x06".to_owned())
        );

        let radio = Fake::new(vec![(0x0017_8801_00ab_cdef, 20)]);
        let done = run(&radio, &command(touchlink::RESET, json!({})))
            .await
            .unwrap();
        // The first answer, on the third channel visited, is reset; the light still answers
        // the follow-up scan as not factory new, which the result reports.
        assert_eq!(done["ieee"], "0x0017880100abcdef");
        assert_eq!(done["channel"], 20);
        assert_eq!(done["transmitted"], true);
        assert_eq!(done["factory_new"], false);
        assert!(
            radio
                .log()
                .contains(&"send Ieee(6623462351949295) 0x07".to_owned())
        );
        assert_eq!(radio.log().last().unwrap(), "restore 15");
    }
}
