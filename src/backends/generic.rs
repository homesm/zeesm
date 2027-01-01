//! Generic standard-cluster exchanges for `zcl.read`, `zcl.write` and `zcl.command`, and
//! the friendly, Tuya and manufacturer actions encoded as one of them (`op`). Arguments
//! arrive validated and encoded by the shared admission code.
use super::{
    protocol::{Failure, Manager, NetworkSession},
    zcl,
};
use crate::radio::Command;
use serde_json::{Value, json};

/// ZCL frame header: frame control (with the manufacturer-specific bit when a code is
/// given), the optional manufacturer code, sequence and command.
fn header(frame_control: u8, manufacturer: Option<u16>, seq: u8, command: u8) -> Vec<u8> {
    let mut p = vec![frame_control | if manufacturer.is_some() { 0x04 } else { 0 }];
    if let Some(code) = manufacturer {
        p.extend(code.to_le_bytes());
    }
    p.extend([seq, command]);
    p
}
/// A ZCL status byte as clients see it in refusal messages (`0x86`), or `missing`.
fn status_text(status: Option<u8>) -> String {
    status.map_or_else(|| "missing".to_owned(), |s| format!("0x{s:02x}"))
}
fn manufacturer(value: &Value) -> Result<Option<u16>, Failure> {
    match value {
        Value::Null => Ok(None),
        v => v
            .as_u64()
            .filter(|c| *c <= 0xffff)
            .map(|c| Some(c as u16))
            .ok_or_else(|| Failure::rejected("invalid manufacturer code")),
    }
}

