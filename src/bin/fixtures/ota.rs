//! Independent OTA Upgrade client fixture: queries after Image Notify, pulls blocks (or, in
//! page mode, 256-byte Image Pages) at its own offsets, honours WAIT_FOR_DATA and ABORT, ends
//! the upgrade and reboots with the new file version. No production encoder or parser is used.
//!
//! Its radio link can behave like a sleepy device's: it hears its parent only when it polls
//! (a reply waits there until then), requests and their replies are lost with a seeded
//! probability, blocks of the rest of an Image Page are lost with their own, the device sleeps
//! once it has half the image, and from a given offset on it hears nothing at all. Each request
//! is tried a bounded number of times before the device abandons the download. What the device
//! saw is written to a trace file.
use anyhow::{Result, bail, ensure};
use serde::Serialize;
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc, mpsc::error::TryRecvError};
use tokio::time::{Duration, Instant};
use zeesm::device_events::ClusterCommand;

pub struct Client {
    pub ieee: String,
    pub manufacturer: u16,
    pub image_type: u16,
    /// Shared with the fixture state so a later session observes the applied version.
    pub version: Arc<Mutex<u32>>,
    pub mode: String,
    pub received: Option<std::path::PathBuf>,
    pub radio: Radio,
}
/// How the device's radio link behaves.
#[derive(Clone)]
pub struct Radio {
    /// Percent of requests, and of the replies to them, lost on the way.
    pub loss_percent: u8,
    /// Percent of the blocks following an Image Page's first block that are lost.
    pub page_loss_percent: u8,
    pub seed: u64,
    /// A sleepy device polls its parent this often; 0 is a device that always listens.
    pub poll_ms: u64,
    /// Once the device has half the image it sleeps this long, once; 0 never.
    pub sleep_ms: u64,
    /// From this offset on the device hears nothing; its requests still arrive.
    pub deaf_after: Option<u32>,
    /// Tries per request, and how long each waits for its reply.
    pub attempts: u32,
    pub timeout_ms: u64,
    pub trace: Option<std::path::PathBuf>,
}
pub type Responses = mpsc::Receiver<(u8, u8, Vec<u8>)>;
/// Bytes the client asks for per Image Page Request in page mode.
const PAGE: u16 = 256;

/// What the device sent and heard.
#[derive(Default, Serialize)]
struct Trace {
    /// Requests sent, the lost ones included, and the tries after the first.
    requests: u32,
    lost_requests: u32,
    retries: u32,
    /// Replies lost on their way (and every reply once the device is deaf).
    lost_replies: u32,
    /// Replies to an earlier try, heard after it was given up.
    late_replies: u32,
    /// Image Block Requests that reached the gateway, and the distinct offsets among them.
    block_requests_delivered: u32,
    block_offsets: u32,
    /// Image Page Requests that reached the gateway, those answered with data, and those
    /// sent again because a page did not arrive whole.
    page_requests_delivered: u32,
    pages_answered: u32,
    page_rerequests: u32,
    lost_page_blocks: u32,
    /// Page blocks heard after a missing one, which the device drops.
    discarded_page_blocks: u32,
    waits_received: u32,
    slept_at: Option<u32>,
    slept_ms: u64,
    gave_up_at: Option<u32>,
    completed: bool,
}

