use super::{
    protocol::{Failure, Manager, NetworkSession, ZdoRequest},
    zcl,
};
use crate::radio::{Descriptor, Endpoint, InterviewAttribute, NodeDescriptor};
use anyhow::{Context, Result, bail};
use tokio::time::{Duration, Instant};
use uuid::Uuid;
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(5)
}
/// Bytes of ZCL frame (APS payload) a device is assumed to send in one unfragmented,
/// network-secured frame (docs/decisions.md, "Basic identity read").
const UNFRAGMENTED_ZCL: usize = 80;
/// The Basic identity reads in their order: manufacturer name and model identifier, which
/// identify the device, then software build, application version and date code. The largest
/// answer to each fits one unfragmented frame (checked below), since a device that does not
/// fragment leaves a longer answer unsent.
const IDENTITY_GROUPS: [&[u16]; 2] = [&[4, 5], &[0x4000, 1, 6]];
/// Wire bytes of a Basic attribute's largest value: a character string's length octet and its
/// ZCL maximum (32 octets for the manufacturer name and model identifier, 16 for the date
/// code and software build), one octet for the application version (uint8).
const fn largest_value(attribute: u16) -> usize {
    match attribute {
        4 | 5 => 33,
        6 | 0x4000 => 17,
        1 => 1,
        _ => panic!("no largest value for this Basic attribute"),
    }
}
/// Bytes of the largest Read Attributes Response to `attributes`: the ZCL header, then per
/// record the attribute identifier, status, data type and value.
const fn largest_answer(attributes: &[u16]) -> usize {
    let mut bytes = 3;
    let mut i = 0;
    while i < attributes.len() {
        bytes += 4 + largest_value(attributes[i]);
        i += 1;
    }
    bytes
}
const _: () = {
    let mut i = 0;
    while i < IDENTITY_GROUPS.len() {
        assert!(largest_answer(IDENTITY_GROUPS[i]) <= UNFRAGMENTED_ZCL);
        i += 1;
    }
};
fn word(p: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(
        p.get(offset..offset + 2)
            .context("truncated ZDO field")?
            .try_into()?,
    ))
}
/// Basic application (0x0001) and hardware (0x0003) versions of a Read Attributes Response,
/// as interview facts not already `known`; other attributes, other wire types and failed
/// records are skipped.
fn basic_versions(
    endpoint: u8,
    packet: &zcl::Packet,
    known: &[InterviewAttribute],
) -> Vec<InterviewAttribute> {
    let Ok(attributes) = zcl::typed_attributes(packet) else {
        return vec![];
    };
    let mut out: Vec<InterviewAttribute> = vec![];
    for (attribute, data_type, value) in attributes {
        if matches!(attribute, 1 | 3)
            && data_type == 0x20
            && let Some(value) = value.as_u64().filter(|v| *v <= 0xff)
            && !known
                .iter()
                .chain(&out)
                .any(|a| (a.endpoint, a.cluster, a.attribute) == (endpoint, 0, attribute))
        {
            out.push(InterviewAttribute {
                endpoint,
                cluster: 0,
                attribute,
                data_type,
                value: value as u32,
            });
        }
    }
    out
}
impl<T: NetworkSession> Manager<'_, T> {
    /// Read Basic `attributes` in one request. When the device leaves it unanswered or refuses
    /// it, read them one at a time, until one of those fails too or `expires` passes. Returns
    /// the Read Attributes Responses received and the failure that ended the reads.
    async fn read_basic(
        &self,
        address: u16,
        endpoint: u8,
        attributes: &[u16],
        expires: Instant,
        operation: Option<Uuid>,
    ) -> (Vec<zcl::Packet>, Option<Failure>) {
        let group = self
            .exchange(
                address,
                endpoint,
                0,
                |seq| zcl::read_request(seq, attributes),
                deadline().min(expires),
                operation,
            )
            .await;
        let failure = match group {
            Ok(packet) => return (vec![packet], None),
            Err(failure) => failure,
        };
        tracing::debug!(address, ?attributes, %failure, "reading Basic attributes one at a time");
        let mut packets = Vec::with_capacity(attributes.len());
        for attribute in attributes {
            if Instant::now() >= expires {
                return (packets, Some(failure));
            }
            let single = self
                .exchange(
                    address,
                    endpoint,
                    0,
                    |seq| zcl::read_request(seq, &[*attribute]),
                    deadline().min(expires),
                    operation,
                )
                .await;
            match single {
                Ok(packet) => packets.push(packet),
                Err(failure) => return (packets, Some(failure)),
            }
        }
        (packets, None)
    }
    pub async fn interview(&self, address: u16, ieee: String) -> Result<Descriptor> {
        self.interview_until(
            address,
            ieee,
            Instant::now() + Duration::from_secs(120),
            None,
        )
        .await
    }
    async fn interview_progress(
        &self,
        operation: Option<Uuid>,
        stage: &str,
        completed: u16,
        total: u16,
    ) {
        if let Some(id) = operation {
            // Progress is advisory. A saturated event queue must not extend the radio deadline.
            let _ = self.events().try_send(crate::radio::Event::Progress {
                id,
                progress: crate::model::Progress {
                    stage: stage.into(),
                    completed,
                    total,
                },
            });
        }
    }
    pub async fn interview_until(
        &self,
        address: u16,
        ieee: String,
        expires: Instant,
        operation: Option<Uuid>,
    ) -> Result<Descriptor> {
        // The node descriptor names the device's Zigbee stack revision. A device that does
        // not answer it still completes its interview with the revision unknown.
        self.interview_progress(operation, "node_descriptor", 0, 1)
            .await;
        let node = self
            .zdo_request(
                ZdoRequest {
                    ieee: None,
                    address,
                    cluster: 2,
                    payload: address.to_le_bytes().to_vec(),
                },
                deadline().min(expires),
            )
            .await
            .ok()
            .filter(|reply| reply.first() == Some(&0) && word(reply, 1).ok() == Some(address))
            .and_then(|reply| NodeDescriptor::parse(reply.get(3..)?));
        self.interview_progress(operation, "active_endpoints", 0, 1)
            .await;
        let active = self
            .zdo_request(
                ZdoRequest {
                    ieee: None,
                    address,
                    cluster: 5,
                    payload: address.to_le_bytes().to_vec(),
                },
                deadline().min(expires),
            )
            .await?;
        if active.len() < 4
            || active[0] != 0
            || word(&active, 1)? != address
            || active[3] == 0
            || active[3] > 32
            || active.len() != 4 + active[3] as usize
        {
            bail!("invalid active endpoint response");
        }
        let mut endpoints = Vec::new();
        let ids = &active[4..];
        let unique = ids.iter().collect::<std::collections::BTreeSet<_>>().len() == ids.len();
        if !unique || ids.iter().any(|id| *id == 0 || *id == 255) {
            bail!("invalid or duplicate endpoint");
        }
        // Application endpoints are 1-240 and make up the device. A router that is a Green
        // Power proxy also lists the Green Power endpoint 242, where proxies receive Green
        // Power commissioning and tunnel GPD frames to the sink; it is recognized as that and
        // left out of the device's application endpoints, which keep 242 for Green Power
        // devices themselves. Other reserved endpoints (241, 243-254) are left out too.
        if ids.contains(&crate::green_power::ENDPOINT) {
            tracing::debug!(address, "device lists the Green Power proxy endpoint");
        }
        let listed: Vec<u8> = ids
            .iter()
            .copied()
            .filter(|id| (1..=240).contains(id))
            .collect();
        if listed.is_empty() {
            bail!("device lists no application endpoint");
        }
        let total = listed.len() as u16 + 2;
        self.interview_progress(operation, "simple_descriptors", 1, total)
            .await;
        for id in &listed {
            let mut payload = address.to_le_bytes().to_vec();
            payload.push(*id);
            let reply = self
                .zdo_request(
                    ZdoRequest {
                        ieee: None,
                        address,
                        cluster: 4,
                        payload,
                    },
                    deadline().min(expires),
                )
                .await?;
            if reply.len() < 12
                || reply[0] != 0
                || word(&reply, 1)? != address
                || reply.len() != 4 + reply[3] as usize
                || reply[4] != *id
            {
                bail!("invalid simple descriptor");
            }
            let count = reply[10] as usize;
            if count > 64 || reply.len() < 12 + count * 2 {
                bail!("invalid input cluster count");
            }
            let input_clusters = (0..count)
                .map(|i| word(&reply, 11 + i * 2))
                .collect::<Result<Vec<_>>>()?;
            let offset = 11 + count * 2;
            let outputs = reply[offset] as usize;
            if outputs > 64 || reply.len() != offset + 1 + outputs * 2 {
                bail!("invalid output cluster count");
            }
            let output_clusters = (0..outputs)
                .map(|i| word(&reply, offset + 1 + i * 2))
                .collect::<Result<Vec<_>>>()?;
            endpoints.push(Endpoint {
                id: *id,
                profile_id: Some(word(&reply, 5)?),
                device_id: Some(word(&reply, 7)?),
                device_version: Some(reply[9] & 15),
                input_clusters,
                output_clusters,
            });
            self.interview_progress(
                operation,
                "simple_descriptors",
                endpoints.len() as u16 + 1,
                total,
            )
            .await;
        }
        endpoints.sort_by_key(|e| e.id);
        let primary = endpoints.remove(0);
        let mut descriptor = Descriptor::from(crate::radio::Description {
            ieee,
            manufacturer: crate::radio::UNKNOWN_MANUFACTURER.into(),
            model: crate::radio::UNIDENTIFIED_MODEL.into(),
            endpoint: primary.id,
            clusters: primary.input_clusters,
            profile_id: primary.profile_id,
            device_id: primary.device_id,
            device_version: primary.device_version,
            output_clusters: primary.output_clusters,
            firmware: None,
            identity_bytes: Default::default(),
            interview_attributes: vec![],
            additional_endpoints: endpoints,
            node,
        });
        let basic_endpoint = descriptor
            .endpoints()
            .iter()
            .find(|e| e.input_clusters.contains(&0))
            .map(|e| e.id);
        if let Some(endpoint) = basic_endpoint {
            self.interview_progress(operation, "basic_identity", total - 1, total)
                .await;
            let [identity, versions] = IDENTITY_GROUPS;
            let (mut packets, failure) = self
                .read_basic(address, endpoint, identity, expires, operation)
                .await;
            match failure {
                // An explicit retry must report a failed exchange instead of replacing known
                // identity with placeholders.
                Some(failure) if operation.is_some() => return Err(failure.into()),
                // Initial discovery may expose a partial standard device: without both
                // manufacturer and model its identity stays unknown (an incomplete
                // interview), and a device that did not answer is not asked for versions.
                Some(failure) => {
                    tracing::debug!(address, %failure, "Basic identity unanswered");
                    packets.clear();
                }
                // Versions and the date code are optional: what the device does not answer
                // stays unknown.
                None => {
                    let (answered, failure) = self
                        .read_basic(address, endpoint, versions, expires, operation)
                        .await;
                    if let Some(failure) = failure {
                        tracing::debug!(address, %failure, "Basic versions left unknown");
                    }
                    packets.extend(answered);
                }
            }
            for packet in &packets {
                descriptor
                    .identity_bytes
                    .extend(zcl::identity_bytes(packet)?);
                for (id, value) in zcl::attributes(packet)? {
                    if let Some(s) = value.as_str() {
                        if id == 4 {
                            descriptor.manufacturer = s.trim_end_matches('\0').into();
                        }
                        if id == 5 {
                            descriptor.model = s.trim_end_matches('\0').into();
                        }
                        if id == 0x4000 {
                            descriptor.firmware = Some(s.trim_end_matches('\0').into());
                        }
                    }
                }
                // The application version selects some upstream device definitions (polled
                // Tuya plugs, `crate::measurement::poll`).
                for (id, kind, value) in zcl::typed_attributes(packet)? {
                    if id == 1
                        && kind == 0x20
                        && let Some(value) = value.as_u64().filter(|v| *v <= 0xff)
                    {
                        descriptor
                            .interview_attributes
                            .push(crate::radio::InterviewAttribute {
                                endpoint,
                                cluster: 0,
                                attribute: 1,
                                data_type: 0x20,
                                value: value as u32,
                            });
                    }
                }
            }
            // Tuya firmware starts reporting after the Basic read upstream sends in one
            // request (`crate::tuya::MAGIC_ATTRIBUTES`). The hardware version is read too
            // where a fingerprint needs it to select among definitions. Unsupported
            // attributes and an unanswered read are tolerated.
            if crate::tuya::is_tuya(&descriptor.manufacturer, &descriptor.model) {
                let mut reads = vec![&crate::tuya::MAGIC_ATTRIBUTES[..]];
                if crate::tuya::needs_hardware_version(&descriptor.manufacturer, &descriptor.model)
                {
                    reads.push(&[3]);
                }
                for attributes in reads {
                    let response = self
                        .exchange(
                            address,
                            endpoint,
                            0,
                            |seq| zcl::read_request(seq, attributes),
                            deadline().min(expires),
                            operation,
                        )
                        .await;
                    match response {
                        Ok(packet) => {
                            let known = &descriptor.interview_attributes;
                            let facts = basic_versions(endpoint, &packet, known);
                            descriptor.interview_attributes.extend(facts);
                        }
                        Err(error) => {
                            tracing::debug!(address, %error, "Tuya Basic read unanswered");
                        }
                    }
                }
            }
        }
        // Cluster presence alone does not establish optional color modes. Probe
        // static capability/range facts only for recognized standard endpoints.
        for endpoint in descriptor.endpoints().iter().filter(|e| {
            matches!(e.profile_id, Some(0x0104 | 0xc05e)) && e.input_clusters.contains(&0x0300)
        }) {
            self.interview_progress(operation, "capability_attributes", total - 1, total)
                .await;
            let response = self
                .exchange(
                    address,
                    endpoint.id,
                    0x0300,
                    |seq| zcl::read_request(seq, &[0x400a, 0x400b, 0x400c]),
                    deadline().min(expires),
                    operation,
                )
                .await;
            let packet = match response {
                Ok(packet) => packet,
                Err(error) if operation.is_some() => return Err(error.into()),
                Err(_) => continue,
            };
            for (attribute, data_type, value) in zcl::typed_attributes(&packet)? {
                let expected = match attribute {
                    0x400a => 0x19,
                    0x400b | 0x400c => 0x21,
                    _ => continue,
                };
                if data_type != expected || value.as_u64().is_none_or(|value| value > 65535) {
                    if operation.is_some() {
                        bail!("capability attribute has the wrong wire type");
                    }
                    continue;
                }
                let value = value.as_u64().unwrap();
                descriptor
                    .interview_attributes
                    .push(crate::radio::InterviewAttribute {
                        endpoint: endpoint.id,
                        cluster: 0x0300,
                        attribute,
                        data_type,
                        value: value as u32,
                    });
            }
        }
        // StartUpOnOff is optional: only a device that answers it gets the power-on setting
        // (`crate::zcl_semantic::SETTINGS`). An unanswered or refused read leaves it out.
        for endpoint in descriptor.endpoints().iter().filter(|e| {
            matches!(e.profile_id, Some(0x0104 | 0xc05e)) && e.input_clusters.contains(&0x0006)
        }) {
            let attribute = crate::zcl_semantic::START_UP_ON_OFF;
            let Ok(packet) = self
                .exchange(
                    address,
                    endpoint.id,
                    0x0006,
                    |seq| zcl::read_request(seq, &[attribute]),
                    deadline().min(expires),
                    operation,
                )
                .await
            else {
                continue;
            };
            for (id, data_type, value) in zcl::typed_attributes(&packet)? {
                if id == attribute
                    && data_type == 0x30
                    && let Some(value) = value.as_u64().filter(|v| *v <= 0xff)
                {
                    descriptor
                        .interview_attributes
                        .push(crate::radio::InterviewAttribute {
                            endpoint: endpoint.id,
                            cluster: 0x0006,
                            attribute,
                            data_type,
                            value: value as u32,
                        });
                }
            }
        }
        if Instant::now() >= expires {
            bail!("device interview deadline elapsed");
        }
        if !descriptor.validate() {
            bail!("invalid interviewed descriptor");
        }
        self.interview_progress(operation, "complete", total, total)
            .await;
        Ok(descriptor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_reads_fit_one_unfragmented_frame_where_one_read_of_all_did_not() {
        // Manufacturer name and model identifier at 32 characters each: 3 + 2 x 37 bytes.
        assert_eq!(largest_answer(IDENTITY_GROUPS[0]), 77);
        // Software build and date code at 16 characters, the application version in one.
        assert_eq!(largest_answer(IDENTITY_GROUPS[1]), 50);
        // The single read of all five could need 124 bytes.
        let single = largest_answer(&[4, 5, 0x4000, 1, 6]);
        assert_eq!(single, 124);
        assert!(single > UNFRAGMENTED_ZCL);
        // Manufacturer and model come first; every identity attribute a description keeps
        // is read in one of the groups.
        assert_eq!(IDENTITY_GROUPS[0], [4, 5]);
        for attribute in crate::radio::IDENTITY_ATTRIBUTES {
            assert!(
                IDENTITY_GROUPS.iter().any(|g| g.contains(&attribute)),
                "{attribute:#06x}"
            );
        }
    }

    #[test]
    fn tuya_basic_reads_keep_the_application_and_hardware_versions() {
        // The upstream request: manufacturer name, ZCL version, application version, model,
        // power source and attribute reporting status in one Read Attributes command.
        assert_eq!(
            zcl::read_request(9, &crate::tuya::MAGIC_ATTRIBUTES),
            [0x10, 9, 0, 4, 0, 0, 0, 1, 0, 5, 0, 7, 0, 0xfe, 0xff]
        );
        // Response: manufacturer name unsupported, ZCL version 3, application version 74,
        // hardware version 1, attribute reporting status unsupported.
        let packet = zcl::parse(&[
            0x18, 1, 0x01, 4, 0, 0x86, 0, 0, 0, 0x20, 3, 1, 0, 0, 0x20, 74, 3, 0, 0, 0x20, 1, 0xfe,
            0xff, 0x86,
        ])
        .unwrap();
        let fact = |attribute, value| InterviewAttribute {
            endpoint: 2,
            cluster: 0,
            attribute,
            data_type: 0x20,
            value,
        };
        assert_eq!(basic_versions(2, &packet, &[]), [fact(1, 74), fact(3, 1)]);
        // A version the identity read already recorded is kept once.
        assert_eq!(basic_versions(2, &packet, &[fact(1, 74)]), [fact(3, 1)]);
        // Another wire type is not a version.
        let packet = zcl::parse(&[0x18, 1, 0x01, 1, 0, 0, 0x21, 74, 0]).unwrap();
        assert!(basic_versions(1, &packet, &[]).is_empty());
    }
}
