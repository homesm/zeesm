//! Bounded ZCL attribute and response decoding shared by radio backends.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
#[derive(Clone, Debug)]
pub struct Packet {
    pub frame_type: u8,
    pub server_to_client: bool,
    pub disable_default_response: bool,
    pub manufacturer: Option<u16>,
    pub sequence: u8,
    pub command: u8,
    pub payload: Vec<u8>,
}
pub fn parse(bytes: &[u8]) -> Result<Packet> {
    if bytes.len() < 3 || bytes.len() > 240 {
        bail!("invalid ZCL frame length");
    }
    let manufacturer = if bytes[0] & 4 != 0 {
        Some(u16::from_le_bytes(
            bytes
                .get(1..3)
                .context("truncated manufacturer code")?
                .try_into()?,
        ))
    } else {
        None
    };
    let header = if manufacturer.is_some() { 5 } else { 3 };
    if bytes.len() < header {
        bail!("truncated ZCL header");
    }
    if bytes[0] & 3 > 1 || bytes[0] & 0xe0 != 0 {
        bail!("unsupported ZCL frame control");
    }
    Ok(Packet {
        frame_type: bytes[0] & 3,
        server_to_client: bytes[0] & 8 != 0,
        disable_default_response: bytes[0] & 0x10 != 0,
        manufacturer,
        sequence: bytes[header - 2],
        command: bytes[header - 1],
        payload: bytes[header..].to_vec(),
    })
}
/// A Read Attributes request, manufacturer-specific with a code.
pub fn read_request_for(seq: u8, attributes: &[u16], manufacturer: Option<u16>) -> Vec<u8> {
    let Some(code) = manufacturer else {
        return read_request(seq, attributes);
    };
    let mut frame = vec![0x14];
    frame.extend(code.to_le_bytes());
    frame.extend([seq, 0x00]);
    for id in attributes {
        frame.extend(id.to_le_bytes());
    }
    frame
}
/// A Discover Attributes (0x0c) or Discover Attributes Extended (0x15) request from
/// `start`, for at most `max` attributes; manufacturer-specific with a code.
pub fn discover_attributes_request(
    seq: u8,
    extended: bool,
    start: u16,
    max: u8,
    manufacturer: Option<u16>,
) -> Vec<u8> {
    let mut frame = vec![if manufacturer.is_some() { 0x04 } else { 0 }];
    if let Some(code) = manufacturer {
        frame.extend(code.to_le_bytes());
    }
    frame.extend([seq, if extended { 0x15 } else { 0x0c }]);
    frame.extend(start.to_le_bytes());
    frame.push(max);
    frame
}
/// A Discover Commands Received (0x11) or Generated (0x13) request.
pub fn discover_commands_request(
    seq: u8,
    generated: bool,
    start: u8,
    max: u8,
    manufacturer: Option<u16>,
) -> Vec<u8> {
    let mut frame = vec![if manufacturer.is_some() { 0x04 } else { 0 }];
    if let Some(code) = manufacturer {
        frame.extend(code.to_le_bytes());
    }
    frame.extend([seq, if generated { 0x13 } else { 0x11 }, start, max]);
    frame
}
/// One discovered attribute: identifier, data type and, from the extended response, its
/// access bits (1 readable, 2 writable, 4 reportable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Discovered {
    pub id: u16,
    pub data_type: u8,
    pub access: Option<u8>,
}
/// A Discover Attributes (0x0d) or Discover Attributes Extended (0x16) response: whether
/// discovery is complete, and the attributes.
pub fn discovered_attributes(packet: &Packet) -> Result<(bool, Vec<Discovered>)> {
    let extended = match (packet.frame_type, packet.command) {
        (0, 0x0d) => false,
        (0, 0x16) => true,
        _ => bail!("not a discover attributes response"),
    };
    let mut bytes = packet.payload.as_slice();
    let complete = take(&mut bytes, 1)?[0] != 0;
    let record = if extended { 4 } else { 3 };
    let mut out = vec![];
    while bytes.len() >= record && out.len() < 255 {
        let r = take(&mut bytes, record)?;
        out.push(Discovered {
            id: u16::from_le_bytes([r[0], r[1]]),
            data_type: r[2],
            access: extended.then(|| r[3]),
        });
    }
    if !bytes.is_empty() {
        bail!("truncated discover attributes record");
    }
    Ok((complete, out))
}
/// A Discover Commands Received (0x12) or Generated (0x14) response.
pub fn discovered_commands(packet: &Packet) -> Result<(bool, Vec<u8>)> {
    if packet.frame_type != 0 || !matches!(packet.command, 0x12 | 0x14) {
        bail!("not a discover commands response");
    }
    let (complete, ids) = packet
        .payload
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("empty discover commands response"))?;
    Ok((*complete != 0, ids.to_vec()))
}
/// The frame `parse` read: header fields in their wire order, then the payload.
pub fn encode(packet: &Packet) -> Vec<u8> {
    let control = packet.frame_type
        | if packet.manufacturer.is_some() {
            0x04
        } else {
            0
        }
        | if packet.server_to_client { 0x08 } else { 0 }
        | if packet.disable_default_response {
            0x10
        } else {
            0
        };
    let mut bytes = vec![control];
    if let Some(code) = packet.manufacturer {
        bytes.extend(code.to_le_bytes());
    }
    bytes.extend([packet.sequence, packet.command]);
    bytes.extend(&packet.payload);
    bytes
}
fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    if bytes.len() < len {
        bail!("truncated ZCL value");
    }
    let (value, rest) = bytes.split_at(len);
    *bytes = rest;
    Ok(value)
}
fn value(kind: u8, bytes: &mut &[u8]) -> Result<Value> {
    match kind {
        0x10 => Ok(json!(take(bytes, 1)?[0])),
        0x08..=0x0f | 0x18..=0x1f | 0x20..=0x27 | 0x30 | 0x31 => {
            let len = match kind {
                0x30 => 1,
                0x31 => 2,
                _ => (kind & 7) as usize + 1,
            };
            let mut raw = [0u8; 8];
            raw[..len].copy_from_slice(take(bytes, len)?);
            let n = u64::from_le_bytes(raw);
            Ok(if len > 4 {
                json!(n.to_string())
            } else {
                json!(n)
            })
        }
        0x28..=0x2f => {
            let len = (kind & 7) as usize + 1;
            let value = take(bytes, len)?;
            let mut raw = if value[len - 1] & 0x80 == 0 {
                [0; 8]
            } else {
                [255; 8]
            };
            raw[..len].copy_from_slice(value);
            let n = i64::from_le_bytes(raw);
            Ok(if len > 4 {
                json!(n.to_string())
            } else {
                json!(n)
            })
        }
        0x39 => {
            let n = f32::from_le_bytes(take(bytes, 4)?.try_into()?);
            Ok(if n.is_finite() { json!(n) } else { Value::Null })
        }
        0x3a => {
            let n = f64::from_le_bytes(take(bytes, 8)?.try_into()?);
            Ok(if n.is_finite() { json!(n) } else { Value::Null })
        }
        0x41 | 0x42 => {
            let len = take(bytes, 1)?[0];
            if len == 255 {
                return Ok(Value::Null);
            }
            let value = take(bytes, len as usize)?;
            Ok(if kind == 0x42 {
                std::str::from_utf8(value)
                    .map(|v| json!(v))
                    .unwrap_or_else(|_| json!({"hex":hex::encode(value)}))
            } else {
                json!({"hex":hex::encode(value)})
            })
        }
        0x00 => Ok(Value::Null),
        _ => bail!("unsupported ZCL attribute type"),
    }
}
pub fn attributes(packet: &Packet) -> Result<Vec<(u16, Value)>> {
    Ok(typed_attributes(packet)?
        .into_iter()
        .map(|(id, _, value)| (id, value))
        .collect())
}
/// Standard color attributes have fixed wire types. A different type is not a
/// numeric conversion: discard it without replacing a previously known reading.
pub fn observation_attributes(cluster: u16, packet: &Packet) -> Result<Vec<(u16, Value)>> {
    Ok(typed_attributes(packet)?
        .into_iter()
        .filter_map(|(id, kind, value)| {
            let expected = match (cluster, id) {
                (768, 0 | 1) => Some(0x20),
                (768, 3 | 4 | 7) => Some(0x21),
                (768, 8) => Some(0x30),
                _ => None,
            };
            expected
                .is_none_or(|expected| expected == kind)
                .then_some((id, value))
        })
        .collect())
}
pub fn typed_attributes(packet: &Packet) -> Result<Vec<(u16, u8, Value)>> {
    if packet.frame_type != 0 || !matches!(packet.command, 1 | 0x0a) {
        return Ok(vec![]);
    }
    records(packet)
}
/// The records of a Write Attributes (0x02) or Write Attributes No Response (0x05) frame a
/// device sends, laid out as a report's.
pub fn written_attributes(packet: &Packet) -> Result<Vec<(u16, u8, Value)>> {
    if packet.frame_type != 0 || !matches!(packet.command, 2 | 5) {
        return Ok(vec![]);
    }
    records(packet)
}
fn records(packet: &Packet) -> Result<Vec<(u16, u8, Value)>> {
    let mut bytes = packet.payload.as_slice();
    let mut values = vec![];
    while !bytes.is_empty() {
        let id = u16::from_le_bytes(take(&mut bytes, 2)?.try_into()?);
        if packet.command == 1 && take(&mut bytes, 1)?[0] != 0 {
            continue;
        }
        let kind = take(&mut bytes, 1)?[0];
        let decoded = value(kind, &mut bytes)?;
        values.push((id, kind, decoded));
        if values.len() > 64 {
            bail!("ZCL attribute count exceeded");
        }
    }
    Ok(values)
}
/// Non-success statuses of a Read Attributes Response by attribute, such as
/// UNSUPPORTED_ATTRIBUTE (0x86); successful records are skipped.
pub fn read_statuses(packet: &Packet) -> Result<Vec<(u16, u8)>> {
    if packet.frame_type != 0 || packet.command != 1 {
        return Ok(vec![]);
    }
    let mut bytes = packet.payload.as_slice();
    let mut statuses = vec![];
    let mut records = 0;
    while !bytes.is_empty() {
        records += 1;
        if records > 80 {
            bail!("ZCL attribute count exceeded");
        }
        let id = u16::from_le_bytes(take(&mut bytes, 2)?.try_into()?);
        let status = take(&mut bytes, 1)?[0];
        if status != 0 {
            statuses.push((id, status));
            continue;
        }
        let kind = take(&mut bytes, 1)?[0];
        value(kind, &mut bytes)?;
    }
    Ok(statuses)
}
pub fn read_request(sequence: u8, attributes: &[u16]) -> Vec<u8> {
    let mut bytes = vec![0x10, sequence, 0];
    for id in attributes {
        bytes.extend(id.to_le_bytes());
    }
    bytes
}

