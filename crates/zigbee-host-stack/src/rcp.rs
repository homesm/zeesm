//! Sans-I/O Spinel radio co-processor driver: configuration requests, raw transmit
//! correlation and received-frame decoding. The caller moves bytes; this module never
//! blocks or owns a clock.
use crate::{hdlc, spinel};
use std::collections::BTreeMap;

/// One transmit at a time keeps radio ordering and CSMA behavior with the RCP.
const TIDS: u8 = 15;

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    /// A property value answered a request (`tid` non-zero) or was reported unsolicited.
    Property {
        tid: u8,
        property: u32,
        value: Vec<u8>,
    },
    /// The RCP reset (power-on or software); all radio configuration must be repeated.
    Reset {
        status: u32,
    },
    Received {
        psdu: Vec<u8>,
        lqi: u8,
        /// The signal strength in dBm, where the radio reports one (OpenThread reports 127
        /// for none).
        rssi: Option<i8>,
    },
    TransmitDone {
        token: u32,
        acknowledged: bool,
        /// The Spinel status the radio reported: `STATUS_OK`, `STATUS_NO_ACK` when the
        /// receiver sent no MAC acknowledgement, `STATUS_CCA_FAILURE` when the channel stayed
        /// busy and the frame never left.
        status: u32,
    },
    /// A request was answered with a non-success status.
    Status {
        tid: u8,
        status: u32,
    },
    Invalid,
}

