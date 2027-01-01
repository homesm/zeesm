//! Network channel change: repeated Mgmt_NWK_Update_req broadcasts carrying the next NWK
//! update ID, an optional backend-specific coordinator move, then coordinator readback.
//! Devices that miss every broadcast (sleeping end devices, out-of-range routers) must
//! rejoin; the result says so instead of claiming that the whole mesh moved.
use super::{
    aps::{Session, Transport},
    protocol::Failure,
};
use crate::radio::{Command, Event};
use serde_json::{Value, json};
use tokio::time::{Duration, Instant};

/// Mgmt_NWK_Update_req; scan duration 0xFE requests a channel change.
pub const CLUSTER: u16 = 0x0038;
const BROADCASTS: u8 = 5;
const SPACING: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(500);

pub fn request(channel: u8, update_id: u8) -> Vec<u8> {
    let mut payload = (1u32 << channel).to_le_bytes().to_vec();
    payload.extend([0xfe, update_id]);
    payload
}
pub fn impact() -> &'static str {
    "Devices that missed the broadcasts, typically sleeping end devices, keep the old channel until they rejoin or are re-paired"
}

impl<L: Transport> Session<L> {
    pub async fn change_channel(&self, command: &Command) -> Result<Value, Failure> {
        let channel = command.request.arguments["channel"]
            .as_u64()
            .filter(|c| (11..=26).contains(c))
            .ok_or_else(|| Failure::rejected("channel must be 11..26"))?
            as u8;
        let (previous, update_id) = self.link.network_channel(command.deadline).await?;
        if previous == channel {
            return Ok(
                json!({"previous_channel":previous,"channel":channel,"nwk_update_id":update_id,"broadcasts":0,"verified":true,"source":self.link.name()}),
            );
        }
        // Without a readable update ID the request starts from the stack's initial value.
        let next = update_id.unwrap_or(0).wrapping_add(1);
        for attempt in 0..BROADCASTS {
            self.broadcast_zdo(0xffff, CLUSTER, request(channel, next), command.deadline)
                .await?;
            if attempt == 0 {
                // The first transmission makes the outcome non-replayable.
                self.events
                    .send(Event::Transmitted {
                        id: command.id,
                        network: self.network,
                    })
                    .await
                    .map_err(Failure::unknown)?;
            }
            tokio::time::sleep(SPACING).await;
        }
        self.link
            .move_channel(channel, next, command.deadline)
            .await?;
        loop {
            let (observed, observed_id) = self
                .link
                .network_channel(command.deadline)
                .await
                .map_err(|e| Failure::unknown(e.message))?;
            if observed == channel {
                return Ok(
                    json!({"previous_channel":previous,"channel":observed,"nwk_update_id":observed_id,"broadcasts":BROADCASTS,"verified":true,"rejoin_impact":impact(),"source":self.link.name()}),
                );
            }
            if Instant::now() + POLL >= command.deadline {
                return Err(Failure::unknown(format!(
                    "coordinator still reports channel {observed} after the change broadcasts"
                )));
            }
            tokio::time::sleep(POLL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn channel_change_request_masks_one_channel() {
        assert_eq!(super::request(15, 3), vec![0, 0x80, 0, 0, 0xfe, 3]);
        assert_eq!(super::request(26, 255), vec![0, 0, 0, 4, 0xfe, 255]);
    }
}
