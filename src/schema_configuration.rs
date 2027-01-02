use super::*;
pub(super) fn add(schemas: &mut Value, paths: &mut Value) {
    let digest = json!({"type":"string","pattern":"^[0-9a-f]{64}$"});
    let text = json!({"type":"string","maxLength":65536});
    let revision = json!({"type":"string","pattern":"^[1-9][0-9]{0,18}$","maxLength":19});
    schemas["ConfigurationRequest"] = object(
        json!({"document":text,"configuration":{"type":"object"},"base_fingerprint":digest,"base_revision":revision}),
        &[],
    );
    // Exactly one draft form: TOML text or the same settings as JSON.
    schemas["ConfigurationRequest"]["oneOf"] =
        json!([{"required":["document"]},{"required":["configuration"]}]);
    schemas["ConfigurationDraft"] = object(
        json!({"document":text,"configuration":{"type":"object"}}),
        &["document", "configuration"],
    );
    let kind =
        json!({"enum":["switch","choice","seconds","count","directory","file","url","list"]});
    let field = object(
        json!({"path":{"type":"string"},"kind":kind,"activation":{"enum":["live","restart"]},"default":{},"options":{"type":"array","items":{"type":"string"}},"limits":{"type":"object","additionalProperties":object(json!({"devices":{"type":"integer"},"networks":{"type":"integer"}}),&["devices","networks"])},"min":{"type":"integer"},"max":{"type":"integer"},"max_items":{"type":"integer"},"max_length":{"type":"integer"},"optional":{"type":"boolean"},"absolute":{"type":"boolean"}}),
        &["path", "kind", "activation"],
    );
    let section = object(
        json!({"id":{"type":"string"},"optional_group":{"type":"string"},"fields":{"type":"array","items":field}}),
        &["id", "fields"],
    );
    // `available` is false for a page this build does not offer.
    let elsewhere = object(
        json!({"id":{"type":"string"},"paths":{"type":"array","items":{"type":"string"}},"available":{"type":"boolean"}}),
        &["id", "paths"],
    );
    // `retired` settings are read from older files and ignored; never written or shown.
    schemas["ConfigurationForm"] = object(
        json!({"sections":{"type":"array","items":section},"elsewhere":{"type":"array","items":elsewhere},"fixed":{"type":"array","items":{"type":"string"}},"retired":{"type":"array","items":{"type":"string"}}}),
        &["sections", "elsewhere", "fixed", "retired"],
    );
    paths["/api/v1/configuration/form"] = json!({"get":operation("Describe the settings form: field kinds, limits, defaults and activation from the daemon's validation","200",reference("ConfigurationForm"))});
    schemas["NetworkConfiguration"] = crate::network_configuration::schema();
    schemas["NetworkConfigurationDraft"] = object(
        json!({"network":reference("NetworkConfiguration"),"base_revision":revision,"base_fingerprint":digest}),
        &["network", "base_revision"],
    );
    schemas["NetworksConfiguration"] = crate::network_configuration::batch_schema();
    schemas["NetworksConfigurationDraft"] = object(
        json!({"settings":reference("NetworksConfiguration"),"base_revision":revision,"base_fingerprint":digest}),
        &["settings", "base_revision"],
    );
    paths["/api/v1/configuration/networks/review"] = json!({"post":operation("Validate network definitions and coordinator assignments atomically","200",reference("ConfigurationReview"))});
    paths["/api/v1/configuration/networks/review"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("NetworksConfigurationDraft"))});
    let short = json!({"type":"string","maxLength":253});
    schemas["DiscoveryRequest"] = object(json!({"address":short}), &[]);
    schemas["DiscoveredRadio"] = object(
        json!({"chip":short,"firmware":{"enum":["coordinator","router","thread_rcp","thread_border_router","other"]},"backend":{"enum":["znp","ember","zhs"]}}),
        &["chip"],
    );
    schemas["DiscoveredCoordinator"] = object(
        json!({"connection":{"enum":["network","serial"]},"source":{"enum":["network","address","usb","board"]},"name":short,"vendor":short,"model":short,"backend":{"enum":["znp","ember","deconz","xbee","zhs"]},"chips":{"type":"array","maxItems":4,"items":short},"radios":{"type":"array","maxItems":4,"items":reference("DiscoveredRadio")},"host":short,"host_name":short,"port":{"type":"integer","minimum":1,"maximum":65535},"path":{"type":"string","maxLength":4096},"usb_id":short,"serial_number":short,
            "mac":{"type":"string","pattern":"^[0-9a-f]{2}(:[0-9a-f]{2}){5}$","description":"The adapter's MAC address from its information page"},
            "preset":{"type":"string","maxLength":64,"description":"The connection preset of the model it reports"},
            "unknown_kind":{"const":true,"description":"A USB serial device without a preset or driver suggestion, read only on request"}}),
        &["connection", "source", "name"],
    );
    // A found coordinator that is configured already, with the coordinator it is.
    let mut added = schemas["DiscoveredCoordinator"].clone();
    added["properties"]["coordinator_id"] = json!({"type":"string","format":"uuid"});
    added["properties"]["coordinator_name"] = json!({"type":"string","maxLength":128});
    added["required"]
        .as_array_mut()
        .expect("object schemas list their required properties")
        .extend([json!("coordinator_id"), json!("coordinator_name")]);
    schemas["AddedCoordinator"] = added;
    let scan = json!({"enum":["searched","unavailable","unsupported","skipped"]});
    schemas["CoordinatorDiscovery"] = object(
        json!({"coordinators":{"type":"array","maxItems":64,"items":reference("DiscoveredCoordinator")},
            "added":{"type":"array","maxItems":64,"items":reference("AddedCoordinator"),"description":"Found coordinators that are configured already, by connection or by MAC address"},
            "already_added":{"type":"integer","minimum":0},"network":scan,"usb":scan,"address":short,"container":{"type":"boolean"},
            "board":{"enum":["SMHUB","SMHUB NanoMR","SMHUB Nano"],"description":"The board zeesm runs on, whose own radios are listed"}}),
        &[
            "coordinators",
            "added",
            "already_added",
            "network",
            "usb",
            "container",
        ],
    );
    paths["/api/v1/configuration/coordinators/discover"] = json!({"post":operation("Search the local network and USB ports, or one address, for coordinators that are not configured yet","200",reference("CoordinatorDiscovery"))});
    paths["/api/v1/configuration/coordinators/discover"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("DiscoveryRequest"))});
    let network = &schemas["NetworkConfiguration"]["properties"];
    let (transport, serial, tls, xbee) = (
        network["transport"].clone(),
        network["serial"].clone(),
        network["tls"].clone(),
        network["xbee"].clone(),
    );
    let drivers = json!(["znp", "ezsp", "ember", "espzb", "zhs", "deconz", "xbee"]);
    let asked = json!(["", "znp", "ezsp", "ember", "espzb", "zhs", "deconz", "xbee"]);
    schemas["RadioIdentifyRequest"] = object(
        json!({"backend":{"enum":asked,"description":"Driver asked first; empty asks each driver of this build in turn"},
            "transport":transport,"serial":serial,"tls":tls,"xbee":xbee,
            "ask":{"enum":["all","driver","console"],"description":"all (default): the driver named first, then the others; driver: that driver alone, briefly; console: the text console, briefly, for a bootloader menu or a command line"}}),
        &["transport"],
    );
    let reply = json!({"oneOf":[{"type":"string","maxLength":128},{"const":null}]});
    schemas["RadioIdentification"] = object(
        json!({"finding":{"enum":["zigbee_coordinator","unsupported_firmware","other_driver","thread_radio","no_answer","unreachable","bootloader","text_console"]},
            "driver":{"oneOf":[{"enum":drivers},{"const":null}],"description":"Driver of the firmware that answered, where this build has it"},
            "detected_driver":{"oneOf":[{"type":"string","maxLength":16},{"const":null}]},
            "firmware":reply,"firmware_version":reply,"ieee":reply,"chip":reply,
            "zigbee_version":{"oneOf":[{"enum":["3.0","pre-3.0"]},{"const":null}],"description":"The Zigbee generation a network on this firmware runs as"},
            "zigbee4_keys":{"oneOf":[{"enum":["radio_firmware","host_stack"]},{"const":null}],"description":"Who runs the Zigbee 4.0 key exchange"},
            "reason":{"oneOf":[{"enum":["in_use_elsewhere","connection_failed"]},{"const":null}]},
            "holder":{"oneOf":[{"type":"string","maxLength":128},{"const":null}],"description":"The program seen holding the serial port, which was not opened"},
            "checked_at":{"type":"string","format":"date-time","description":"When the radio was read"}}),
        &[
            "checked_at",
            "finding",
            "driver",
            "detected_driver",
            "firmware",
            "firmware_version",
            "zigbee_version",
            "zigbee4_keys",
            "ieee",
            "chip",
            "reason",
            "holder",
        ],
    );
    paths["/api/v1/configuration/coordinators/identify"] = json!({"post":operation("Read once which firmware a radio that is not configured yet runs and suggest its driver; read-only like a radio check and in turn with the checks, nothing is saved; requires configuration authority","200",reference("RadioIdentification"))});
    paths["/api/v1/configuration/coordinators/identify"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("RadioIdentifyRequest"))});
    schemas["RadioReadRequest"] = object(
        json!({"coordinators":{"type":"array","maxItems":64,"items":{"type":"string","maxLength":4096},"description":"Found coordinators by their path, or host and port, as the last search found them"},
            "unknown":{"type":"boolean","description":"Also read USB devices of unknown kind"}}),
        &["coordinators"],
    );
    let step = object(
        json!({"ask":{"enum":["driver","console"]},"backend":{"enum":["","znp","ember","ezsp","zhs","espzb","deconz","xbee"]},
            "baud":{"type":"integer","minimum":9600,"maximum":2000000},"flow":{"enum":["none","software","hardware"]}}),
        &["ask", "backend", "baud", "flow"],
    );
    let mut read = schemas["RadioIdentification"].clone();
    read["properties"]["state"] = json!({"const":"read"});
    // The serial settings the radio answered with, or null.
    read["properties"]["serial"] = schemas["NetworkConfiguration"]["properties"]["serial"].clone();
    read["properties"]["asked"] = json!({"oneOf":[{"enum":["znp","ezsp","ember","espzb","zhs","deconz","xbee"]},{"const":null}],"description":"The driver asked when it answered"});
    read["properties"]["swept"] = json!({"oneOf":[{"type":"array","maxItems":64,"items":step.clone()},{"const":null}],"description":"Every step asked, when none answered"});
    read["properties"]["unknown"] = json!({"type":"boolean"});
    let required = read["required"]
        .as_array_mut()
        .expect("object schemas list their required properties");
    required.extend(["state", "serial", "asked", "swept", "unknown"].map(|f| json!(f)));
    let checking = object(
        json!({"state":{"const":"checking"},"step":step,"number":{"type":"integer","minimum":1},"steps":{"type":"integer","minimum":1}}),
        &["state"],
    );
    let failed = object(
        json!({"state":{"const":"failed"},"message":{"type":"string"}}),
        &["state", "message"],
    );
    let mut readings = vec![];
    for mut reading in [read, checking, failed] {
        reading["properties"]["label"] = json!({"type":"string","maxLength":4096});
        reading["properties"]["transport"] = json!({"type":"string","maxLength":4200});
        reading["required"]
            .as_array_mut()
            .expect("object schemas list their required properties")
            .extend([json!("label"), json!("transport")]);
        readings.push(reading);
    }
    schemas["RadioReading"] = json!({"oneOf":readings});
    schemas["RadioReadingUpdate"] = object(
        json!({"key":{"type":"string","maxLength":4096},"unknown_kind":{"type":"boolean"},
            "readings":{"type":"array","maxItems":4,"items":reference("RadioReading")}}),
        &["key", "unknown_kind", "readings"],
    );
    paths["/api/v1/configuration/coordinators/read"] = json!({"post":{
        "summary":"Read which firmware the radios of found coordinators run, as newline-delimited JSON: one RadioReadingUpdate per line each time a coordinator's readings change, until every radio is read; read-only, nothing is saved; requires configuration authority",
        "requestBody":{"required":true,"content":content(reference("RadioReadRequest"))},
        "responses":{"200":{"description":"Newline-delimited RadioReadingUpdate objects","content":{"application/x-ndjson":{"schema":reference("RadioReadingUpdate")}}},
            "default":{"description":"Structured API error","content":content(reference("Error"))}}}});
    schemas["ConfigurationIssue"] = object(
        json!({"code":{"type":"string"},"path":{"type":"string"},"message":{"type":"string"},"line":{"type":["integer","null"],"minimum":1},"column":{"type":["integer","null"],"minimum":1}}),
        &["code", "path", "message", "line", "column"],
    );
    schemas["ConfigurationChange"] = object(
        json!({"path":{"type":"string"},"activation":{"enum":["live","restart"]}}),
        &["path", "activation"],
    );
    let count = json!({"type":"integer","minimum":0});
    schemas["ConfigurationResources"] = object(
        json!({"configured_networks":count,"running_networks":count,"start_with_gateway":count,"saved_networks":count,"saved_network_limit":count,"registered_devices":count,"device_limit":count,"accepted_operations":count,"operation_limit":count,"io_threads":count,"blocking_threads":count}),
        &[
            "configured_networks",
            "running_networks",
            "start_with_gateway",
            "saved_networks",
            "saved_network_limit",
            "registered_devices",
            "device_limit",
            "accepted_operations",
            "operation_limit",
            "io_threads",
            "blocking_threads",
        ],
    );
    schemas["ConfigurationReview"] = object(
        json!({"valid":{"type":"boolean"},"errors":{"type":"array","items":reference("ConfigurationIssue")},"current_revision":revision,"current_fingerprint":digest,"candidate_fingerprint":{"oneOf":[digest,{"type":"null"}]},"restart_required":{"type":"boolean"},"changes":{"type":"array","items":reference("ConfigurationChange")},"resource_estimate":{"oneOf":[reference("ConfigurationResources"),{"type":"null"}]},"apply_available":{"type":"boolean"},"external_checks_performed":{"const":false},"activation_checks_complete":{"const":false},"draft":{"oneOf":[reference("ConfigurationDraft"),{"type":"null"}]}}),
        &[
            "valid",
            "current_revision",
            "errors",
            "current_fingerprint",
            "candidate_fingerprint",
            "restart_required",
            "changes",
            "resource_estimate",
            "apply_available",
            "external_checks_performed",
            "activation_checks_complete",
        ],
    );
    schemas["ConfigurationView"] = object(
        json!({"revision":revision,"configuration":{"type":"object"},"document":text,"fingerprint":digest,"apply_available":{"type":"boolean"},"network_options":reference("NetworkConfigurationOptions")}),
        &[
            "revision",
            "configuration",
            "document",
            "fingerprint",
            "apply_available",
        ],
    );
    schemas["NetworkConfigurationOptions"] = object(
        json!({
            "drivers":{"type":"array","maxItems":8,"items":object(json!({"id":{"enum":["znp","ezsp","ember","espzb","zhs","deconz","xbee","emulator"]},"compiled":{"type":"boolean"},"transmit_power_management":{"type":"boolean"},"channel_management":{"type":"boolean"}}),&["id","compiled","transmit_power_management","channel_management"])},
            "serial_available":{"type":"boolean"},"baud_rates":{"type":"array","maxItems":10,"items":{"type":"integer","minimum":9600,"maximum":2000000}},
            "flow_control":{"type":"array","maxItems":3,"items":{"enum":["none","software","hardware"]}},
            "network_address":{"const":"IP address and port"},"native_modes":{"type":"array","items":{"const":"attach"},"maxItems":1},
            "channel_management":{"const":true},"transmit_power_management":{"const":true},"per_network_logging":{"const":true}
        }),
        &[
            "drivers",
            "serial_available",
            "baud_rates",
            "flow_control",
            "network_address",
            "native_modes",
            "channel_management",
            "transmit_power_management",
            "per_network_logging",
        ],
    );
    paths["/api/v1/configuration/networks/validate"] = json!({"post":operation("Validate one typed coordinator edit using current configuration and capacity","200",reference("ConfigurationReview"))});
    paths["/api/v1/configuration/networks/validate"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("NetworkConfigurationDraft"))});
    paths["/api/v1/configuration"]["get"] = operation(
        "Read effective configuration; global read and configuration.manage required",
        "200",
        reference("ConfigurationView"),
    );
    paths["/api/v1/configuration/validate"] = json!({"post":operation("Validate bounded TOML and current capacity without applying or probing connections","200",reference("ConfigurationReview"))});
    paths["/api/v1/configuration/previous"]["get"] = operation(
        "Read the previous retained configuration without activation; global configuration authority required",
        "200",
        reference("ConfigurationView"),
    );
    paths["/api/v1/configuration/validate"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("ConfigurationRequest"))});
    // Each section has the fields of its configuration-file table.
    let section = json!({"type":"object"});
    schemas["ConnectorsConfigurationDraft"] = object(
        json!({"settings":object(json!({"mqtt":section,"mcp":section,"zha":section}),&["mqtt","mcp","zha"]),
            "base_revision":revision,"base_fingerprint":digest}),
        &["settings", "base_revision"],
    );
    paths["/api/v1/configuration/connectors/review"] = json!({"post":operation("Validate the MQTT, MCP and ZHA connector sections against the current configuration and capacity","200",reference("ConfigurationReview"))});
    paths["/api/v1/configuration/connectors/review"]["post"]["requestBody"] =
        json!({"required":true,"content":content(reference("ConnectorsConfigurationDraft"))});
}