impl<T: NetworkSession> Manager<'_, T> {
    pub async fn generic_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let (address, descriptor) = self.device(
            command
                .ieee
                .as_deref()
                .ok_or_else(|| Failure::rejected("missing IEEE"))?,
        )?;
        let component = command
            .endpoint
            .ok_or_else(|| Failure::rejected("missing endpoint"))?;
        let endpoints = descriptor.endpoints();
        let listed = |endpoint: u8, cluster: u16| {
            endpoints
                .iter()
                .any(|e| e.id == endpoint && e.input_clusters.contains(&cluster))
        };
        // Per-endpoint manufacturer settings name their own endpoint. Others go to the
        // component's endpoint when it has their cluster, otherwise to the first endpoint that
        // has it, as zigbee-herdsman-converters' `determineEndpoint` does; a manufacturer
        // cluster no endpoint lists stays on the component's.
        let target = |value: &Value, cluster: u16| match value {
            Value::Null if listed(component, cluster) => Ok(component),
            Value::Null => Ok(endpoints
                .iter()
                .find(|e| e.input_clusters.contains(&cluster))
                .map_or(component, |e| e.id)),
            v => v
                .as_u64()
                .filter(|e| (1..=240).contains(e))
                .map(|e| e as u8)
                .ok_or_else(|| Failure::rejected("invalid endpoint")),
        };
        // Manufacturer clusters are often absent from the advertised descriptor.
        let present = |endpoint: u8, cluster: u16| {
            endpoints.iter().any(|e| {
                e.id == endpoint && (cluster >= 0xfc00 || e.input_clusters.contains(&cluster))
            })
        };
        let hex = |name: &str| {
            args[name]
                .as_str()
                .and_then(|v| hex::decode(v).ok())
                .ok_or_else(|| Failure::rejected("invalid encoded arguments"))
        };
        // Friendly actions arrive encoded as one of the generic exchanges.
        let op = args["op"]
            .as_str()
            .unwrap_or(command.request.action.as_str());
        if op == "zcl.discover" {
            return self.discover(command).await;
        }
        if op == "zcl.read" {
            let groups = match args.get("groups") {
                Some(Value::Array(groups)) if !groups.is_empty() && groups.len() <= 8 => {
                    groups.clone()
                }
                Some(_) => return Err(Failure::rejected("invalid read groups")),
                None => vec![json!({"cluster":args["cluster"],"attributes":args["attributes"]})],
            };
            let mut values = serde_json::Map::new();
            let mut unsupported = vec![];
            let mut statuses = vec![];
            for group in &groups {
                let cluster = group["cluster"]
                    .as_u64()
                    .filter(|c| *c <= 0xffff)
                    .ok_or_else(|| Failure::rejected("missing cluster"))?
                    as u16;
                // Client-side attributes (the OTA Upgrade client's versions) live on an
                // output cluster and are read server to client.
                let client = group["client"] == true;
                let endpoint = if client && group["endpoint"].is_null() {
                    component
                } else {
                    target(&group["endpoint"], cluster)?
                };
                let advertised = if client {
                    endpoints
                        .iter()
                        .any(|e| e.id == endpoint && e.output_clusters.contains(&cluster))
                } else {
                    present(endpoint, cluster)
                };
                if !advertised {
                    // A per-endpoint setting of an endpoint this device lacks is unsupported.
                    if !group["endpoint"].is_null() {
                        unsupported.extend(
                            group["attributes"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .cloned(),
                        );
                        continue;
                    }
                    return Err(Failure::rejected("cluster absent from endpoint"));
                }
                let code = manufacturer(&group["manufacturer"])?;
                let ids = group["attributes"]
                    .as_array()
                    .ok_or_else(|| Failure::rejected("missing attributes"))?
                    .iter()
                    .map(|v| v.as_u64().filter(|v| *v <= 0xffff).map(|v| v as u16))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| Failure::rejected("invalid attribute identifier"))?;
                // Manufacturer attributes and identifiers the standard cluster does not
                // define have no shared names: report them by identifier.
                let raw = code.is_some() || crate::zcl_types::cluster(cluster).is_none();
                for chunk in ids.chunks(crate::zcl_generic::READ_CHUNK) {
                    let packet = self
                        .exchange(
                            address,
                            endpoint,
                            cluster,
                            |seq| {
                                let direction = if client { 0x08 } else { 0 };
                                match code {
                                    None => {
                                        let mut p = zcl::read_request(seq, chunk);
                                        p[0] |= direction;
                                        p
                                    }
                                    Some(_) => {
                                        let mut p = header(0x10 | direction, code, seq, 0x00);
                                        for id in chunk {
                                            p.extend(id.to_le_bytes());
                                        }
                                        p
                                    }
                                }
                            },
                            command.deadline,
                            Some(command.id),
                        )
                        .await?;
                    let received = zcl::attributes(&packet).map_err(Failure::unknown)?;
                    let refused = zcl::read_statuses(&packet).map_err(Failure::unknown)?;
                    for id in chunk {
                        let value = received.iter().find(|(r, _)| r == id).map(|(_, v)| v);
                        let named = value.map(|value| {
                            (!raw)
                                .then(|| crate::zcl_types::decode(cluster, *id, value))
                                .flatten()
                                .map(|(name, value)| (name.to_owned(), value))
                                .unwrap_or_else(|| (format!("0x{id:04x}"), value.clone()))
                        });
                        match named {
                            Some((name, value)) => {
                                values.insert(name, value);
                            }
                            None => {
                                unsupported.push(json!(id));
                                // The device's own answer, such as UNSUPPORTED_ATTRIBUTE.
                                if let Some((_, status)) = refused.iter().find(|(r, _)| r == id) {
                                    statuses.push(json!({"attribute":id,"status":status}));
                                }
                            }
                        }
                    }
                }
            }
            let cluster = groups[0]["cluster"].clone();
            return Ok(
                json!({"source":self.backend_name(),"cluster":cluster,"values":values,"unsupported_attributes":unsupported,"attribute_statuses":statuses}),
            );
        }
        let cluster = args["cluster"]
            .as_u64()
            .filter(|c| *c <= 0xffff)
            .ok_or_else(|| Failure::rejected("missing cluster"))? as u16;
        let endpoint = target(&args["endpoint"], cluster)?;
        if !present(endpoint, cluster) {
            return Err(Failure::rejected("cluster absent from endpoint"));
        }
        let code = manufacturer(&args["manufacturer"])?;
        match op {
            "zcl.write" => {
                let attribute = args["attribute"]
                    .as_u64()
                    .filter(|v| *v <= 0xffff)
                    .ok_or_else(|| Failure::rejected("missing attribute"))?
                    as u16;
                let kind = args["type"]
                    .as_u64()
                    .filter(|v| *v <= 0xff)
                    .ok_or_else(|| Failure::rejected("missing type"))?
                    as u8;
                // Settings written as several writes (older Aqara frames, multi-step choices)
                // send them in order; each may name its own cluster, attribute and type.
                let writes = match args.get("writes") {
                    Some(Value::Array(writes)) if !writes.is_empty() && writes.len() <= 8 => writes
                        .iter()
                        .map(|w| {
                            let field = |name: &str, max: u64, default: u64| match &w[name] {
                                Value::Null => Ok(default),
                                v => v
                                    .as_u64()
                                    .filter(|v| *v <= max)
                                    .ok_or_else(|| Failure::rejected("invalid writes")),
                            };
                            let value = w["value_hex"]
                                .as_str()
                                .and_then(|v| hex::decode(v).ok())
                                .ok_or_else(|| {
                                Failure::rejected("invalid encoded arguments")
                            })?;
                            Ok((
                                field("cluster", 0xffff, cluster.into())? as u16,
                                field("attribute", 0xffff, attribute.into())? as u16,
                                field("type", 0xff, kind.into())? as u8,
                                value,
                            ))
                        })
                        .collect::<Result<Vec<_>, Failure>>()?,
                    Some(_) => return Err(Failure::rejected("invalid writes")),
                    None => vec![(cluster, attribute, kind, hex("value_hex")?)],
                };
                if writes
                    .iter()
                    .any(|(cluster, ..)| !present(endpoint, *cluster))
                {
                    return Err(Failure::rejected("cluster absent from endpoint"));
                }
                let mut reply = None;
                for (cluster, attribute, kind, value) in &writes {
                    let answer = self
                        .exchange(
                            address,
                            endpoint,
                            *cluster,
                            |seq| {
                                let mut p = header(0, code, seq, 0x02);
                                p.extend(attribute.to_le_bytes());
                                p.push(*kind);
                                p.extend(value);
                                p
                            },
                            command.deadline,
                            Some(command.id),
                        )
                        .await?;
                    // Write Attributes Response: a single success status, or failed records.
                    if answer.frame_type != 0 || answer.command != 0x04 {
                        return Err(Failure::unknown("unexpected write response"));
                    }
                    if answer.payload.first() != Some(&0) {
                        reply = Some(answer);
                        break;
                    }
                    reply = Some(answer);
                }
                let reply = reply.expect("at least one write");
                // Setup writes a model family may not support report the refusal instead.
                if reply.payload.first() != Some(&0) && args["tolerate_refusal"] == true {
                    return Ok(
                        json!({"source":self.backend_name(),"cluster":cluster,"attribute":attribute,"written":false,"status":reply.payload.first()}),
                    );
                }
                if reply.payload.first() != Some(&0) {
                    return Err(Failure::rejected(format!(
                        "device refused the write: status {}",
                        status_text(reply.payload.first().copied())
                    )));
                }
                // The device's answer to the read reaches the state as a report; the write's
                // own outcome stands when the read goes unanswered.
                if args["read_back"] == true
                    && let Err(error) = self
                        .exchange(
                            address,
                            endpoint,
                            cluster,
                            |seq| zcl::read_request(seq, &[attribute]),
                            command.deadline,
                            Some(command.id),
                        )
                        .await
                {
                    tracing::debug!(cluster, attribute, message = %error.message, "setting not read back after its write");
                }
                Ok(
                    json!({"source":self.backend_name(),"cluster":cluster,"attribute":attribute,"written":true}),
                )
            }
            "zcl.command" => {
                let id = args["command"]
                    .as_u64()
                    .filter(|v| *v <= 0xff)
                    .ok_or_else(|| Failure::rejected("missing command"))?
                    as u8;
                let payload = hex("payload_hex")?;
                let reply = self
                    .exchange(
                        address,
                        endpoint,
                        cluster,
                        |seq| {
                            let mut p = header(0x01, code, seq, id);
                            p.extend(&payload);
                            p
                        },
                        command.deadline,
                        Some(command.id),
                    )
                    .await?;
                // Default Response carries the command status; any cluster-specific
                // reply is the device's answer to the command.
                if reply.frame_type == 0 && reply.command == 0x0b {
                    let status = reply.payload.get(1).copied();
                    if status != Some(0) {
                        return Err(Failure::rejected(format!(
                            "device refused the command: status {}",
                            status_text(status)
                        )));
                    }
                }
                Ok(
                    json!({"source":self.backend_name(),"cluster":cluster,"command":id,"response":hex::encode(&reply.payload),"response_command":reply.command}),
                )
            }
            _ => Err(Failure::rejected("unknown generic action")),
        }
    }
}
