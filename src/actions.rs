//! Shared action contracts. Definitions are allocated once, never per device/report.
use crate::{model::*, permissions::Policy};
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::OnceLock;
use uuid::Uuid;

#[derive(Serialize)]
pub struct Definition {
    pub action: &'static str,
    pub summary: &'static str,
    pub target_kinds: &'static [&'static str],
    pub arguments: Schema,
    pub permission: &'static str,
    pub idempotent: bool,
    pub timeout_max_ms: u64,
    pub revision_required: bool,
    /// The action can permanently remove, replace, erase or move a network, a coordinator's
    /// contents or a device record; clients ask their user before sending it. Scopes alone
    /// authorize it.
    pub dangerous: bool,
    pub evidence: &'static [&'static str],
}
/// An action's argument schema, kept as its compact JSON text: a definition holds it for the
/// life of the process, and the tree is needed only to check or describe one request. It
/// serializes as the schema itself.
#[derive(Serialize)]
#[serde(transparent)]
pub struct Schema(Box<serde_json::value::RawValue>);
impl Schema {
    /// The schema as a tree.
    pub fn value(&self) -> Value {
        serde_json::from_str(self.0.get()).expect("action schemas are generated JSON")
    }
}
impl From<Value> for Schema {
    fn from(value: Value) -> Self {
        Self(serde_json::value::to_raw_value(&value).expect("a JSON value encodes"))
    }
}
/// Actions that [`Definition::dangerous`] marks. For `network.create` and `network.recover` the
/// erase, replace, partial-restore, firmware-change and radio-adoption forms are the reason;
/// a key rotation leaves devices that miss the new key unable to talk to the network;
/// Touchlink resets return devices outside the network to factory new.
pub const DANGEROUS: &[&str] = &[
    "network.create",
    crate::formation::RESET,
    "network.recover",
    "network.failover",
    "network.move_back",
    "network.remove",
    "network.channel.set",
    "network.key.rotate",
    "backup.restore",
    crate::coordinator_recovery::IMPORT,
    "catalog.rollback",
    "device.leave",
    "device.forget",
    "device.replace",
    crate::touchlink::RESET,
    crate::touchlink::HUE_RESET,
];
pub fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
pub fn uuid_schema() -> Value {
    json!({"type":"string","format":"uuid","maxLength":36})
}
pub fn definitions() -> &'static [Definition] {
    static DEFINITIONS: OnceLock<Vec<Definition>> = OnceLock::new();
    DEFINITIONS.get_or_init(|| {
        let empty=object(json!({}),&[]);
        let switch=object(json!({"on":{"type":"boolean"}}),&["on"]);
        let members=json!({"type":"array","maxItems":32,"uniqueItems":true,"items":uuid_schema()});
        let name=json!({"type":"string","minLength":1,"maxLength":128});
        let scene_values=json!({"type":"array","minItems":1,"maxItems":32,"items":object(json!({"component_id":uuid_schema(),"values":crate::scene_values::schema()}),&["component_id","values"])});
        let scene=json!({"oneOf":[
            object(json!({"name":name,"execution":{"const":"host"},"values":scene_values}),&["name","execution","values"]),
            object(json!({"name":name,"execution":{"const":"device"},"values":scene_values,"group_id":uuid_schema(),"zigbee_scene_id":{"type":"integer","minimum":0,"maximum":255}}),&["name","execution","values","group_id","zigbee_scene_id"]),
            object(json!({"name":name,"execution":{"const":"device"},"capture":{"const":true},"group_id":uuid_schema(),"zigbee_scene_id":{"type":"integer","minimum":0,"maximum":255}}),&["name","execution","capture","group_id","zigbee_scene_id"])
        ]});
        let property=json!({"type":"string","minLength":1,"maxLength":64});
        // Devices a snapshot cannot restore completely, named to accept a partial restore.
        let restore=object(json!({"accept_incomplete_devices":{"type":"array","minItems":1,"maxItems":256,"uniqueItems":true,"items":{"type":"string","format":"hex64","maxLength":18}}}),&[]);
        // A recovery may also accept restoring onto other coordinator firmware, naming both.
        let firmware=json!({"type":"string","minLength":1,"maxLength":128});
        // A host-stack network may also move to another radio co-processor, named by its address.
        let recover=object(json!({"source_retired":{"type":"boolean"},"accept_incomplete_devices":{"type":"array","minItems":1,"maxItems":256,"uniqueItems":true,"items":{"type":"string","format":"hex64","maxLength":18}},"accept_firmware_change":object(json!({"from":firmware,"to":firmware}),&["from","to"]),"adopt_radio":{"type":"string","format":"hex64","minLength":18,"maxLength":18},"replace_network":{"type":"string","format":"uuid","maxLength":36},"erase_other_network":object(json!({"coordinator_ieee":{"type":"string","format":"hex64","minLength":18,"maxLength":18},"extended_pan_id":{"type":"string","format":"hex64","minLength":18,"maxLength":18},"pan_id":{"type":"integer","minimum":0,"maximum":65535}}),&["coordinator_ieee","extended_pan_id","pan_id"])}),&[]);
        let mut items=vec![];
        let mut add=|action,summary,target_kinds,arguments:Value,permission,idempotent,revision_required,evidence|items.push(Definition{action,summary,target_kinds,arguments:arguments.into(),permission,idempotent,timeout_max_ms:120_000,revision_required,dangerous:DANGEROUS.contains(&action),evidence});
        add("network.create","Create on a blank coordinator, or with erase_existing on one that holds another network, which is erased, or reconcile a retained creation plan; replace_network starts a fresh network for a network whose devices must then pair again, on a blank radio or with erase_existing on one that holds another network, and ends an unresolved restore of the network", &["network"],object(json!({"channel":{"type":"integer","minimum":11,"maximum":26},"pan_id":{"type":"integer","minimum":0,"maximum":65534},"extended_pan_id":{"type":"string","format":"hex64","minLength":18,"maxLength":18},"erase_existing":{"type":"boolean"},"replace_network":{"type":"boolean"}}),&["channel"]),"network.manage",true,true,&["durable_local_commit","coordinator_formation_readback"]);
        add(crate::formation::RESET,"Start this stopped network over: the network its coordinator holds, which must be this one, is erased, the private coordinator snapshots are deleted and a fresh network with a new key is created on the coordinator; devices keep their records as left and pair again, bindings and scenes are removed and groups lose their members. channel defaults to the network's current channel; pan_id and extended_pan_id are generated when left out", &["network"],object(json!({"channel":{"type":"integer","minimum":11,"maximum":26},"pan_id":{"type":"integer","minimum":0,"maximum":65534},"extended_pan_id":{"type":"string","format":"hex64","minLength":18,"maxLength":18}}),&[]),"network.manage",true,true,&["durable_local_commit","coordinator_formation_readback"]);
        add(crate::network_attach::ACTION,"Take over the Zigbee network this stopped network's coordinator already holds: its coordinator address, PAN ID, extended PAN ID, channel and firmware are read without writing to the radio and recorded as this network's; check_only only reports what the coordinator holds", &["network"],object(json!({"check_only":{"type":"boolean"}}),&[]),"network.manage",true,true,&["coordinator_identity_readback","durable_local_commit"]);
        add("network.recover","Recover an owned coordinator from its private checkpoint or reconcile an interrupted restore; source_retired (the network's previous radio no longer transmits) restores a checkpoint captured while the network ran, or one it ran on after, with every outgoing counter raised by the time since the capture; accept_firmware_change restores onto other EmberZNet, Z-Stack, deCONZ or ESPZB firmware, or moves the network onto a radio of another type; adopt_radio lets a radio with another address take the network, keeping its coordinator address; replace_network names the stopped network of this gateway whose copy the radio holds, which is erased first (its own checkpoint keeps it), so two networks exchange radios or a network takes another's radio; erase_other_network names, as the radio reports it, a Zigbee network the radio holds that no network of this gateway owns, which is erased first and not kept", &["network"],recover,"backup.manage",true,true,&["durable_local_commit","coordinator_security_readback"]);
        add("network.failover","Move a stopped or unreachable network onto its backup radio from the latest snapshot", &["network"],restore.clone(),"backup.manage",true,true,&["durable_local_commit","coordinator_security_readback"]);
        add("network.move_back","Move a stopped network from its backup radio back to its main radio", &["network"],restore.clone(),"backup.manage",true,true,&["durable_local_commit","coordinator_security_readback"]);
        add("network.backup","Save a small private coordinator snapshot without interrupting a ready network", &["network"],empty.clone(),"backup.manage",true,true,&["durable_local_commit"]);
        add("backup.restore","Restore an uploaded encrypted gateway archive into this stopped, empty network, or with replace_records into this same network in place of its records; check_only reports the destination checks (network, capacity, installed catalog, coordinator state) without restoring", &["network"],object(json!({"artifact_id":uuid_schema(),"source_retired":{"type":"boolean"},"replace_records":{"type":"boolean"},"check_only":{"type":"boolean"}}),&["artifact_id"]),"backup.manage",true,true,&["durable_local_commit"]);
        // The input is an uploaded file (a coordinator backup, or a ZIP archive of a
        // Zigbee2MQTT data directory) or a Zigbee2MQTT data directory on the gateway host.
        let import_flags=json!({"source_retired":{"type":"boolean"},"check_only":{"type":"boolean"}});
        let import_input=|name:&str,schema:Value|{let mut properties=import_flags.clone();properties[name]=schema;object(properties,&[name])};
        add(crate::coordinator_recovery::IMPORT,"Import into this stopped network without a coordinator identity or devices a coordinator backup written by Zigbee2MQTT, ZHA or zigpy, or a Zigbee2MQTT data directory with its devices' interviews, names, groups and reporting (artifact_id of an uploaded backup or ZIP archive, or path of the directory on the gateway host, which also needs configuration.manage): a radio that holds the network is adopted as it is, a blank radio takes the network; check_only reports what the import would do", &["network"],json!({"oneOf":[import_input("artifact_id",uuid_schema()),import_input("path",json!({"type":"string","minLength":1,"maxLength":4096}))]}),"backup.manage",true,true,&["durable_local_commit","coordinator_security_readback"]);
        // Home Assistant's registries: an uploaded ZIP archive of its .storage folder, or that
        // folder (or the configuration folder holding it) on the gateway host.
        let identities_input=|name:&str,schema:Value|{let mut properties=json!({"check_only":{"type":"boolean"}});properties[name]=schema;object(properties,&[name])};
        add(crate::identity_map::ACTION,"Import what Home Assistant's registries (core.entity_registry, core.device_registry and core.area_registry) say about this network's ZHA devices, from artifact_id of an uploaded ZIP archive of Home Assistant's .storage folder or path of that folder or the configuration folder holding it on the gateway host (which also needs configuration.manage): MQTT discovery then gives each device's entities the entity IDs ZHA gave them and suggests its area, and a device without a name of its own takes the name a person gave it in Home Assistant; this network's earlier ZHA identities are replaced; check_only reports what the import would do", &["network"],json!({"oneOf":[identities_input("artifact_id",uuid_schema()),identities_input("path",json!({"type":"string","minLength":1,"maxLength":4096}))]}),"backup.manage",true,true,&["durable_local_commit"]);
        add("network.backup.export","Export a stopped network to an encrypted backup artifact: the gateway archive, or with format open_coordinator_backup only the coordinator, as the Open Coordinator Backup file Zigbee2MQTT and ZHA import, with its counters at their established bound", &["network"],object(json!({"recipients":{"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,"items":{"type":"string","minLength":1,"maxLength":128}},"format":{"enum":["zeesm",crate::backup_export::OPEN_FORMAT]}}),&[]),"backup.manage",true,true,&["durable_local_commit"]);
        add("catalog.activate","Activate a retained catalog and preserve a rollback point", &["service"],object(json!({"generation_id":uuid_schema()}),&["generation_id"]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("catalog.rollback","Restore the previous catalog and assignments", &["service"],object(json!({}),&[]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("catalog.install","Verify and retain a catalog generation without activating it", &["service"],object(json!({"artifact_id":uuid_schema(),"target":{"type":"string","minLength":1,"maxLength":192}}),&["artifact_id","target"]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("configuration.network.set","Validate and save one coordinator configuration",&["service"],object(json!({"network":crate::network_configuration::schema()}),&["network"]),"configuration.manage",true,true,&["durable_local_commit"]);
        add("configuration.networks.set","Save network definitions, coordinator registry and assignments together",&["service"],object(json!({"settings":crate::network_configuration::batch_schema()}),&["settings"]),"configuration.manage",true,true,&["durable_local_commit"]);
        add("configuration.connectors.set","Save MQTT, MCP and ZHA connector settings; they apply without a restart",&["service"],object(json!({"settings":crate::connector_settings::schema()}),&["settings"]),"configuration.manage",true,true,&["durable_local_commit"]);
        add("configuration.apply","Validate and activate gateway configuration", &["service"],object(json!({"document":{"type":"string","minLength":1,"maxLength":65536}}),&["document"]),"configuration.manage",true,true,&["durable_local_commit"]);
        add("switch.set","Set an endpoint's on/off value", &["component"],switch.clone(),"control",true,false,&["protocol_response","observed_state"]);
        add("switch.toggle","Toggle an endpoint once; interrupted outcomes may be unknown", &["component"],empty.clone(),"control",false,false,&["protocol_response","observed_state"]);
        let level=object(json!({"level":{"type":"integer","minimum":0,"maximum":254},"transition_ms":{"type":"integer","minimum":0,"maximum":6553400},"with_on_off":{"type":"boolean"},"execute_if_off":{"type":"boolean"}}),&["level"]);
        add("level.set","Set a level with an explicit optional on/off effect",&["component"],level.clone(),"control",true,false,&["protocol_response","observed_state"]);
        for (action, summary) in [("color.xy.set", "Set XY color coordinates"), ("color.hs.set", "Set hue and saturation"), ("color.temperature.set", "Set color temperature within interviewed physical limits")] {
            add(action, summary, &["component"], crate::color::arguments(action), "control", true, false, &["protocol_response", "observed_state"]);
        }
        add("reporting.configure","Configure reporting and verify device readback",&["component"],object(json!({"property":property,"minimum_interval_s":{"type":"integer","minimum":0,"maximum":65535},"maximum_interval_s":{"type":"integer","minimum":0,"maximum":65535},"change_raw":{"type":"integer","minimum":0,"maximum":65534}}),&["property","minimum_interval_s","maximum_interval_s"]),"network.manage",true,true,&["protocol_response"]);
        add("reporting.read","Read device reporting configuration",&["component"],object(json!({"property":property}),&["property"]),"read",true,false,&["protocol_response"]);
        add("zcl.read","Read standard cluster attributes; all scalar attributes when none are named",&["component"],object(json!({"attributes":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"string","maxLength":64}}}),&[]),"read",true,false,&["protocol_response","observed_state"]);
        add("zcl.write","Write one standard cluster attribute and check the device's write response",&["component"],object(json!({"attribute":{"type":"string","maxLength":64},"value":{"oneOf":[{"type":"boolean"},{"type":"number"},{"type":"string","maxLength":254}]}}),&["attribute","value"]),"control",true,false,&["protocol_response"]);
        add("zcl.command","Send one standard cluster command with typed arguments",&["component"],object(json!({"command":{"type":"string","maxLength":64},"arguments":{"type":"object","additionalProperties":{"oneOf":[{"type":"boolean"},{"type":"number"},{"type":"string","maxLength":254}]}}}),&["command"]),"control",false,false,&["protocol_response"]);
        add("device.read","Read supported attributes on this endpoint", &["component"],empty.clone(),"read",true,false,&["protocol_response","observed_state"]);
        add("device.refresh","Read the current values of every interviewed endpoint of the device, one read per cluster, as after a power cut or an outage; at most once every 10 seconds per device",&["resource"],empty.clone(),"read",true,false,&["protocol_response","observed_state"]);
        add("device.interview","Repeat endpoint and identity discovery and set the device up again; keep (default true) retains its name, groups, bindings, scenes and settings, false starts it from scratch",&["resource"],object(json!({"keep":{"type":"boolean"}}),&[]),"network.manage",true,true,&["protocol_response"]);
        add("device.rename","Rename a device without changing exposure or gateway configuration",&["resource"],object(json!({"name":name}),&["name"]),"network.manage",true,true,&["durable_local_commit"]);
        add("device.exposure","Choose which Home Assistant integration presents a device, without changing its name or gateway configuration",&["resource"],object(json!({"ha_exposure":{"enum":["none","mqtt","zha"]}}),&["ha_exposure"]),"network.manage",true,true,&["durable_local_commit"]);
        let own=|schema:Value|json!({"oneOf":[schema,{"const":null}]});
        add("device.availability.set","Choose how this device's availability is checked: tracked (false: silence never makes it offline), timeout_seconds (60-604800, the silence after which it is offline) and ping (read it before it times out); null returns a setting to the gateway's and a setting left out stays",&["resource"],
            object(json!({"tracked":own(json!({"type":"boolean"})),"timeout_seconds":own(json!({"type":"integer","minimum":*crate::availability::DEVICE_TIMEOUT_SECONDS.start(),"maximum":*crate::availability::DEVICE_TIMEOUT_SECONDS.end()})),"ping":own(json!({"type":"boolean"}))}),&[]),"network.manage",true,true,&["durable_local_commit"]);
        add("device.leave","Request network departure; retain the local device record",&["resource"],object(json!({"rejoin":{"type":"boolean"},"remove_children":{"type":"boolean"}}),&[]),"network.manage",false,true,&["protocol_response"]);
        add("device.identify","Make the device blink or beep so it can be found; it stops after identify_time seconds (default 10; 0 stops)",&["resource"],object(json!({"identify_time":{"type":"integer","minimum":0,"maximum":60}}),&[]),"control",true,false,&["protocol_response"]);
        add("device.forget","Delete local device state and suppress rediscovery until explicitly restored",&["resource"],object(json!({"detach":{"type":"boolean"}}),&["detach"]),"network.manage",true,true,&["durable_local_commit"]);
        add("device.restore_record","Restore a removed device's stable identity and settings, awaiting fresh interview",&["resource"],empty.clone(),"network.manage",true,true,&["durable_local_commit"]);
        for action in ["network.start", "network.stop", "network.restart"] {
            add(action,"Control this coordinator session independently",&["network"],empty.clone(),"network.manage",true,true,&["durable_local_commit","coordinator_ready"]);
        }
        add("network.remove","Delete this stopped network's devices, settings and history from the gateway; the radio is not changed",&["network"],object(json!({"keep_backups":{"type":"boolean"}}),&[]),"configuration.manage",true,true,&["durable_local_commit"]);
        add("network.settings.set","Change this network's own settings that name no host path, file or endpoint: name, autostart, recovery, reconnect, reconnect_limit_seconds, transmit_power_dbm (network stopped; drivers that manage it) and logging; a setting left out stays and null clears the transmit power or log level",&["network"],crate::network_settings::schema(),"network.manage",true,true,&["durable_local_commit"]);
        add("network.load","Load a network saved on disk without starting it, to change its settings; it is saved to disk again after it has been stopped and idle for five minutes",&["network"],empty.clone(),"network.manage",true,true,&["durable_local_commit"]);
        add("network.channel.set","Move the network to another 2.4 GHz channel and verify the coordinator readback", &["network"],object(json!({"channel":{"type":"integer","minimum":11,"maximum":26}}),&["channel"]),"network.manage",true,true,&["protocol_response"]);
        add("network.key.rotate","Replace the network key: send a new random key to every device (under its own link key, or with broadcast in one frame under the current network key), announce the switch and switch; the previous key stays accepted from devices that have not switched yet",&["network"],object(json!({"broadcast":{"type":"boolean"}}),&[]),"network.manage",false,true,&["durable_local_commit"]);
        add(crate::channel_scan::ACTION,"Measure radio energy on channels 11 to 26 and advise a channel; a running network leaves its channel during the scan", &["network"],object(json!({"duration":{"type":"integer","minimum":1,"maximum":crate::channel_scan::MAX_DURATION}}),&[]),"network.manage",true,false,&["protocol_response"]);
        // Touchlink: an IEEE address and channel a scan reported, Hue serials as printed.
        let touchlink_ieee=json!({"type":"string","format":"hex64","minLength":18,"maxLength":18});
        let touchlink_channel=json!({"type":"integer","minimum":11,"maximum":26});
        add(crate::touchlink::SCAN,"Look for Touchlink devices (lights, plugs and remotes) on channels 11 to 26; the coordinator leaves its channel for about ten seconds",&["network"],empty.clone(),"network.manage",true,false,&["protocol_response"]);
        add(crate::touchlink::IDENTIFY,"Make a Touchlink device a scan found blink or beep; duration in seconds (default 10, 0 stops)",&["network"],object(json!({"ieee":touchlink_ieee.clone(),"channel":touchlink_channel.clone(),"duration":{"type":"integer","minimum":0,"maximum":60}}),&["ieee","channel"]),"network.manage",true,false,&["protocol_response"]);
        add(crate::touchlink::RESET,"Reset a Touchlink device to factory new, so it leaves its network: the device named by ieee and channel, or without them the first device that answers a scan",&["network"],json!({"oneOf":[object(json!({}),&[]),object(json!({"ieee":touchlink_ieee.clone(),"channel":touchlink_channel}),&["ieee","channel"])]}),"network.manage",false,true,&["transmitted","protocol_response"]);
        add(crate::touchlink::HUE_RESET,"Reset Philips Hue lights to factory new by the six-character serial numbers printed on them, broadcast on every channel; extended_pan_id defaults to this network's",&["network"],object(json!({"serial_numbers":{"type":"array","minItems":1,"maxItems":crate::touchlink::MAX_SERIALS,"uniqueItems":true,"items":{"type":"string","format":"hex","minLength":6,"maxLength":6}},"extended_pan_id":touchlink_ieee}),&["serial_numbers"]),"network.manage",false,true,&["transmitted"]);
        let install_code=object(json!({"code":{"type":"string","minLength":1,"maxLength":crate::install_code::MAX_TEXT,"writeOnly":true},"ieee":{"type":"string","minLength":1,"maxLength":32}}),&["code"]);
        add("network.permit_join","Open or close a timed pairing window: on the whole network (coordinator and every router), through one mains-powered router (via its device ID) or on the coordinator only (via \"coordinator\"); 0 seconds closes it everywhere. install_code (the printed code or QR text, and the IEEE address when the code lacks it) first gives the trust center that one device's install-code key", &["network"],object(json!({"seconds":{"type":"integer","minimum":0,"maximum":254},"via":{"oneOf":[uuid_schema(),{"const":"coordinator"}]},"install_code":install_code}),&["seconds"]),"network.manage",true,false,&["protocol_response"]);
        add("network.map.scan","Read bounded neighbor tables and retain timestamped topology observations",&["network"],empty.clone(),"network.manage",true,false,&["protocol_response"]);
        add("diagnostics.scan","Inspect coordinator and network diagnostics", &["network"],empty.clone(),"diagnostics",true,false,&["protocol_response"]);
        add("group.create","Create a group and configure its endpoint members; without zigbee_group_id the lowest free ID of the network is chosen; controller names the remote or switch endpoint that direct-control setup creates it for", &["network"],object(json!({"name":name,"zigbee_group_id":{"type":"integer","minimum":1,"maximum":65527},"members":members,"controller":uuid_schema()}),&["name","members"]),"network.manage",true,false,&["protocol_response"]);
        add("group.members.set","Replace desired membership and reconcile removed members", &["group"],object(json!({"members":members}),&["members"]),"network.manage",true,false,&["protocol_response"]);
        add("group.read","Read back membership from endpoint devices", &["group"],empty.clone(),"read",true,false,&["protocol_response"]);
        add("group.rename","Rename a group while retaining membership and observed evidence", &["group"],object(json!({"name":name}),&["name"]),"network.manage",true,true,&["durable_local_commit"]);
        add("group.remove","Remove a group's memberships and local record; detach, required while bindings or device scenes use the group, first unbinds the bindings to it and removes its device scenes", &["group"],object(json!({"detach":{"type":"boolean"}}),&[]),"network.manage",true,false,&["protocol_response"]);
        add(crate::reconcile::ACTION,"Check the device's group memberships, bindings and device scenes against the records and put back what it lost; pending removals are retried", &["resource"],empty.clone(),"network.manage",true,false,&["protocol_response"]);
        add("group.switch.set","Set member switches with per-target outcomes", &["group"],switch,"control",true,false,&["protocol_response","observed_state"]);
        // Offered only when a confirmed member's endpoint supports the control; members
        // without it keep their membership readback and receive no command.
        add("group.level.set","Set member levels with an explicit optional on/off effect and per-target outcomes", &["group"],level,"control",true,false,&["protocol_response","observed_state"]);
        for (action, device_action, summary) in [("group.color.xy.set", "color.xy.set", "Set member XY color coordinates with per-target outcomes"), ("group.color.hs.set", "color.hs.set", "Set member hue and saturation with per-target outcomes"), ("group.color.temperature.set", "color.temperature.set", "Set member color temperature within every receiving member's interviewed physical range")] {
            add(action, summary, &["group"], crate::color::arguments(device_action), "control", true, false, &["protocol_response", "observed_state"]);
        }
        add("binding.set","Bind a source endpoint to a component or group", &["network"],object(json!({"source":uuid_schema(),"cluster":{"type":"integer","minimum":0,"maximum":65535},"destination":object(json!({"kind":{"enum":["component","group","network"]},"id":uuid_schema()}),&["kind","id"])}),&["source","cluster","destination"]),"network.manage",true,false,&["protocol_response"]);
        add("binding.read","Verify the binding table", &["binding"],empty.clone(),"read",true,false,&["protocol_response"]);
        add("binding.remove","Unbind and verify removal", &["binding"],empty.clone(),"network.manage",true,false,&["protocol_response"]);
        add("scene.store","Store explicit host or device scene values, or with capture (device execution) the group's lights as they are now: each light stores its own state with Store Scene, and one that cannot takes the values the gateway observed", &["network","scene"],scene,"network.manage",true,false,&["durable_local_commit","protocol_response"]);
        add("scene.read","Read the scene configuration or device scene table", &["scene"],empty.clone(),"read",true,false,&["durable_local_commit","protocol_response"]);
        add("scene.recall","Recall a scene with per-target outcomes", &["scene"],empty.clone(),"control",true,false,&["protocol_response","observed_state"]);
        add("scene.remove","Remove a host scene or its device scene records", &["scene"],empty.clone(),"network.manage",true,false,&["durable_local_commit","protocol_response"]);
        add("device.settings","Save display name and exclusive HA exposure policy",&["resource"],json!({"oneOf":[object(json!({"name":name}),&["name"]),object(json!({"ha_exposure":{"enum":["none","mqtt","zha"]}}),&["ha_exposure"]),object(json!({"name":name,"ha_exposure":{"enum":["none","mqtt","zha"]}}),&["name","ha_exposure"])]}),"configuration.manage",true,true,&["durable_local_commit"]);
        add("profile.local.install","Install or replace a local profile from its TOML source; the devices it applies to are interpreted again", &["service"],object(json!({"source":{"type":"string","minLength":1,"maxLength":65536}}),&["source"]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("profile.local.remove","Remove a local profile; the devices it matched return to automatic matching", &["service"],object(json!({"profile_id":{"type":"string","minLength":7,"maxLength":512}}),&["profile_id"]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("device.support.start","Record this device for adding support: frames, readings, commands and operations for duration_s seconds (default 600); an ended recording is replaced",&["resource"],object(json!({"duration_s":{"type":"integer","minimum":60,"maximum":1800}}),&[]),"diagnostics",true,false,&["durable_local_commit"]);
        add("device.support.step","Mark the start of a user step in this device's support recording",&["resource"],object(json!({"key":{"type":"string","minLength":1,"maxLength":64},"note":{"type":"string","maxLength":256}}),&["key"]),"diagnostics",false,false,&["durable_local_commit"]);
        add("device.support.stop","End this device's support recording and keep it",&["resource"],empty.clone(),"diagnostics",true,false,&["durable_local_commit"]);
        add("device.support.clear","Drop this device's support recording",&["resource"],empty.clone(),"diagnostics",true,false,&["durable_local_commit"]);
        add("profile.assign","Assign a compatible catalog profile to the device", &["resource"],object(json!({"profile_id":{"type":"string","minLength":1,"maxLength":512}}),&["profile_id"]),"profiles.manage",true,true,&["durable_local_commit"]);
        add("profile.clear","Restore automatic profile matching", &["resource"],empty,"profiles.manage",true,true,&["durable_local_commit"]);
        add("tuya.set","Write Tuya datapoints by property name",&["component"],json!({"type":"object","properties":{},"required":[],"additionalProperties":{"oneOf":[{"type":"boolean"},{"type":"number"},{"type":"string","maxLength":254}]}}),"control",true,false,&["protocol_response"]);
        add("vendor.set","Write one manufacturer setting by property name",&["component"],json!({"type":"object","properties":{},"required":[],"additionalProperties":{"oneOf":[{"type":"boolean"},{"type":"number"},{"type":"string","maxLength":254}]}}),"control",true,false,&["protocol_response"]);
        add("vendor.read","Read the device's manufacturer settings",&["component"],object(json!({}),&[]),"read",true,false,&["protocol_response"]);
        add("vendor.keep_settings","Keep an Aqara/Xiaomi device's settings after a power loss instead of resetting them",&["component"],object(json!({}),&[]),"control",true,false,&["protocol_response"]);
        add("vendor.configure","Make an Aqara/Xiaomi device's buttons report events (event mode)",&["component"],object(json!({}),&[]),"control",true,false,&["protocol_response"]);
        add("vendor.prevent_leave","Tell an Aqara/Xiaomi device to stay joined",&["component"],object(json!({}),&[]),"control",true,false,&["protocol_response"]);
        add("vendor.read_position","Read an Aqara curtain motor's position back",&["component"],object(json!({}),&[]),"read",true,false,&["protocol_response"]);
        add("vendor.region_upsert","Create or replace an Aqara FP1 presence region from a 28-bit zone mask",&["component"],object(json!({"region_id":{"type":"integer","minimum":1,"maximum":10},"zones":{"type":"integer","minimum":1,"maximum":268_435_455}}),&["region_id","zones"]),"control",true,false,&["protocol_response"]);
        add("vendor.region_delete","Delete an Aqara FP1 presence region",&["component"],object(json!({"region_id":{"type":"integer","minimum":1,"maximum":10}}),&["region_id"]),"control",true,false,&["protocol_response"]);
        add("vendor.calibrate","Calibrate an Aqara curtain motor's limits automatically: reset, run to each end and mark it",&["component"],object(json!({}),&[]),"control",false,false,&["protocol_response"]);
        add("tuya.query","Ask a Tuya device to report all datapoints",&["component"],object(json!({}),&[]),"read",true,false,&["protocol_response"]);
        for a in crate::zcl_semantic::actions() {
            add(a.name, a.summary, &["component"], a.arg.schema(), "control", true, false, &["protocol_response"]);
        }
        add("device.ota.check","Look the device's running firmware up in the configured update sources; nothing is installed",&["resource"],object(json!({}),&[]),"network.manage",true,false,&["protocol_response","index_lookup"]);
        add("device.ota.schedule","Install the update a firmware check found during a time window (RFC 3339 start and end, 5 minutes to 4 hours, starting within 30 days); replaces the device's earlier schedule",&["resource"],object(json!({"check_id":uuid_schema(),"start":{"type":"string","maxLength":64},"end":{"type":"string","maxLength":64}}),&["check_id","start","end"]),"network.manage",true,true,&["durable_local_commit"]);
        add("device.ota.unschedule","Remove the device's scheduled firmware update",&["resource"],object(json!({}),&[]),"network.manage",true,true,&["durable_local_commit"]);
        items.push(Definition{action:"vendor.upload_schedule",summary:"Upload an Aqara W600 thermostat's weekly schedule: per day, comma-separated HH:MM/preset changes (home, away, sleep, vacation, wind_down); days left out are empty",target_kinds:&["component"],
            arguments:(object(json!({"sunday":{"type":"string","maxLength":200},"monday":{"type":"string","maxLength":200},"tuesday":{"type":"string","maxLength":200},"wednesday":{"type":"string","maxLength":200},"thursday":{"type":"string","maxLength":200},"friday":{"type":"string","maxLength":200},"saturday":{"type":"string","maxLength":200}}),&[])).into(),
            permission:"control",idempotent:false,timeout_max_ms:crate::ota::TIMEOUT_MAX_MS,revision_required:false,dangerous:false,evidence:&["protocol_response"]});
        items.push(Definition{action:"device.ota.update",summary:"Offer a validated OTA image to the device and track its transfer, apply and version confirmation; the image is a staged artifact or the update a firmware check found",target_kinds:&["resource"],
            arguments:(json!({"oneOf":[object(json!({"artifact_id":uuid_schema(),"allow_downgrade":{"type":"boolean"}}),&["artifact_id"]),object(json!({"check_id":uuid_schema()}),&["check_id"])]})).into(),permission:"network.manage",idempotent:true,
            timeout_max_ms:crate::ota::TIMEOUT_MAX_MS,revision_required:true,dangerous:false,evidence:&["image_downloaded","image_validated","protocol_response"]});
        items.push(Definition{action:"network.ota.check",summary:"Look every device on this network up in the configured update sources with one download per source; nothing is installed",target_kinds:&["network"],
            arguments:(object(json!({}),&[])).into(),permission:"network.manage",idempotent:true,timeout_max_ms:crate::ota_index::NETWORK_CHECK_MAX_MS,revision_required:false,dangerous:false,evidence:&["protocol_response","index_lookup"]});
        items.push(Definition{action:"device.support.discover",summary:"Ask the device for the attributes and commands of its clusters and read the attributes found, into its support recording",target_kinds:&["resource"],
            arguments:(object(json!({}),&[])).into(),permission:"control",idempotent:true,timeout_max_ms:crate::support::DISCOVERY_TIMEOUT_MAX_MS,revision_required:false,dangerous:false,evidence:&["protocol_response"]});
        items.push(Definition{action:"device.replace",summary:"Let a compatible new device take over this device's name, settings, groups, bindings and scenes; this device then becomes a removed record",target_kinds:&["resource"],
            arguments:(object(json!({"resource_id":uuid_schema()}),&["resource_id"])).into(),permission:"network.manage",idempotent:true,
            timeout_max_ms:crate::replacement::TIMEOUT_MAX_MS,revision_required:true,dangerous:true,evidence:&["durable_local_commit","protocol_response"]});
        // The copy runs while the gateway restarts; its deadline bounds the whole copy.
        items.push(Definition{action:crate::storage_migration::ACTION,summary:"Move the data directory to an empty or new directory: the gateway restarts, copies and verifies its data there, switches its configuration and keeps the previous directory unchanged with a marker naming the new one",target_kinds:&["service"],
            arguments:(object(json!({"data_dir":{"type":"string","minLength":2,"maxLength":4096}}),&["data_dir"])).into(),permission:"configuration.manage",idempotent:false,
            timeout_max_ms:3_600_000,revision_required:true,dangerous:false,evidence:&["durable_local_commit"]});
        items
    })
}
pub fn definition(action: &str) -> Option<&'static Definition> {
    definitions().iter().find(|d| d.action == action)
}

// This is deliberately a validator for the fixed schema vocabulary above, not a
// general schema interpreter for untrusted profiles. Unknown keywords fail closed.
/// The schema keywords `conforms` checks; a schema with any other keyword admits nothing.
const KEYWORDS: [&str; 17] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "format",
    "maxLength",
    "minLength",
    "minimum",
    "maximum",
    "minItems",
    "maxItems",
    "uniqueItems",
    "items",
    "enum",
    "const",
    "oneOf",
    "writeOnly",
];
fn conforms(value: &Value, schema: &Value, depth: usize) -> bool {
    if depth > 32 {
        return false;
    }
    if schema
        .as_object()
        .is_none_or(|s| s.keys().any(|k| !KEYWORDS.contains(&k.as_str())))
    {
        return false;
    }
    if let Some(choices) = schema["oneOf"].as_array() {
        return choices
            .iter()
            .filter(|s| conforms(value, s, depth + 1))
            .count()
            == 1;
    }
    if let Some(v) = schema.get("const")
        && value != v
    {
        return false;
    }
    if let Some(v) = schema["enum"].as_array()
        && !v.contains(value)
    {
        return false;
    }
    match schema["type"].as_str() {
        Some("object") => {
            let Some(v) = value.as_object() else {
                return false;
            };
            if schema["required"].as_array().is_some_and(|keys| {
                keys.iter()
                    .any(|k| k.as_str().is_none_or(|k| !v.contains_key(k)))
            }) {
                return false;
            }
            v.iter().all(|(k, v)| match schema["properties"].get(k) {
                Some(s) => conforms(v, s, depth + 1),
                // An object-valued additionalProperties admits other keys of that shape.
                None => {
                    schema["additionalProperties"].is_object()
                        && conforms(v, &schema["additionalProperties"], depth + 1)
                }
            })
        }
        Some("array") => {
            let Some(v) = value.as_array() else {
                return false;
            };
            if v.len() as u64 > schema["maxItems"].as_u64().unwrap_or(u64::MAX)
                || (v.len() as u64) < schema["minItems"].as_u64().unwrap_or(0)
            {
                return false;
            }
            if schema["uniqueItems"] == true
                && v.iter().enumerate().any(|(i, a)| v[..i].contains(a))
            {
                return false;
            }
            v.iter().all(|v| conforms(v, &schema["items"], depth + 1))
        }
        Some("string") => value.as_str().is_some_and(|v| {
            v.chars().count() as u64 <= schema["maxLength"].as_u64().unwrap_or(u64::MAX)
                && (v.chars().count() as u64) >= schema["minLength"].as_u64().unwrap_or(0)
                && (schema["format"] != "uuid" || v.parse::<Uuid>().is_ok())
                && (schema["format"] != "digits" || v.bytes().all(|b| b.is_ascii_digit()))
                && (schema["format"] != "hex" || v.bytes().all(|b| b.is_ascii_hexdigit()))
                && (schema["format"] != "hex64"
                    || v.strip_prefix("0x")
                        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())))
        }),
        Some("integer") => crate::json_numbers::integer(value).is_some_and(|v| {
            v >= crate::json_numbers::integer(&schema["minimum"]).unwrap_or(i128::from(i64::MIN))
                && v <= crate::json_numbers::integer(&schema["maximum"])
                    .unwrap_or(i128::from(u64::MAX))
        }),
        Some("number") => value.as_f64().is_some_and(|v| {
            v.is_finite()
                && v >= schema["minimum"].as_f64().unwrap_or(f64::NEG_INFINITY)
                && v <= schema["maximum"].as_f64().unwrap_or(f64::INFINITY)
        }),
        Some("boolean") => value.is_boolean(),
        None => schema.get("const").is_some() || schema.get("enum").is_some(),
        _ => false,
    }
}
// Normalize only declared integer fields, before the idempotency hash.
// Number-valued fields retain their existing representation and durable hashes.
pub(crate) fn normalize(request: &mut OperationRequest) {
    if let Some(definition) = definition(&request.action) {
        normalize_value(&mut request.arguments, &definition.arguments.value(), 0);
    }
}
fn normalize_value(value: &mut Value, schema: &Value, depth: usize) {
    if depth > 32 {
        return;
    }
    if let Some(choices) = schema["oneOf"].as_array() {
        let mut matches = choices
            .iter()
            .filter(|schema| conforms(value, schema, depth + 1));
        if let Some(schema) = matches.next()
            && matches.next().is_none()
        {
            normalize_value(value, schema, depth + 1);
        }
        return;
    }
    match schema["type"].as_str() {
        Some("integer") => {
            if let Some(number) = crate::json_numbers::integer(value) {
                *value = json!(number);
            }
        }
        Some("object") => {
            if let Some(properties) = value.as_object_mut() {
                for (key, value) in properties {
                    if let Some(schema) = schema["properties"].get(key) {
                        normalize_value(value, schema, depth + 1);
                    }
                }
            }
        }
        Some("array") => {
            if let Some(items) = value.as_array_mut()
                && items.len() as u64 <= schema["maxItems"].as_u64().unwrap_or(0)
            {
                for item in items {
                    normalize_value(item, &schema["items"], depth + 1);
                }
            }
        }
        _ => {}
    }
}
pub fn validate(request: &OperationRequest) -> ApiResult<()> {
    let d = definition(&request.action)
        .ok_or_else(|| ApiError::new(422, "unsupported_action", "unknown action"))?;
    if !d.target_kinds.contains(&request.target.kind.as_str()) {
        return Err(ApiError::invalid("action does not accept this target kind"));
    }
    if request.timeout_ms == 0
        || request.timeout_ms > d.timeout_max_ms
        || !conforms(&request.arguments, &d.arguments.value(), 0)
    {
        return Err(ApiError::invalid(
            "arguments or deadline do not match the action schema",
        ));
    }
    if d.revision_required && request.expected_revision.is_none() {
        return Err(ApiError::new(
            428,
            "revision_required",
            "expected_revision is required",
        ));
    }
    Ok(())
}
pub fn discover(inventory: &Inventory, policy: &Policy, target: &Target) -> ApiResult<Value> {
    policy.require("read")?;
    if !policy.target(inventory, target) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "target outside grants",
        ));
    }
    let id = target
        .id
        .parse::<Uuid>()
        .map_err(|_| ApiError::invalid("invalid target ID"))?;
    let (network, revision, component) = match target.kind.as_str() {
        "network" => inventory
            .networks
            .get(&id)
            .map(|n| (n.id, n.revision.as_str(), None)),
        "resource" => inventory
            .resource_metadata(id)
            .map(|r| (r.network_id, r.revision.as_str(), None)),
        "component" => inventory.resources.values().find_map(|r| {
            r.components
                .iter()
                .find(|c| c.id == id)
                .map(|c| (r.network_id, r.revision.as_str(), Some(c)))
        }),
        "group" => inventory
            .groups
            .get(&id)
            .map(|g| (g.network_id, g.revision.as_str(), None)),
        "binding" => inventory
            .bindings
            .get(&id)
            .filter(|b| b.status != "removed")
            .map(|b| (b.network_id, b.revision.as_str(), None)),
        "scene" => inventory
            .scenes
            .get(&id)
            .filter(|s| s.status != "removed")
            .map(|s| (s.network_id, s.revision.as_str(), None)),
        _ => None,
    }
    .ok_or_else(|| ApiError::new(404, "not_found", "target not found"))?;
    let ready = inventory
        .networks
        .get(&network)
        .is_some_and(|n| n.state == "ready");
    let removed = inventory.removed_resources.contains_key(&id);
    // Computed on read from member capabilities; nothing is cached or scheduled.
    let controls = match target.kind.as_str() {
        "group" => inventory
            .groups
            .get(&id)
            .map(|group| crate::groups::controls(inventory, group))
            .unwrap_or_default(),
        _ => Value::Null,
    };
    let items = definitions()
        .iter()
        .filter(|d| {
            d.target_kinds.contains(&target.kind.as_str())
                && policy.require(d.permission).is_ok()
                && (!matches!(
                    d.action,
                    "network.recover"
                        | "network.failover"
                        | "network.move_back"
                        | crate::coordinator_recovery::IMPORT
                        | crate::identity_map::ACTION
                ) || policy.require("network.manage").is_ok())
                && (d.action != crate::formation::RESET || policy.require("backup.manage").is_ok())
                && (d.action != "network.remove" || crate::configuration::authorize(policy).is_ok())
                // Admission's extra requirements: discovery lists only what can be submitted.
                && (!d.action.starts_with("device.support.")
                    || policy.require("diagnostics").is_ok())
        })
        .filter(|d| {
            if removed {
                matches!(d.action, "device.restore_record" | "device.replace")
            } else {
                d.action != "device.restore_record"
            }
        })
        .filter(|d| {
            if d.action == "backup.restore" {
                // A stopped network that never had a coordinator or devices, or one whose radio
                // Start found blank (its own archive replaces its records).
                return inventory.networks.get(&network).is_some_and(|n| {
                    n.state == "stopped"
                        && (n.coordinator_identity.is_none()
                            && !inventory
                                .resources_with_removed()
                                .any(|r| r.network_id == network)
                            || n.blank_radio.as_ref().is_some_and(|b| b.archive.available))
                });
            }
            if d.action == crate::reconcile::ACTION {
                return crate::reconcile::has_records(inventory, id);
            }
            if d.action == crate::identity_map::ACTION {
                // A network with a coordinator identity: its devices are what the registries
                // describe.
                return inventory
                    .networks
                    .get(&network)
                    .is_some_and(|n| n.coordinator_identity.is_some());
            }
            if d.action == crate::coordinator_recovery::IMPORT {
                // A stopped network that never had a coordinator or devices.
                return inventory.networks.get(&network).is_some_and(|n| {
                    n.state == "stopped"
                        && n.coordinator_identity.is_none()
                        && !inventory
                            .resources_with_removed()
                            .any(|r| r.network_id == network)
                });
            }
            if d.action == "device.identify" {
                return inventory
                    .descriptors
                    .get(&id)
                    .and_then(crate::device_signal::identify_endpoint)
                    .is_some();
            }
            if d.action == "device.refresh" {
                return inventory.descriptors.contains_key(&id);
            }
            if d.action == "network.channel.set" {
                return inventory
                    .networks
                    .get(&network)
                    .and_then(|n| n.capabilities.as_ref())
                    .is_some_and(|c| c.channel_management);
            }
            if d.action == "network.key.rotate" {
                return inventory
                    .networks
                    .get(&network)
                    .and_then(|n| n.capabilities.as_ref())
                    .is_some_and(|c| c.network_key_rotation);
            }
            if crate::zcl_generic::ACTIONS.contains(&d.action) {
                return component.is_some_and(|c| crate::zcl_generic::offers(c, d.action));
            }
            if crate::vendor::ACTIONS.contains(&d.action) {
                return component.is_some_and(|c| {
                    c.capabilities.iter().any(|v| {
                        v["commands"]
                            .as_object()
                            .is_some_and(|commands| commands.contains_key(d.action))
                            && v["id"].as_str().is_some_and(|id| {
                                id.starts_with("zeesm.vendor.") || id == "zeesm.attributes"
                            })
                    })
                });
            }
            if crate::tuya::ACTIONS.contains(&d.action) {
                return component.is_some_and(|c| {
                    c.capabilities.iter().any(|v| {
                        v["commands"]
                            .as_object()
                            .is_some_and(|commands| commands.contains_key(d.action))
                            && v["id"].as_str().is_some_and(|id| {
                                id.starts_with("zeesm.tuya.") || id == "zeesm.datapoints"
                            })
                    })
                });
            }
            if let Some((s, _)) = crate::zcl_semantic::action(d.action) {
                return component.is_some_and(|c| {
                    c.capabilities
                        .iter()
                        .any(|v| v["id"].as_str() == Some(&format!("zeesm.{}", s.key)))
                });
            }
            if matches!(
                d.action,
                "device.read" | "reporting.read" | "reporting.configure"
            ) {
                return component.is_some_and(|c| {
                    c.capabilities
                        .iter()
                        .any(|cap| cap["properties"].as_object().is_some_and(|p| !p.is_empty()))
                });
            }
            if let Some(capability) = crate::color::required_capability(d.action) {
                return component
                    .is_some_and(|c| c.capabilities.iter().any(|v| v["id"] == capability));
            }
            if let Some(light) = crate::groups::light(d.action) {
                return controls[light.key].is_object();
            }
            (!d.action.starts_with("switch.") && d.action != "level.set")
                || component.is_some_and(|c| {
                    c.capabilities.iter().any(|v| {
                        v["id"]
                            == if d.action == "level.set" {
                                "zeesm.level"
                            } else {
                                "zeesm.switch"
                            }
                    })
                })
        })
        .map(|d| {
            let local = matches!(
                d.action,
                "device.settings"
                    | "device.availability.set"
                    | "device.forget"
                    | "device.restore_record"
            ) || matches!(
                d.action,
                "network.start" | "network.stop" | "network.restart" | "network.settings.set"
            ) || d.action.starts_with("profile.")
                || (d.action.starts_with("scene.")
                    && d.action != "scene.recall"
                    && inventory
                        .scenes
                        .get(&id)
                        .is_some_and(|s| s.execution == "host"));
            let mut v = serde_json::to_value(d).unwrap();
            v["available"] = json!(local || ready);
            if d.action == "network.load" {
                let saved = inventory.networks[&network].saved;
                v["available"] = json!(saved);
                v["unavailable_reason"] = json!((!saved).then_some("network_loaded"));
                return v;
            }
            if d.action == "network.create" {
                let n = &inventory.networks[&network];
                // The channel a new network takes: away from the gateway's other networks.
                let taken: Vec<u8> = inventory
                    .networks
                    .values()
                    .filter(|other| other.id != network && (11..=26).contains(&other.channel))
                    .map(|other| other.channel)
                    .collect();
                v["suggested_channel"] = json!(crate::channel_scan::free_channel(&taken));
                let reason = if !crate::formation::supported(&n.backend) {
                    Some("formation_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if n.state != "stopped" {
                    Some("network_stop_required")
                } else if (n.coordinator_identity.is_some()
                    || n.device_count.is_some_and(|devices| devices > 0)
                    || inventory
                        .resources
                        .values()
                        .any(|r| r.network_id == network))
                    // A blank radio found by Start can take a fresh network (replace_network).
                    && !n.blank_radio.as_ref().is_some_and(|b| b.create_new.available)
                {
                    Some("network_already_owned")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if d.action == crate::formation::RESET {
                let n = &inventory.networks[&network];
                let reason = if !crate::formation::supported(&n.backend) {
                    Some("formation_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if n.state != "stopped" {
                    Some("network_stop_required")
                } else if n.coordinator_identity.is_none() {
                    Some("identity_required")
                } else if n.on_backup.is_some() {
                    Some("network_on_backup")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if d.action == crate::network_attach::ACTION {
                let n = &inventory.networks[&network];
                let reason = if !crate::formation::attach_supported(&n.backend) {
                    Some("attach_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if n.state != "stopped" {
                    Some("network_stop_required")
                } else if n.coordinator_identity.is_some() {
                    Some("network_already_owned")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if d.action == "network.remove" {
                let n = &inventory.networks[&network];
                let reason = (n.state != "stopped").then_some("network_stop_required");
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if d.action == "network.backup" {
                let n = &inventory.networks[&network];
                let reason = if !crate::backup_radio::checkpoint_supported(&n.backend) {
                    Some("security_export_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if !matches!(n.state.as_str(), "ready" | "stopped") {
                    Some("snapshot_session_unavailable")
                } else if n.state == "ready"
                    && !crate::backup_radio::live_capture_supported(&n.backend)
                {
                    Some("network_stop_required")
                } else if n.coordinator_identity.is_none() {
                    Some("identity_required")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if d.action == crate::channel_scan::ACTION {
                let n = &inventory.networks[&network];
                let support = crate::channel_scan::support(&n.backend);
                let reason = if !support.running && !support.stopped {
                    Some("scan_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if n.lifecycle_operation.is_some() {
                    Some("network_busy")
                } else if (n.state == "ready" && support.running)
                    || (n.state == "stopped" && support.stopped)
                {
                    None
                } else if n.state == "stopped" {
                    Some("network_start_required")
                } else if n.state == "ready" {
                    Some("network_stop_required")
                } else {
                    Some("network_busy")
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                v["running_network"] = json!(n.state == "ready");
                return v;
            }
            if crate::touchlink::ACTIONS.contains(&d.action) {
                let n = &inventory.networks[&network];
                let reason = if !crate::touchlink::backend(&n.backend) {
                    Some("touchlink_unavailable")
                } else if n.coordinator_id.is_none() {
                    Some("coordinator_unassigned")
                } else if n.state == "stopped" {
                    Some("network_start_required")
                } else if n.state != "ready" {
                    Some("network_unavailable")
                } else if !n.capabilities.as_ref().is_some_and(|c| c.touchlink) {
                    // This firmware does not carry Inter-PAN frames.
                    Some("touchlink_unavailable")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if matches!(d.action, "network.failover" | "network.move_back") {
                let n = &inventory.networks[&network];
                let back = d.action == "network.move_back";
                let reason = if !crate::backup_radio::failover_supported(&n.backend) {
                    Some("failover_unavailable")
                } else if n.coordinator_identity.is_none() {
                    Some("identity_required")
                } else if back && n.on_backup.is_none() {
                    Some("not_on_backup")
                } else if !back && n.on_backup.is_some() {
                    Some("already_on_backup")
                } else if let Some(main) =
                    n.on_backup.as_ref().map(|r| r.main_radio).filter(|_| back)
                    && !matches!(
                        main,
                        crate::model::MainRadio::Released | crate::model::MainRadio::Stopped
                    )
                {
                    Some(if main == crate::model::MainRadio::OtherNetwork {
                        "main_radio_occupied"
                    } else {
                        "main_radio_unreachable"
                    })
                } else if !matches!(n.state.as_str(), "stopped" | "disconnected") {
                    Some("network_stop_required")
                } else {
                    None
                };
                v["available"] = json!(reason.is_none());
                v["unavailable_reason"] = json!(reason);
                return v;
            }
            if matches!(d.action, "network.backup.export" | "network.recover") {
                let n = &inventory.networks[&network];
                let supported = if d.action == "network.backup.export" {
                    crate::backup_radio::export_supported(&n.backend)
                } else {
                    crate::backup_radio::restore_supported(&n.backend)
                };
                v["available"] = json!(
                    supported
                        && n.coordinator_id.is_some()
                        && n.state == "stopped"
                        && n.coordinator_identity.is_some()
                );
                v["unavailable_reason"] = if !supported {
                    json!(if d.action == "network.recover" {
                        "security_restore_unavailable"
                    } else {
                        "security_export_unavailable"
                    })
                } else if n.coordinator_id.is_none() {
                    json!("coordinator_unassigned")
                } else if n.state != "stopped" {
                    json!("network_stop_required")
                } else if n.coordinator_identity.is_none() {
                    json!("identity_required")
                } else {
                    Value::Null
                };
                return v;
            }

            if !local && !ready {
                v["unavailable_reason"] = json!("network_unavailable");
            }
            // The component's attributes or commands this generic action accepts.
            if crate::zcl_generic::ACTIONS.contains(&d.action)
                && let Some(description) =
                    component.and_then(|c| crate::zcl_generic::describe(c, d.action))
            {
                v["zcl"] = description;
            }
            if let Some(capability) = crate::color::required_capability(d.action)
                && let Some(cap) =
                    component.and_then(|c| c.capabilities.iter().find(|c| c["id"] == capability))
            {
                let command = &cap["commands"][d.action];
                v["arguments"]["properties"] = command["arguments"].clone();
                if command["available"] == false {
                    v["available"] = json!(false);
                    v["unavailable_reason"] = command["unavailable_reason"].clone();
                }
            }
            if let Some(light) = crate::groups::light(d.action)
                && let Some(control) = controls.get(light.key)
            {
                // Color temperature narrows to the range every receiving member accepts.
                if control.get("unavailable_reason").is_some() {
                    v["available"] = json!(false);
                    v["unavailable_reason"] = control["unavailable_reason"].clone();
                } else if let Some(mired) = v["arguments"]["properties"].get_mut("mired") {
                    mired["minimum"] = control["minimum"].clone();
                    mired["maximum"] = control["maximum"].clone();
                }
            }
            v
        })
        .collect::<Vec<_>>();
    let mut list = json!({"target":target,"revision":revision,"items":items});
    if controls.is_object() {
        list["controls"] = controls;
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn the_contract_names_devices_a_snapshot_cannot_restore_completely() {
        let schemas = crate::schema::openapi()["components"]["schemas"].clone();
        let devices = json!(["0x00124b0000000001"]);
        let error =
            json!({"code":"checkpoint_incomplete","message":"m","incomplete_devices":devices});
        assert!(conforms(&error, &schemas["RestoreError"], 0));
        assert!(conforms(
            &json!({"code":"c","message":"m"}),
            &schemas["RestoreError"],
            0
        ));
        assert!(!conforms(
            &json!({"code":"checkpoint_incomplete","message":"m","incomplete_devices":["0x1"]}),
            &schemas["RestoreError"],
            0
        ));
        let snapshot = json!({"network_id":"6f2d4c1a-9b3e-4f5a-8c7d-2e1f0a9b8c71","captured_at":"2026-10-06T00:00:00Z",
            "retained":true,"restorable":true,"source_state":"stopped","incomplete_devices":devices});
        assert!(conforms(
            &snapshot,
            &schemas["CoordinatorSnapshotResult"],
            0
        ));
        // Failed recoveries, takeovers, moves back and coordinator imports use the restore error.
        assert!(
            schemas["Operation"]["allOf"]
                .as_array()
                .unwrap()
                .iter()
                .any(|rule| {
                    rule["if"]["properties"]["action"]["enum"]
                        == json!([
                            "network.recover",
                            "network.failover",
                            "network.move_back",
                            "backup.import_coordinator"
                        ])
                        && rule["if"]["properties"]["status"]["const"] == "failed"
                        && rule["then"]["properties"]["error"]["$ref"]
                            == "#/components/schemas/RestoreError"
                })
        );
    }
    #[test]
    fn dangerous_actions_are_marked_in_their_definitions() {
        for name in DANGEROUS {
            assert!(definition(name).is_some(), "{name} has no definition");
        }
        let marked = definitions()
            .iter()
            .filter(|d| d.dangerous)
            .map(|d| d.action)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            marked,
            DANGEROUS
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
        );
        // Ordinary control, reads and reversible management stay unmarked.
        for name in [
            "switch.set",
            "device.read",
            "device.rename",
            "device.restore_record",
            "network.stop",
            "network.backup",
            "network.attach",
            "catalog.activate",
            "group.remove",
        ] {
            assert!(!definition(name).unwrap().dangerous, "{name}");
        }
        let published = serde_json::to_value(definition("device.forget").unwrap()).unwrap();
        assert_eq!(published["dangerous"], true);
        let reset = serde_json::to_value(definition("network.reset").unwrap()).unwrap();
        assert_eq!(reset["dangerous"], true);
        assert_eq!(reset["permission"], "network.manage");
    }
    #[test]
    fn network_attach_and_reset_results_conform_to_the_published_schemas() {
        let schemas = crate::schema::openapi()["components"]["schemas"].clone();
        let network = Uuid::new_v4();
        let identity = CoordinatorIdentity {
            coordinator_ieee: "0x00124b0000000001".into(),
            extended_pan_id: "0x00a1b2c3d4e5f607".into(),
            pan_id: 0x1a2b,
        };
        let mut found = crate::network_attach::Found {
            coordinator_ieee: identity.coordinator_ieee.clone(),
            firmware: "ZNP/1/2/20210708".into(),
            held: Some(crate::formation::Held {
                identity: identity.clone(),
                channel: 15,
            }),
        };
        let attached = crate::network_attach::result(network, &found, true);
        assert_eq!(attached["network"]["pan_id"], 0x1a2b);
        assert_eq!(attached["network"]["channel"], 15);
        assert_eq!(attached["adopted"], true);
        assert!(conforms(&attached, &schemas["NetworkAttachResult"], 0));
        // A check of a blank coordinator reports no network and adopts nothing.
        let held = found.held.take();
        let checked = crate::network_attach::result(network, &found, false);
        assert_eq!(checked["network"], Value::Null);
        assert!(conforms(&checked, &schemas["NetworkAttachResult"], 0));
        found.held = held.map(|mut h| {
            h.channel = 27;
            h
        });
        let outside = crate::network_attach::result(network, &found, true);
        assert!(!conforms(&outside, &schemas["NetworkAttachResult"], 0));
        let reset = json!({"network_id":network,"state":"stopped","security_state_verified":true,
            "created_operation_id":Uuid::new_v4(),"devices_to_pair_again":2,"radio_erased":true,
            "private_snapshots_deleted":true});
        assert!(conforms(&reset, &schemas["NetworkResetResult"], 0));
        let mut kept = reset.clone();
        kept["private_snapshots_deleted"] = json!(false);
        assert!(!conforms(&kept, &schemas["NetworkResetResult"], 0));
        let mut unknown = reset.clone();
        unknown.as_object_mut().unwrap().remove("radio_erased");
        assert!(!conforms(&unknown, &schemas["NetworkResetResult"], 0));
        // A reset names only the fresh network's identifiers; erasing and replacing are its
        // own meaning, never request flags.
        let arguments = &definition(crate::formation::RESET)
            .unwrap()
            .arguments
            .value();
        assert!(conforms(&json!({}), arguments, 0));
        assert!(conforms(&json!({"channel":20,"pan_id":4660}), arguments, 0));
        assert!(!conforms(&json!({"channel":27}), arguments, 0));
        assert!(!conforms(&json!({"erase_existing":true}), arguments, 0));
        assert!(!conforms(&json!({"replace_network":true}), arguments, 0));
        let attach = &definition(crate::network_attach::ACTION)
            .unwrap()
            .arguments
            .value();
        assert!(conforms(&json!({"check_only":true}), attach, 0));
        assert!(!conforms(&json!({"check_only":"yes"}), attach, 0));
        assert!(!conforms(&json!({"channel":15}), attach, 0));
    }
    #[test]
    fn a_held_network_is_this_network_only_by_its_whole_identity() {
        let expected = CoordinatorIdentity {
            coordinator_ieee: "0x00124b0000000001".into(),
            extended_pan_id: "0x00a1b2c3d4e5f607".into(),
            pan_id: 0x1a2b,
        };
        let held = |pan_id: u16, extended: &str| crate::formation::Held {
            identity: CoordinatorIdentity {
                coordinator_ieee: expected.coordinator_ieee.clone(),
                extended_pan_id: extended.into(),
                pan_id,
            },
            channel: 15,
        };
        assert!(held(0x1a2b, "0x00a1b2c3d4e5f607").is("znp", &expected));
        assert!(!held(0x1a2c, "0x00a1b2c3d4e5f607").is("znp", &expected));
        assert!(!held(0x1a2b, "0x00a1b2c3d4e5f608").is("znp", &expected));
        // The host stack moves its own PAN identifier after a conflict; the network stays.
        assert!(held(0x1a2c, "0x00a1b2c3d4e5f607").is("zhs", &expected));
        assert!(!held(0x1a2c, "0x00a1b2c3d4e5f608").is("zhs", &expected));
    }
    #[test]
    fn formatted_strings_are_checked_by_the_fixed_vocabulary() {
        let schema = json!({"type":"object","properties":{
            "extended_pan_id":{"type":"string","format":"hex64","minLength":18,"maxLength":18},
            "pin":{"type":"string","format":"digits","minLength":4,"maxLength":8,"writeOnly":true}},
            "required":[],"additionalProperties":false});
        assert!(conforms(
            &json!({"extended_pan_id":"0x00124b0000abcdef"}),
            &schema,
            0
        ));
        assert!(!conforms(
            &json!({"extended_pan_id":"0x00124b0000abcdeg"}),
            &schema,
            0
        ));
        assert!(!conforms(
            &json!({"extended_pan_id":"0000124b0000abcdef"}),
            &schema,
            0
        ));
        assert!(conforms(&json!({"pin":"0123"}), &schema, 0));
        assert!(!conforms(&json!({"pin":"01a3"}), &schema, 0));
        // Unknown keywords still fail closed.
        let pattern = json!({"type":"string","pattern":"^a$"});
        assert!(!conforms(&json!("a"), &pattern, 0));
    }

    /// An action schema with a keyword the validator does not check refuses every request that
    /// reaches that part, so every action's arguments use only the checked keywords.
    #[test]
    fn every_action_schema_uses_only_keywords_the_validator_checks() {
        fn walk(schema: &Value, path: &str, problems: &mut Vec<String>) {
            let Some(object) = schema.as_object() else {
                problems.push(format!("{path} is no schema object"));
                return;
            };
            for key in object.keys() {
                if !KEYWORDS.contains(&key.as_str()) {
                    problems.push(format!("{path}: {key}"));
                }
            }
            for (name, property) in object
                .get("properties")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                walk(property, &format!("{path}.{name}"), problems);
            }
            for (index, choice) in object
                .get("oneOf")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                walk(choice, &format!("{path}|{index}"), problems);
            }
            if let Some(items) = object.get("items") {
                walk(items, &format!("{path}[]"), problems);
            }
            if let Some(more) = object.get("additionalProperties").filter(|v| v.is_object()) {
                walk(more, &format!("{path}.*"), problems);
            }
        }
        let mut problems = vec![];
        for d in definitions() {
            walk(&d.arguments.value(), d.action, &mut problems);
        }
        assert_eq!(problems, Vec::<String>::new());
    }

    #[test]
    fn touchlink_results_conform_to_the_published_schemas() {
        let schemas = crate::schema::openapi()["components"]["schemas"].clone();
        let device = json!({"ieee":"0x0017880100abcdef","channel":20,"rssi_dbm":-48,"lqi":null,"factory_new":false,
            "logical_type":"router","rx_on_when_idle":true,"pan_id":23130,"extended_pan_id":"0x00abcdef00112233",
            "network_address":19229,"network_update_id":0,"logical_channel":20,"sub_devices":1,"endpoint":11,
            "profile_id":49246,"device_id":528,"device_version":2});
        let scan = json!({"scanned_at":"2026-10-12T10:00:00Z","complete":true,"channels_scanned":[11,15,20],
            "devices":[device],"truncated":0,"network_channel":15,"channel_restored":true});
        assert!(conforms(&scan, &schemas["TouchlinkScanResult"], 0));
        let mut restored = scan.clone();
        restored["channel_restored"] = json!(false);
        assert!(!conforms(&restored, &schemas["TouchlinkScanResult"], 0));
        let mut wrong = scan.clone();
        wrong["devices"][0]["ieee"] = json!("0x1");
        assert!(!conforms(&wrong, &schemas["TouchlinkScanResult"], 0));
        let reset = json!({"ieee":"0x0017880100abcdef","channel":20,"transmitted":true,"factory_new":null,
            "network_channel":15,"channel_restored":true});
        assert!(conforms(&reset, &schemas["TouchlinkResetResult"], 0));
        let hue = json!({"serial_numbers":["a1b2c3"],"extended_pan_id":"0x00124b0000abcdef","channels_sent":[11,15],
            "channels_failed":[20],"network_channel":15,"channel_restored":true});
        assert!(conforms(&hue, &schemas["TouchlinkHueResetResult"], 0));
        let mut serial = hue.clone();
        serial["serial_numbers"] = json!(["a1b2cg"]);
        assert!(!conforms(&serial, &schemas["TouchlinkHueResetResult"], 0));
        // Arguments: a reset names both the device and its channel, or neither.
        let arguments = &definition(crate::touchlink::RESET)
            .unwrap()
            .arguments
            .value();
        assert!(conforms(&json!({}), arguments, 0));
        assert!(conforms(
            &json!({"ieee":"0x0017880100abcdef","channel":20}),
            arguments,
            0
        ));
        assert!(!conforms(&json!({"channel":20}), arguments, 0));
    }
}