/// Preserve Basic identity bytes separately from display normalization. This
/// runs during interview only; ordinary report decoding does not copy them.
pub fn identity_bytes(packet: &Packet) -> Result<std::collections::BTreeMap<u16, Vec<u8>>> {
    let mut result = std::collections::BTreeMap::new();
    if packet.frame_type != 0 || packet.command != 1 {
        return Ok(result);
    }
    let mut bytes = packet.payload.as_slice();
    while !bytes.is_empty() {
        let id = u16::from_le_bytes(take(&mut bytes, 2)?.try_into()?);
        if take(&mut bytes, 1)?[0] != 0 {
            continue;
        }
        let kind = take(&mut bytes, 1)?[0];
        let start = bytes;
        value(kind, &mut bytes)?;
        if kind == 0x42 && crate::radio::IDENTITY_ATTRIBUTES.contains(&id) && start[0] != 255 {
            result.insert(id, start[1..1 + start[0] as usize].to_vec());
        }
    }
    Ok(result)
}

/// Attributes with shared standard decoding. No manufacturer guessing occurs here.
pub fn standard_attributes(cluster: u16) -> Option<&'static [u16]> {
    match cluster {
        1 => Some(&[33]),
        0x0300 => Some(&[0, 1, 3, 4, 7, 8]),
        6 | 8 | 1024 | 1026 | 1029 | 1030 => Some(&[0]),
        _ => None,
    }
}

