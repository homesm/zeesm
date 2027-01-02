//! ZCL Configure Reporting and Read Reporting Configuration, one mapped attribute.
use super::{
    protocol::{Failure, Manager, NetworkSession},
    zcl,
};
use crate::radio::Command;
use serde_json::{Value, json};

impl<T: NetworkSession> Manager<'_, T> {
    pub async fn reporting_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let (address, descriptor) = self.device(
            command
                .ieee
                .as_deref()
                .ok_or_else(|| Failure::rejected("missing IEEE"))?,
        )?;
        // The mapping's endpoint, which a manufacturer attribute can have apart from its
        // component's.
        let endpoint = match &args["endpoint"] {
            Value::Null => command
                .endpoint
                .ok_or_else(|| Failure::rejected("missing endpoint"))?,
            _ => number(args, "endpoint", 240)
                .ok()
                .filter(|e| *e >= 1)
                .ok_or_else(|| Failure::rejected("invalid endpoint"))? as u8,
        };
        let cluster = number(args, "cluster", 65535)? as u16;
        let attribute = number(args, "attribute", 65535)? as u16;
        let data_type = number(args, "data_type", 255)? as u8;
        let change_bytes = number(args, "change_bytes", 8)? as usize;
        let manufacturer = match &args["manufacturer"] {
            Value::Null => None,
            _ => Some(number(args, "manufacturer", 65535)? as u16),
        };
        // ZCL header: frame control (manufacturer-specific bit), code, sequence, command.
        let header = |control: u8, seq: u8, command: u8| {
            let mut p = vec![control | if manufacturer.is_some() { 0x04 } else { 0 }];
            if let Some(code) = manufacturer {
                p.extend(code.to_le_bytes());
            }
            p.extend([seq, command]);
            p
        };
        if !descriptor
            .endpoints()
            .iter()
            .any(|e| e.id == endpoint && e.input_clusters.contains(&cluster))
        {
            return Err(Failure::rejected("reporting cluster absent from endpoint"));
        }
        if command.request.action == "reporting.configure" {
            let min = number(args, "minimum_interval_s", 65535)? as u16;
            let max = number(args, "maximum_interval_s", 65535)? as u16;
            let change = if change_bytes > 0 {
                number(args, "change_raw", 65534)?
            } else {
                0
            };
            let reply = self
                .exchange(
                    address,
                    endpoint,
                    cluster,
                    |seq| {
                        let mut p = header(0, seq, 6);
                        p.push(0);
                        p.extend(attribute.to_le_bytes());
                        p.push(data_type);
                        p.extend(min.to_le_bytes());
                        p.extend(max.to_le_bytes());
                        p.extend(&change.to_le_bytes()[..change_bytes]);
                        p
                    },
                    command.deadline,
                    Some(command.id),
                )
                .await?;
            if reply.frame_type != 0 || reply.command != 7 {
                return Err(Failure::unknown("unexpected reporting response"));
            }
            if reply.payload != [0] {
                if reply.payload.len() == 4
                    && reply.payload[0] != 0
                    && reply.payload[1] == 0
                    && reply.payload[2..] == attribute.to_le_bytes()
                {
                    return Err(Failure::rejected(format!(
                        "reporting configuration rejected: ZCL status 0x{:02x}",
                        reply.payload[0]
                    )));
                }
                return Err(Failure::unknown("malformed reporting response"));
            }
        }
        let reply = self
            .exchange(
                address,
                endpoint,
                cluster,
                |seq| {
                    let mut p = header(0x10, seq, 8);
                    p.push(0);
                    p.extend(attribute.to_le_bytes());
                    p
                },
                command.deadline,
                Some(command.id),
            )
            .await?;
        let configuring = command.request.action == "reporting.configure";
        // A device may discard its reporting record when disabling reports.
        let observed = if configuring
            && args["maximum_interval_s"] == 65535
            && reply.payload == [0x8b, 0, attribute as u8, (attribute >> 8) as u8]
        {
            json!({"mode":"disabled","configuration_retained":false})
        } else {
            readback(&reply, attribute, data_type, change_bytes).map_err(|e| {
                if configuring {
                    Failure::unknown(format!("configuration accepted but readback failed: {e}"))
                } else {
                    e
                }
            })?
        };
        let matches = if args["maximum_interval_s"] == 65535 {
            observed["mode"] == "disabled"
        } else if args["minimum_interval_s"] == 65535 {
            true
        } else {
            observed["minimum_interval_s"] == args["minimum_interval_s"]
                && observed["maximum_interval_s"] == args["maximum_interval_s"]
                && (change_bytes == 0 || observed["change_raw"] == args["change_raw"])
        };
        if configuring && !matches {
            return Err(Failure::unknown(
                "reporting configuration readback differs from requested values; inspect the device configuration",
            ));
        }
        Ok(
            json!({"property":args["property"],"cluster":cluster,"attribute":attribute,"configuration":observed,"verified":true,"source":self.backend_name(),"binding":"unchanged"}),
        )
    }
}
fn number(args: &Value, key: &str, max: u64) -> Result<u64, Failure> {
    args[key]
        .as_u64()
        .filter(|n| *n <= max)
        .ok_or_else(|| Failure::rejected(format!("invalid {key}")))
}
fn readback(
    p: &zcl::Packet,
    attribute: u16,
    data_type: u8,
    change_bytes: usize,
) -> Result<Value, Failure> {
    let b = &p.payload;
    if p.frame_type != 0
        || p.command != 9
        || b.len() < 4
        || b[1] != 0
        || b[2..4] != attribute.to_le_bytes()
    {
        return Err(Failure::unknown("malformed reporting readback"));
    }
    if b[0] != 0 {
        if b.len() != 4 {
            return Err(Failure::unknown("malformed reporting error"));
        }
        return Err(Failure::rejected(format!(
            "reporting readback rejected: ZCL status 0x{:02x}",
            b[0]
        )));
    }
    if b.len() != 9 + change_bytes || b[4] != data_type {
        return Err(Failure::unknown(
            "reporting readback type or length mismatch",
        ));
    }
    let min = u16::from_le_bytes([b[5], b[6]]);
    let max = u16::from_le_bytes([b[7], b[8]]);
    if min == 65535 || (max != 0 && max != 65535 && min > max) {
        return Err(Failure::unknown("invalid reporting intervals in readback"));
    }
    let mut v = json!({"data_type":data_type,"minimum_interval_s":min,"maximum_interval_s":max,"mode":if max==65535{"disabled"}else if max==0{"change_only"}else{"periodic_and_change"}});
    if change_bytes > 0 {
        let mut n = [0; 8];
        n[..change_bytes].copy_from_slice(&b[9..]);
        let n = u64::from_le_bytes(n);
        if (data_type == 0x29 && n > 32767) || (change_bytes == 1 && n == 255) || n == 65535 {
            return Err(Failure::unknown("invalid reportable change in readback"));
        }
        v["change_raw"] = json!(n);
    }
    Ok(v)
}