#[derive(Default)]
pub struct Driver {
    decoder: hdlc::Decoder,
    next_tid: u8,
    transmits: BTreeMap<u8, u32>,
    settings: spinel::Transmit,
}
impl Driver {
    /// Channel-access attempts and frame retries for every raw transmit from now on.
    pub fn set_transmit(&mut self, settings: spinel::Transmit) {
        self.settings = settings;
    }
    fn tid(&mut self) -> u8 {
        self.next_tid = self.next_tid % TIDS + 1;
        self.next_tid
    }
    /// Encoded request bytes and the transaction ID to correlate the answer.
    pub fn get(&mut self, property: u32) -> (u8, Vec<u8>) {
        let tid = self.tid();
        (
            tid,
            hdlc::encode(&spinel::command(
                tid,
                spinel::CMD_PROP_VALUE_GET,
                Some(property),
                &[],
            )),
        )
    }
    pub fn set(&mut self, property: u32, value: &[u8]) -> (u8, Vec<u8>) {
        let tid = self.tid();
        (
            tid,
            hdlc::encode(&spinel::command(
                tid,
                spinel::CMD_PROP_VALUE_SET,
                Some(property),
                value,
            )),
        )
    }
    pub fn insert(&mut self, property: u32, value: &[u8]) -> (u8, Vec<u8>) {
        let tid = self.tid();
        (
            tid,
            hdlc::encode(&spinel::command(
                tid,
                spinel::CMD_PROP_VALUE_INSERT,
                Some(property),
                value,
            )),
        )
    }
    pub fn remove(&mut self, property: u32, value: &[u8]) -> (u8, Vec<u8>) {
        let tid = self.tid();
        (
            tid,
            hdlc::encode(&spinel::command(
                tid,
                spinel::CMD_PROP_VALUE_REMOVE,
                Some(property),
                value,
            )),
        )
    }
    pub fn reset(&mut self) -> Vec<u8> {
        let mut frame = vec![spinel::header(0)];
        spinel::put_uint(&mut frame, spinel::CMD_RESET);
        hdlc::encode(&frame)
    }
    /// Raw transmit; completion arrives as `Event::TransmitDone` with the same token.
    pub fn transmit(&mut self, token: u32, psdu: &[u8], channel: u8) -> Vec<u8> {
        let (tid, bytes) = self.set(
            spinel::PROP_STREAM_RAW,
            &spinel::raw_transmit(psdu, channel, self.settings),
        );
        self.transmits.insert(tid, token);
        bytes
    }
    /// Feed received bytes; decoded events are appended to `events`.
    pub fn receive(&mut self, bytes: &[u8], events: &mut Vec<Event>) {
        for &byte in bytes {
            match self.decoder.push(byte) {
                Some(hdlc::Decoded::Frame(frame)) => events.push(self.frame(&frame)),
                Some(hdlc::Decoded::Invalid) => events.push(Event::Invalid),
                None => {}
            }
        }
    }
    fn frame(&mut self, frame: &[u8]) -> Event {
        let Some(parsed) = spinel::parse(frame) else {
            return Event::Invalid;
        };
        if !matches!(
            parsed.command,
            spinel::CMD_PROP_VALUE_IS
                | spinel::CMD_PROP_VALUE_INSERTED
                | spinel::CMD_PROP_VALUE_REMOVED
        ) {
            return Event::Invalid;
        }
        if parsed.property == spinel::PROP_LAST_STATUS {
            let status = spinel::get_uint(parsed.value).map_or(u32::MAX, |(s, _)| s);
            if (spinel::STATUS_RESET_BEGIN..spinel::STATUS_RESET_END).contains(&status) {
                self.transmits.clear();
                return Event::Reset { status };
            }
            if let Some(token) = self.transmits.remove(&parsed.tid) {
                return Event::TransmitDone {
                    token,
                    acknowledged: status == spinel::STATUS_OK,
                    status,
                };
            }
            return Event::Status {
                tid: parsed.tid,
                status,
            };
        }
        if parsed.property == spinel::PROP_STREAM_RAW && parsed.tid == 0 {
            return match spinel::raw_received(parsed.value) {
                Some(received) => Event::Received {
                    psdu: received.psdu.to_vec(),
                    lqi: received.lqi.unwrap_or(0xff),
                    rssi: (received.rssi != i8::MAX).then_some(received.rssi),
                },
                None => Event::Invalid,
            };
        }
        if parsed.property == spinel::PROP_STREAM_RAW
            && let Some(token) = self.transmits.remove(&parsed.tid)
        {
            // Some firmware reports transmit success as the raw property itself.
            return Event::TransmitDone {
                token,
                acknowledged: true,
                status: spinel::STATUS_OK,
            };
        }
        Event::Property {
            tid: parsed.tid,
            property: parsed.property,
            value: parsed.value.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transmit_completion_and_reception_are_correlated() {
        let mut driver = Driver::default();
        let request = driver.transmit(77, &[1, 2, 3, 4, 5], 11);
        let mut decoder = hdlc::Decoder::default();
        let decoded = request.iter().find_map(|b| decoder.push(*b)).unwrap();
        let hdlc::Decoded::Frame(frame) = decoded else {
            panic!()
        };
        let tid = frame[0] & 0x0f;
        let mut events = vec![];
        driver.receive(
            &hdlc::encode(&spinel::command(
                tid,
                spinel::CMD_PROP_VALUE_IS,
                Some(spinel::PROP_LAST_STATUS),
                &[17],
            )),
            &mut events,
        );
        assert_eq!(
            events,
            [Event::TransmitDone {
                token: 77,
                acknowledged: false,
                status: spinel::STATUS_NO_ACK,
            }]
        );
        let mut raw = vec![7, 0, 9, 8, 7, 6, 5, 0, 0, 0xd0, 0x9c, 0, 0, 10, 0, 11, 180];
        raw.extend([0; 8]);
        events.clear();
        driver.receive(
            &hdlc::encode(&spinel::command(
                0,
                spinel::CMD_PROP_VALUE_IS,
                Some(spinel::PROP_STREAM_RAW),
                &raw,
            )),
            &mut events,
        );
        assert_eq!(
            events,
            [Event::Received {
                psdu: vec![9, 8, 7, 6, 5],
                lqi: 180,
                rssi: Some(-48),
            }]
        );
        // OpenThread reports 127 when it measured no signal strength.
        raw[9] = 0x7f;
        events.clear();
        driver.receive(
            &hdlc::encode(&spinel::command(
                0,
                spinel::CMD_PROP_VALUE_IS,
                Some(spinel::PROP_STREAM_RAW),
                &raw,
            )),
            &mut events,
        );
        assert!(matches!(&events[..], [Event::Received { rssi: None, .. }]));
        events.clear();
        driver.receive(
            &hdlc::encode(&spinel::command(
                0,
                spinel::CMD_PROP_VALUE_IS,
                Some(spinel::PROP_LAST_STATUS),
                &[114],
            )),
            &mut events,
        );
        assert_eq!(events, [Event::Reset { status: 114 }]);
    }
}