pub fn response_matches(request: &Packet, response: &Packet) -> bool {
    // A response travels in the opposite direction: server to client for ordinary requests,
    // client to server for a read of client-side (OTA Upgrade client) attributes.
    if response.sequence != request.sequence
        || response.server_to_client == request.server_to_client
        || response.manufacturer != request.manufacturer
    {
        return false;
    }
    if response.frame_type == 0 && response.command == 0x0b {
        return response.payload.len() == 2
            && response.payload[0] == request.command
            && (request.frame_type == 1 || response.payload[1] != 0);
    }
    if request.frame_type == 1 {
        return response.frame_type == 1 && response.command == request.command;
    }
    let expected = match request.command {
        0 => 1,
        2 => 4,
        6 => 7,
        8 => 9,
        // Discover Attributes, Commands Received, Commands Generated, Attributes Extended.
        0x0c => 0x0d,
        0x11 => 0x12,
        0x13 => 0x14,
        0x15 => 0x16,
        _ => return false,
    };
    response.frame_type == 0 && response.command == expected
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn read_statuses_keep_the_device_answer_for_refused_attributes() {
        // identify_time = 5 (uint16), then attribute 0x0010 refused as unsupported.
        let frame: [u8; 12] = [0x18, 7, 0x01, 0, 0, 0, 0x21, 5, 0, 0x10, 0, 0x86];
        let packet = parse(&frame).unwrap();
        assert_eq!(read_statuses(&packet).unwrap(), vec![(0x0010, 0x86)]);
        assert_eq!(attributes(&packet).unwrap(), vec![(0, json!(5))]);
        let truncated = parse(&[0x18, 7, 0x01, 0x00, 0x00]).unwrap();
        assert!(read_statuses(&truncated).is_err());
    }

    #[test]
    fn frames_encode_back_to_what_was_parsed() {
        for frame in [
            &[0x18u8, 7, 0x0a, 0, 0, 0x10, 1][..],
            &[0x1c, 0x5f, 0x11, 9, 0x0a, 9, 0, 0x20, 1],
            &[0x01, 3, 0x02],
        ] {
            assert_eq!(encode(&parse(frame).unwrap()), frame);
        }
    }

    #[test]
    fn discovery_requests_and_responses_follow_the_zcl_layout() {
        let request = discover_attributes_request(5, true, 0, 32, Some(0x115f));
        assert_eq!(request, [0x04, 0x5f, 0x11, 5, 0x15, 0, 0, 32]);
        let request = parse(&request).unwrap();
        // Complete; on_off (bool, readable+reportable) and a writable uint8.
        let response =
            parse(&[0x1c, 0x5f, 0x11, 5, 0x16, 1, 0, 0, 0x10, 5, 9, 0, 0x20, 3]).unwrap();
        assert!(response_matches(&request, &response));
        let (complete, found) = discovered_attributes(&response).unwrap();
        assert!(complete);
        assert_eq!(
            found,
            [
                Discovered {
                    id: 0,
                    data_type: 0x10,
                    access: Some(5)
                },
                Discovered {
                    id: 9,
                    data_type: 0x20,
                    access: Some(3)
                },
            ]
        );
        let plain = parse(&[0x18, 6, 0x0d, 0, 0x02, 0, 0x21]).unwrap();
        assert_eq!(
            discovered_attributes(&plain).unwrap(),
            (
                false,
                vec![Discovered {
                    id: 2,
                    data_type: 0x21,
                    access: None
                }]
            )
        );
        let truncated = parse(&[0x18, 6, 0x0d, 0, 0x02, 0]).unwrap();
        assert!(discovered_attributes(&truncated).is_err());
        let commands = parse(&discover_commands_request(8, true, 0, 16, None)).unwrap();
        let answer = parse(&[0x18, 8, 0x14, 1, 0, 1, 2]).unwrap();
        assert!(response_matches(&commands, &answer));
        assert_eq!(discovered_commands(&answer).unwrap(), (true, vec![0, 1, 2]));
        // A device that does not know the command refuses it with a Default Response.
        let refused = parse(&[0x18, 8, 0x0b, 0x13, 0x82]).unwrap();
        assert!(response_matches(&commands, &refused));
    }

    #[test]
    fn responses_travel_opposite_to_their_request() {
        let ordinary = parse(&read_request(7, &[0])).unwrap();
        let mut client = read_request(7, &[2]);
        client[0] |= 0x08;
        let client = parse(&client).unwrap();
        // Read Attributes Responses from a server-side and from a client-side cluster.
        let from_server = parse(&[0x18, 7, 0x01, 0, 0, 0x86]).unwrap();
        let from_client = parse(&[0x10, 7, 0x01, 2, 0, 0x86]).unwrap();
        assert!(response_matches(&ordinary, &from_server));
        assert!(!response_matches(&ordinary, &from_client));
        assert!(response_matches(&client, &from_client));
        assert!(!response_matches(&client, &from_server));
    }
}
