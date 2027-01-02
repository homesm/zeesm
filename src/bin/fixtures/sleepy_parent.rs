//! The parent of the sleepy OTA client (fixtures/sleepy_ota.rs) for the coordinator fixtures
//! whose firmware holds a sleepy child's frames (EZSP and Z-Stack): frames for the device wait
//! for [`INDIRECT`] and expire unless it polls in that time. The fixture confirms every frame to
//! the host when the parent queues it; delivery is modelled here, not in the confirmation.
use super::sleepy_ota::{self as device, Wake};
use anyhow::Result;
use std::{collections::VecDeque, path::PathBuf};
use tokio::time::{Duration, Instant};

/// How long a parent keeps a frame for a sleepy child (EmberZNet and Z-Stack: 7.68 s).
pub const INDIRECT: Duration = Duration::from_millis(7680);
pub const OTA: u16 = 0x0019;
/// A device frame: cluster and ZCL frame, from endpoint 1 to the coordinator's endpoint 1.
pub type Frame = (u16, Vec<u8>);

pub struct Sleepy {
    wake: Wake,
    period: Duration,
    log: PathBuf,
    /// The next wake once the device fell asleep (at the first Image Notify); before, it
    /// listens all the time, as the fixture's other devices do.
    next_wake: Option<Instant>,
    listen_until: Instant,
    fast_poll_until: Instant,
    /// Frames its parent holds: when each expires, its cluster and ZCL frame.
    held: VecDeque<(Instant, u16, Vec<u8>)>,
    sequence: u8,
    /// The next report, in 0.01 °C.
    temperature: i16,
}

impl Sleepy {
    pub fn new(wake: Wake, period: Duration, log: PathBuf) -> Self {
        let now = Instant::now();
        Self {
            wake,
            period,
            log,
            next_wake: None,
            listen_until: now,
            fast_poll_until: now,
            held: VecDeque::new(),
            sequence: 0x80,
            temperature: 2_000,
        }
    }
    fn listening(&self, now: Instant) -> bool {
        self.next_wake.is_none() || now < self.listen_until || now < self.fast_poll_until
    }
    /// When something happens next: the next wake, the next expiry of a held frame, or now
    /// when the device listens while its parent holds a frame.
    pub fn next_event(&self) -> Option<Instant> {
        let now = Instant::now();
        let expiry = self.held.iter().map(|(expires, ..)| *expires).min();
        let collect = (!self.held.is_empty() && self.listening(now)).then_some(now);
        [self.next_wake, expiry, collect]
            .into_iter()
            .flatten()
            .min()
    }
    /// A gateway frame for the device on `cluster`: its parent holds it until the device polls.
    /// Returns the frames the device sends now.
    pub fn hold(
        &mut self,
        now: Instant,
        cluster: u16,
        zcl: &[u8],
        ota: &mut super::ota_fixture::Client,
    ) -> Result<Vec<Frame>> {
        if self.next_wake.is_none() && cluster == OTA && device::image_notify(zcl) {
            // Asleep when the update starts: the first notify expires in its parent's queue.
            self.next_wake = Some(now + self.period);
            device::note(&self.log, "asleep: Image Notify missed")?;
            return Ok(vec![]);
        }
        self.held.push_back((now + INDIRECT, cluster, zcl.to_vec()));
        self.tick(now, ota)
    }
    /// Advance to `now`: frames held too long expire, a due wake transmits, and while the
    /// device polls it collects what its parent holds. Returns the frames the device sends.
    pub fn tick(
        &mut self,
        now: Instant,
        ota: &mut super::ota_fixture::Client,
    ) -> Result<Vec<Frame>> {
        let mut out = vec![];
        while let Some(at) = self.held.iter().position(|(expires, ..)| *expires <= now) {
            if let Some((_, cluster, zcl)) = self.held.remove(at) {
                let command = zcl.get(2).copied().unwrap_or_default();
                device::note(&self.log, &format!("expired {cluster:04x} {command:02x}"))?;
            }
        }
        if let Some(wake) = self.next_wake.filter(|wake| now >= *wake) {
            let mut next = wake + self.period;
            while next <= now {
                next += self.period;
            }
            self.next_wake = Some(next);
            self.sequence = self.sequence.wrapping_add(1);
            self.temperature = self.temperature.wrapping_add(1);
            out.push(
                self.wake
                    .frame(&self.log, self.sequence, self.temperature)?,
            );
            self.listen_until = now + Duration::from_millis(device::LISTEN_MS);
        }
        while self.listening(now)
            && let Some((_, cluster, zcl)) = self.held.pop_front()
        {
            let frames = self.collect(now, cluster, &zcl, ota)?;
            if !frames.is_empty() {
                self.listen_until = now + Duration::from_millis(device::LISTEN_MS);
            }
            out.extend(frames);
        }
        Ok(out)
    }
    /// The device received one frame from its parent.
    fn collect(
        &mut self,
        now: Instant,
        cluster: u16,
        zcl: &[u8],
        ota: &mut super::ota_fixture::Client,
    ) -> Result<Vec<Frame>> {
        match cluster {
            OTA => {
                if device::image_notify(zcl) {
                    device::note(&self.log, "collected Image Notify")?;
                }
                let frames = ota.react(zcl, "normal", None)?;
                if zcl.get(2) == Some(&0x07) {
                    // It restarts with the new image; its fast polling ended with the restart.
                    self.fast_poll_until = now;
                    device::note(&self.log, "restarted")?;
                }
                Ok(frames.into_iter().map(|frame| (OTA, frame)).collect())
            }
            device::POLL_CONTROL => {
                if let Some(ms) = device::poll_control(&self.log, zcl, now < self.fast_poll_until)?
                {
                    self.fast_poll_until = now + Duration::from_millis(ms);
                }
                Ok(vec![])
            }
            _ => Ok(vec![]),
        }
    }
}
