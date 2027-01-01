use super::{
    protocol::{Failure, Manager as Session, NetworkSession, ZdoRequest},
    reconcile::Check,
};
use crate::radio::{Command, Event};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn ieee(value: &Value) -> Result<[u8; 8], Failure> {
    let text = value
        .as_str()
        .filter(|s| s.len() == 18 && s.starts_with("0x"))
        .ok_or_else(|| Failure::rejected("invalid binding IEEE address"))?;
    Ok(u64::from_str_radix(&text[2..], 16)
        .map_err(Failure::rejected)?
        .to_le_bytes())
}
fn endpoint(value: &Value) -> Result<u8, Failure> {
    value
        .as_u64()
        .filter(|v| (1..=240).contains(v))
        .map(|v| v as u8)
        .ok_or_else(|| Failure::rejected("invalid binding endpoint"))
}
impl<T: NetworkSession> Session<'_, T> {
    /// The device's binding table, read page by page with Mgmt_Bind_req; the device's
    /// refusal keeps its ZDO status.
    pub(super) async fn binding_table(
        &self,
        address: u16,
        command: &Command,
        check: &mut Check,
    ) -> Result<BTreeSet<Vec<u8>>, Failure> {
        let mut index = 0usize;
        let mut total = None;
        let mut entries = BTreeSet::new();
        for _ in 0..256 {
            let request = ZdoRequest {
                ieee: None,
                address,
                cluster: 0x33,
                payload: vec![index as u8],
            };
            let response = self
                .ask(check, self.zdo_request(request, command.deadline))
                .await?;
            let p = &response;
            if p.len() < 4
                || p[2] as usize != index
                || index + p[3] as usize > p[1] as usize
                || total.is_some_and(|n| n != p[1])
            {
                return Err(Failure::unknown("inconsistent binding table pagination"));
            }
            total = Some(p[1]);
            let count = p[3] as usize;
            let mut offset = 4;
            for _ in 0..count {
                let mode = p
                    .get(offset + 11)
                    .ok_or_else(|| Failure::unknown("truncated binding entry"))?;
                let length = match mode {
                    1 => 14,
                    3 => 21,
                    _ => return Err(Failure::unknown("unsupported binding address mode")),
                };
                let entry = p
                    .get(offset..offset + length)
                    .ok_or_else(|| Failure::unknown("truncated binding destination"))?;
                if !entries.insert(entry.to_vec()) {
                    return Err(Failure::unknown("duplicate binding table entry"));
                }
                offset += length;
            }
            if offset != p.len() {
                return Err(Failure::unknown("trailing binding table data"));
            }
            index += count;
            if index == p[1] as usize {
                return Ok(entries);
            }
            if count == 0 {
                return Err(Failure::unknown(
                    "binding table pagination made no progress",
                ));
            }
        }
        Err(Failure::unknown("binding table page budget exhausted"))
    }
    /// The source device's address and the binding table entry `args` describe (`source`
    /// IEEE and endpoint, `cluster`, `destination`), checked against the source's endpoint.
    pub(super) fn binding_entry(&self, args: &Value) -> Result<(u16, Vec<u8>), Failure> {
        let source = &args["source"];
        let source_endpoint = endpoint(&source["endpoint"])?;
        let source_ieee = ieee(&source["ieee"])?;
        let (address, descriptor) = self.device(source["ieee"].as_str().unwrap())?;
        let cluster = args["cluster"]
            .as_u64()
            .filter(|v| *v <= 65535)
            .ok_or_else(|| Failure::rejected("invalid binding cluster"))?
            as u16;
        if !descriptor.endpoints().iter().any(|e| {
            e.id == source_endpoint
                && (e.input_clusters.contains(&cluster) || e.output_clusters.contains(&cluster))
        }) {
            return Err(Failure::rejected(
                "binding cluster is absent from source endpoint",
            ));
        }
        let mut entry = source_ieee.to_vec();
        entry.push(source_endpoint);
        entry.extend(cluster.to_le_bytes());
        let destination = &args["destination"];
        match destination["kind"].as_str() {
            Some("device") => {
                entry.push(3);
                entry.extend(ieee(&destination["ieee"])?);
                entry.push(endpoint(&destination["endpoint"])?);
            }
            Some("group") => {
                let group = destination["zigbee_group_id"]
                    .as_u64()
                    .filter(|v| (1..=0xfff7).contains(v))
                    .ok_or_else(|| Failure::rejected("invalid binding group"))?
                    as u16;
                entry.push(1);
                entry.extend(group.to_le_bytes());
            }
            _ => return Err(Failure::rejected("invalid binding destination")),
        }
        Ok((address, entry))
    }
    /// Bind (`present`) or unbind one table entry of the device at `address`; the device's
    /// refusal keeps its ZDO status.
    pub(super) async fn change_binding(
        &self,
        address: u16,
        entry: &[u8],
        present: bool,
        command: &Command,
        check: &mut Check,
    ) -> Result<(), Failure> {
        let request = ZdoRequest {
            ieee: None,
            address,
            cluster: if present { 0x21 } else { 0x22 },
            payload: entry.to_vec(),
        };
        self.ask(check, self.zdo_request(request, command.deadline))
            .await?;
        Ok(())
    }
    /// The bindings of one source against wanted entries, as `group.remove` with `detach`
    /// unbinds them: one table read, Bind or Unbind for each entry not as wanted, and one
    /// readback. Each entry is `binding_id`, `source`, `cluster`, `destination` and
    /// `present`.
    pub(super) async fn reconcile_bindings(
        &self,
        entries: &[Value],
        command: &Command,
    ) -> Vec<Value> {
        let outcome = |entry: &Value, status: &str, evidence: &str| json!({"binding_id":entry["binding_id"],"status":status,"evidence":evidence});
        let mut planned = vec![];
        let mut outcomes = vec![None; entries.len()];
        for (index, entry) in entries.iter().enumerate() {
            match self.binding_entry(entry) {
                Ok(found) => planned.push((index, found)),
                Err(error) => {
                    outcomes[index] = Some(outcome(entry, "failed", &error.message));
                }
            }
        }
        if let Some(&(_, (address, _))) = planned.first() {
            let mut check = Check::default();
            let checked = async {
                let mut table = self
                    .binding_table(address, command, &mut check)
                    .await
                    .map_err(Failure::unknown)?;
                let mut changed = BTreeSet::new();
                for (index, (_, entry)) in &planned {
                    let present = entries[*index]["present"] == true;
                    if table.contains(entry) != present {
                        self.change_binding(address, entry, present, command, &mut check)
                            .await
                            .map_err(Failure::unknown)?;
                        changed.insert(*index);
                    }
                }
                if !changed.is_empty() {
                    table = self
                        .binding_table(address, command, &mut check)
                        .await
                        .map_err(Failure::unknown)?;
                }
                Ok::<_, Failure>((table, changed))
            }
            .await;
            for (index, (_, entry)) in &planned {
                let source = &entries[*index];
                outcomes[*index] = Some(match &checked {
                    Ok((table, changed)) => {
                        let held = table.contains(entry) == (source["present"] == true);
                        let status = match (held, changed.contains(index)) {
                            (true, false) => "confirmed",
                            (true, true) => "reapplied",
                            (false, _) => "failed",
                        };
                        outcome(source, status, "ZDO binding table readback")
                    }
                    Err(error) => outcome(
                        source,
                        if error.uncertain { "unknown" } else { "failed" },
                        &error.message,
                    ),
                });
            }
        }
        outcomes.into_iter().flatten().collect()
    }
    pub(super) async fn binding_command(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let (address, entry) = self.binding_entry(args)?;
        let mut check = Check::default();
        let mut table = self
            .binding_table(address, command, &mut check)
            .await
            .map_err(Failure::unknown)?;
        self.events()
            .send(Event::Transmitted {
                id: command.id,
                network: self.network_id(),
            })
            .await
            .map_err(Failure::unknown)?;
        let desired = command.request.action != "binding.remove";
        if command.request.action != "binding.read" && table.contains(&entry) != desired {
            self.change_binding(address, &entry, desired, command, &mut check)
                .await
                .map_err(Failure::unknown)?;
            table = self
                .binding_table(address, command, &mut check)
                .await
                .map_err(Failure::unknown)?;
        }
        Ok(
            json!({"binding":args,"present":table.contains(&entry),"verified":true,"source":self.backend_name(),"evidence":"ZDO binding table readback"}),
        )
    }
}