fn le16(p: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([p[i], p[i + 1]])
}
fn le32(p: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(p[i..i + 4].try_into().unwrap())
}
/// The device's side of the link: the next sequence number, the loss decisions and the trace.
struct Link<'a> {
    client: &'a Client,
    responses: Responses,
    sequence: u8,
    random: u64,
    last_block: Option<u32>,
    trace: Trace,
}
impl Link<'_> {
    /// Whether the next frame is lost, at `percent` (xorshift64*, seeded).
    fn lose(&mut self, percent: u8) -> bool {
        if percent == 0 {
            return false;
        }
        self.random ^= self.random >> 12;
        self.random ^= self.random << 25;
        self.random ^= self.random >> 27;
        (self.random.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) % 100 < u64::from(percent)
    }
    fn deaf(&self, offset: u32) -> bool {
        self.client.radio.deaf_after.is_some_and(|at| offset >= at)
    }
    /// The next frame the device hears before `deadline`: at once when it always listens,
    /// otherwise when it next polls its parent.
    async fn hear(&mut self, deadline: Instant) -> Result<Option<(u8, u8, Vec<u8>)>> {
        let poll = self.client.radio.poll_ms;
        if poll == 0 {
            return match tokio::time::timeout_at(deadline, self.responses.recv()).await {
                Ok(Some(frame)) => Ok(Some(frame)),
                Ok(None) => bail!("session closed"),
                Err(_) => Ok(None),
            };
        }
        loop {
            match self.responses.try_recv() {
                Ok(frame) => return Ok(Some(frame)),
                Err(TryRecvError::Disconnected) => bail!("session closed"),
                Err(TryRecvError::Empty) => {}
            }
            let next = Instant::now() + Duration::from_millis(poll);
            if next > deadline {
                tokio::time::sleep_until(deadline).await;
                return Ok(None);
            }
            tokio::time::sleep_until(next).await;
        }
    }
    /// Send one request and await the reply with its sequence, trying a bounded number of
    /// times; `None` when no try was answered. `offset` is how much of the image the device
    /// holds.
    async fn request<F, Fut>(
        &mut self,
        send: &F,
        command: u8,
        payload: Vec<u8>,
        offset: u32,
    ) -> Result<Option<(u8, Vec<u8>)>>
    where
        F: Fn(ClusterCommand) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let radio = self.client.radio.clone();
        for attempt in 0..radio.attempts {
            if attempt > 0 {
                self.trace.retries += 1;
            }
            self.sequence = self.sequence.wrapping_add(1);
            self.trace.requests += 1;
            if self.lose(radio.loss_percent) {
                self.trace.lost_requests += 1;
            } else {
                send(self.client.command(self.sequence, command, payload.clone())).await?;
                match command {
                    0x03 => {
                        self.trace.block_requests_delivered += 1;
                        if self.last_block != Some(offset) {
                            self.last_block = Some(offset);
                            self.trace.block_offsets += 1;
                        }
                    }
                    0x04 => self.trace.page_requests_delivered += 1,
                    _ => {}
                }
            }
            let deadline = Instant::now() + Duration::from_millis(radio.timeout_ms);
            while let Some((sequence, reply, p)) = self.hear(deadline).await? {
                if self.deaf(offset) || self.lose(radio.loss_percent) {
                    self.trace.lost_replies += 1;
                } else if sequence == self.sequence {
                    return Ok(Some((reply, p)));
                } else {
                    self.trace.late_replies += 1;
                }
            }
        }
        Ok(None)
    }
    fn write_trace(&self) -> Result<()> {
        if let Some(path) = &self.client.radio.trace {
            let partial = path.with_extension("partial");
            std::fs::write(&partial, serde_json::to_vec(&self.trace)?)?;
            std::fs::rename(&partial, path)?;
        }
        Ok(())
    }
}
impl Client {
    fn identity(&self, version: u32) -> Vec<u8> {
        let mut p = self.manufacturer.to_le_bytes().to_vec();
        p.extend(self.image_type.to_le_bytes());
        p.extend(version.to_le_bytes());
        p
    }
    fn command(&self, sequence: u8, command: u8, payload: Vec<u8>) -> ClusterCommand {
        ClusterCommand {
            ieee: self.ieee.clone(),
            endpoint: 1,
            cluster: 0x19,
            command,
            sequence,
            server_to_client: false,
            manufacturer: None,
            payload,
        }
    }
    pub async fn run<F, Fut>(self, send: F, responses: Responses) -> Result<()>
    where
        F: Fn(ClusterCommand) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let mut link = Link {
            client: &self,
            responses,
            sequence: 0,
            random: self.radio.seed.max(1),
            last_block: None,
            trace: Trace::default(),
        };
        let outcome = self.transfer(&send, &mut link).await;
        link.write_trace()?;
        outcome
    }
    async fn transfer<F, Fut>(&self, send: &F, link: &mut Link<'_>) -> Result<()>
    where
        F: Fn(ClusterCommand) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        let current = *self.version.lock().await;
        let mut query = vec![0];
        query.extend(self.identity(current));
        let Some((cmd, p)) = link.request(send, 0x01, query, 0).await? else {
            link.trace.gave_up_at = Some(0);
            return Ok(());
        };
        ensure!(
            cmd == 0x02 && !p.is_empty(),
            "invalid Query Next Image response"
        );
        if p[0] != 0 {
            return Ok(());
        }
        ensure!(p.len() == 13, "invalid Query Next Image response length");
        let (version, size) = (le32(&p, 5), le32(&p, 9));
        let page = self.mode == "page";
        // Pages ask for blocks at the device's poll interval; an always-listening device takes
        // them as fast as the gateway sends.
        let spacing = u16::try_from(self.radio.poll_ms)?;
        let strict = self.radio.page_loss_percent == 0 && self.radio.loss_percent == 0;
        let mut incomplete = false;
        let mut image = Vec::with_capacity(size as usize);
        while (image.len() as u32) < size {
            let offset = image.len() as u32;
            if self.mode == "stall" && offset >= size / 2 {
                return Ok(());
            }
            if self.radio.sleep_ms > 0 && link.trace.slept_at.is_none() && offset >= size / 2 {
                link.trace.slept_at = Some(offset);
                link.trace.slept_ms = self.radio.sleep_ms;
                link.write_trace()?;
                tokio::time::sleep(Duration::from_millis(self.radio.sleep_ms)).await;
            }
            let mut block = vec![0];
            block.extend(self.identity(version));
            block.extend(offset.to_le_bytes());
            block.push(64);
            if page {
                block.extend(PAGE.to_le_bytes());
                block.extend(spacing.to_le_bytes());
                if incomplete {
                    link.trace.page_rerequests += 1;
                    incomplete = false;
                }
            }
            let Some((cmd, p)) = link
                .request(send, if page { 0x04 } else { 0x03 }, block, offset)
                .await?
            else {
                // Out of tries: the device abandons the download.
                link.trace.gave_up_at = Some(offset);
                return Ok(());
            };
            ensure!(cmd == 0x05 && !p.is_empty(), "invalid Image Block response");
            match p[0] {
                0x00 => {
                    ensure!(
                        p.len() >= 14
                            && le16(&p, 1) == self.manufacturer
                            && le32(&p, 5) == version
                            && le32(&p, 9) == offset
                            && p.len() == 14 + p[13] as usize
                            && p[13] > 0,
                        "invalid image block"
                    );
                    image.extend(&p[14..]);
                }
                0x97 => {
                    ensure!(p.len() == 11, "invalid WAIT_FOR_DATA");
                    link.trace.waits_received += 1;
                    let seconds = le32(&p, 5).min(5);
                    tokio::time::sleep(Duration::from_millis(
                        (u64::from(seconds) * 1000).max(u64::from(le16(&p, 9))),
                    ))
                    .await;
                    continue;
                }
                0x95 => return Ok(()),
                status => bail!("unexpected block status {status:#x}"),
            }
            if !page {
                continue;
            }
            // The rest of the page follows unasked under the same sequence. A device that
            // misses a block drops the later ones and asks again from the gap at once;
            // otherwise it waits for the page to end.
            link.trace.pages_answered += 1;
            let end = (offset as usize + usize::from(PAGE)).min(size as usize);
            let length = usize::from(p[13]);
            let rest = (end - image.len()).div_ceil(length) as u64;
            let margin = if strict { 10_000 } else { 2_000 };
            let deadline = Instant::now()
                + Duration::from_millis((rest + 2) * u64::from(spacing.max(200)) + margin);
            while image.len() < end {
                let Some((sequence, reply, p)) = link.hear(deadline).await? else {
                    break;
                };
                if sequence != link.sequence || reply != 0x05 {
                    continue;
                }
                if link.lose(self.radio.page_loss_percent) {
                    link.trace.lost_page_blocks += 1;
                    continue;
                }
                ensure!(
                    p.len() >= 14 && p[0] == 0 && p.len() == 14 + p[13] as usize,
                    "invalid page block"
                );
                if le32(&p, 9) as usize != image.len() {
                    link.trace.discarded_page_blocks += 1;
                    break;
                }
                image.extend(&p[14..]);
            }
            // Without losses this fixture holds the gateway to whole pages.
            ensure!(
                !strict || image.len() >= end,
                "the rest of the image page did not arrive"
            );
            incomplete = image.len() < end;
        }
        if let Some(path) = &self.received {
            std::fs::write(path, &image)?;
        }
        let valid = image.len() >= 56 && le32(&image, 0) == 0x0BEE_F11E;
        let status = if self.mode == "reject" || !valid {
            0x96
        } else {
            0
        };
        let mut end = vec![status];
        end.extend(self.identity(version));
        let held = image.len() as u32;
        let Some((cmd, p)) = link.request(send, 0x06, end, held).await? else {
            link.trace.gave_up_at = Some(held);
            return Ok(());
        };
        if status != 0 {
            return Ok(());
        }
        ensure!(cmd == 0x07 && p.len() == 16, "invalid Upgrade End response");
        // Reboot: apply the image unless this fixture models a failed apply.
        tokio::time::sleep(Duration::from_millis(300)).await;
        if self.mode != "no-apply" {
            *self.version.lock().await = version;
        }
        let mut query = vec![0];
        query.extend(self.identity(*self.version.lock().await));
        link.request(send, 0x01, query, held).await?;
        link.trace.completed = true;
        Ok(())
    }
}
