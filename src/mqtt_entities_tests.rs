use super::*;

const NETWORK: &str = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d";
fn context() -> Context<'static> {
    Context {
        network: NETWORK,
        base: "zeesm/net",
        prefix: "homeassistant",
        bridge: "zeesm/net/bridge/state",
        ota_updates: false,
        linkquality: true,
        health: false,
    }
}
fn resource(components: Value) -> Value {
    json!({"id":"r1","network_id":NETWORK,"name":"Kitchen","manufacturer":"Acme","model":"L1",
        "external_ids":{"ieee":"0x00124b0000000001"},"ha_exposure":"mqtt","components":components})
}
fn find<'a>(entities: &'a [Entity], topic: &str) -> &'a Value {
    &entities
        .iter()
        .find(|e| e.topic == topic)
        .unwrap_or_else(|| {
            panic!(
                "{topic} missing from {:?}",
                entities.iter().map(|e| &e.topic).collect::<Vec<_>>()
            )
        })
        .payload
}

#[test]
fn a_switch_level_and_colour_endpoint_is_one_json_light_with_physical_mireds() {
    let temperature = crate::color::capability("zeesm.color_temperature@1").unwrap();
    let mut temperature = temperature;
    temperature["commands"]["color.temperature.set"]["arguments"]["mired"] =
        json!({"type":"integer","minimum":153,"maximum":500});
    let r = resource(json!([
        {"id":"sw","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"lv","endpoint":1,"capabilities":[{"id":"zeesm.level"}]},
        {"id":"xy","endpoint":1,"capabilities":[{"id":"zeesm.color_xy"}]},
        {"id":"ct","endpoint":1,"capabilities":[temperature]}
    ]));
    let facts = json!({"firmware":"1.2.3","identify":true});
    let entities = plan(&r, &Value::Null, &facts, &context());
    let light = find(&entities, "homeassistant/light/zeesm_sw_light/config");
    assert_eq!(light["schema"], "json");
    assert_eq!(light["name"], Value::Null);
    assert_eq!(light["unique_id"], format!("zeesm_{NETWORK}_sw_light"));
    assert_eq!(light["state_topic"], "zeesm/net/0x00124b0000000001");
    assert_eq!(light["command_topic"], "zeesm/net/0x00124b0000000001/set");
    assert_eq!(light["brightness"], true);
    assert_eq!(light["brightness_scale"], 254);
    assert_eq!(light["supported_color_modes"], json!(["xy", "color_temp"]));
    assert_eq!(
        (light["min_mireds"].clone(), light["max_mireds"].clone()),
        (json!(153), json!(500))
    );
    assert_eq!(light["device"]["sw_version"], "1.2.3");
    assert_eq!(
        light["device"]["via_device"],
        format!("zeesm_bridge_{NETWORK}")
    );
    assert_eq!(
        light["device"]["identifiers"],
        json!([format!("zeesm_{NETWORK}_r1")])
    );
    assert_eq!(light["origin"]["name"], "zeesm");
    assert_eq!(light["availability_mode"], "all");
    // The switch and level are part of the light, not entities of their own.
    assert!(
        !entities
            .iter()
            .any(|e| e.topic.contains("/switch/") || e.topic.contains("/number/"))
    );
    let identify = find(&entities, "homeassistant/button/zeesm_r1_identify/config");
    assert_eq!(identify["device_class"], "identify");
    assert_eq!(identify["payload_press"], "{\"identify\":\"identify\"}");
    let lqi = find(
        &entities,
        "homeassistant/sensor/zeesm_r1_linkquality/config",
    );
    assert_eq!(lqi["entity_category"], "diagnostic");
    assert_eq!(lqi["enabled_by_default"], false);
}

#[test]
fn single_value_components_keep_their_unique_ids_and_settings_become_config_entities() {
    let lock = crate::model::capability("zeesm.lock@1");
    let r = resource(json!([
        {"id":"sw","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"t","endpoint":1,"capabilities":[{"id":"zeesm.temperature"}]},
        {"id":"lock","endpoint":1,"capabilities":[lock]}
    ]));
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    // One value per component: the identifier these entities had before.
    let switch = find(&entities, "homeassistant/switch/zeesm_sw/config");
    assert_eq!(switch["unique_id"], format!("zeesm_{NETWORK}_sw"));
    assert_eq!(switch["payload_on"], "{\"state\":\"ON\"}");
    let temperature = find(&entities, "homeassistant/sensor/zeesm_t/config");
    assert_eq!(temperature["device_class"], "temperature");
    assert_eq!(temperature["state_class"], "measurement");
    assert_eq!(temperature["unit_of_measurement"], "°C");
    // The lock answers to `action_state` because the switch owns `state`.
    let entity = find(&entities, "homeassistant/lock/zeesm_lock_lock/config");
    assert_eq!(entity["payload_lock"], "{\"action_state\":\"LOCK\"}");
    assert_eq!(entity["value_template"], "{{ value_json.lock_state }}");
    assert_eq!(entity["state_locked"], "locked");
    let volume = find(
        &entities,
        "homeassistant/select/zeesm_lock_sound_volume/config",
    );
    assert_eq!(volume["entity_category"], "config");
    assert_eq!(
        volume["options"],
        json!(["silent_mode", "low_volume", "high_volume"])
    );
    let relock = find(
        &entities,
        "homeassistant/number/zeesm_lock_auto_relock_time/config",
    );
    assert_eq!(
        (relock["min"].as_f64(), relock["max"].as_f64()),
        (Some(0.0), Some(3600.0))
    );
    assert_eq!(relock["unit_of_measurement"], "s");
    let door = find(
        &entities,
        "homeassistant/sensor/zeesm_lock_door_state/config",
    );
    assert_eq!(door["device_class"], "enum");
    assert!(door.get("state_class").is_none());
}

#[test]
fn a_switch_keeps_its_entity_and_gains_its_power_on_behavior_as_a_config_select() {
    let power_on = crate::model::capability("zeesm.power_on@1");
    let r = resource(json!([
        {"id":"sw","endpoint":1,"capabilities":[{"id":"zeesm.switch"},power_on]}
    ]));
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    let switch = find(&entities, "homeassistant/switch/zeesm_sw/config");
    assert_eq!(switch["unique_id"], format!("zeesm_{NETWORK}_sw"));
    assert_eq!(switch["payload_on"], "{\"state\":\"ON\"}");
    let select = find(
        &entities,
        "homeassistant/select/zeesm_sw_power_on_behavior/config",
    );
    assert_eq!(select["entity_category"], "config");
    assert_eq!(
        select["options"],
        json!(["off", "on", "toggle", "previous"])
    );
    assert_eq!(
        select["command_template"],
        "{\"power_on_behavior\": {{ value | tojson }}}"
    );
}

#[test]
fn thermostat_fan_cover_siren_and_metering_use_their_home_assistant_components() {
    let r = resource(json!([
        {"id":"th","endpoint":1,"capabilities":[crate::model::capability("zeesm.thermostat@1")]},
        {"id":"fan","endpoint":1,"capabilities":[crate::model::capability("zeesm.fan@1")]},
        {"id":"cv","endpoint":2,"capabilities":[crate::model::capability("zeesm.cover@1")]},
        {"id":"wd","endpoint":3,"capabilities":[crate::model::capability("zeesm.warning_device@1")]},
        {"id":"mt","endpoint":4,"capabilities":[crate::model::capability("zeesm.metering@1")]},
        {"id":"ias","endpoint":5,"capabilities":[crate::model::capability("zeesm.ias_zone@1")]}
    ]));
    let state = json!({"ias/zone_type":{"value":"water","quality":"known"}});
    let entities = plan(&r, &state, &json!({}), &context());
    let climate = find(&entities, "homeassistant/climate/zeesm_th_climate/config");
    assert_eq!(
        climate["temperature_command_template"],
        "{\"heating_setpoint\": {{ value }}}"
    );
    assert_eq!(
        climate["mode_command_template"],
        "{\"system_mode\": {{ value | tojson }}}"
    );
    assert_eq!(
        climate["modes"],
        json!(["off", "auto", "cool", "heat", "dry", "fan_only"])
    );
    assert_eq!(
        climate["fan_mode_command_template"],
        "{\"fan_mode\": {{ value | tojson }}}"
    );
    assert!(
        climate["action_template"]
            .as_str()
            .unwrap()
            .contains("heating")
    );
    // The fan belongs to the thermostat; the cooling setpoint stays a number.
    assert!(!entities.iter().any(|e| e.topic.contains("/fan/")));
    find(
        &entities,
        "homeassistant/number/zeesm_th_cooling_setpoint/config",
    );
    let cover = find(&entities, "homeassistant/cover/zeesm_cv_cover/config");
    assert_eq!(cover["payload_open"], "{\"state\":\"OPEN\"}");
    assert_eq!(
        cover["set_position_template"],
        "{\"position\": {{ position }}}"
    );
    assert_eq!(
        cover["tilt_command_template"],
        "{\"tilt\": {{ tilt_position }}}"
    );
    let siren = find(&entities, "homeassistant/siren/zeesm_wd_siren/config");
    assert!(
        siren["available_tones"]
            .as_array()
            .unwrap()
            .contains(&json!("fire"))
    );
    assert_eq!(
        siren["command_off_template"],
        "{\"warning\": {\"mode\": \"stop\"}}"
    );
    let energy = find(
        &entities,
        "homeassistant/sensor/zeesm_mt_summation_delivered/config",
    );
    assert_eq!(energy["device_class"], "energy");
    assert_eq!(energy["state_class"], "total_increasing");
    let alarm = find(
        &entities,
        "homeassistant/binary_sensor/zeesm_ias_alarm/config",
    );
    assert_eq!(alarm["device_class"], "moisture");
    let test = find(
        &entities,
        "homeassistant/button/zeesm_ias_trigger_selftest/config",
    );
    assert_eq!(test["payload_press"], "{\"trigger_selftest\":\"test\"}");
}

#[test]
fn button_actions_become_an_event_entity_and_one_device_trigger_each() {
    let r = resource(json!([
        {"id":"b","key":"remote","endpoint":1,"capabilities":[{"id":"zeesm.button",
            "events":{"action":{"properties":{"action":{"enum":["on","off","brightness move up"]}}}}}]}
    ]));
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    let event = find(&entities, "homeassistant/event/zeesm_r1_action/config");
    assert_eq!(
        event["event_types"],
        json!(["brightness move up", "off", "on"])
    );
    let on = find(
        &entities,
        "homeassistant/device_automation/zeesm_r1_action_on/config",
    );
    assert_eq!(on["automation_type"], "trigger");
    assert_eq!(on["subtype"], "on");
    assert_eq!(on["payload"], "on");
    assert_eq!(on["topic"], "zeesm/net/0x00124b0000000001");
    // An action name outside the object ID alphabet gets a digest.
    assert!(entities.iter().any(|e| {
        e.topic
            .starts_with("homeassistant/device_automation/zeesm_r1_action_h")
            && e.payload["subtype"] == "brightness move up"
    }));
    assert!(entities.iter().all(|e| {
        crate::mqtt_discovery::DOMAINS
            .iter()
            .any(|d| e.topic.split('/').nth(1) == Some(*d))
    }));
}

#[test]
fn several_lights_publish_endpoint_state_under_one_endpoint_keys() {
    let r = resource(json!([
        {"id":"s1","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"l1","endpoint":1,"capabilities":[{"id":"zeesm.level"}]},
        {"id":"s2","endpoint":2,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"l2","endpoint":2,"capabilities":[{"id":"zeesm.level"}]}
    ]));
    let fields = crate::mqtt_model::fields(&r, &Value::Null);
    let lights = lights(&r, &fields);
    assert_eq!(lights.len(), 2);
    assert!(lights.iter().all(|l| l.own_topic));
    let mut data = serde_json::Map::new();
    data.insert("state_2".into(), json!("ON"));
    data.insert("brightness_2".into(), json!(77));
    data.insert("state_1".into(), json!("OFF"));
    assert_eq!(
        lights[1].state(&data),
        json!({"state":"ON","brightness":77})
    );
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    let second = find(&entities, "homeassistant/light/zeesm_s2_light/config");
    assert_eq!(second["state_topic"], "zeesm/net/0x00124b0000000001/2");
    assert_eq!(
        second["command_topic"],
        "zeesm/net/0x00124b0000000001/2/set"
    );
    assert_eq!(second["name"], "Light 2");
}

#[test]
fn the_bridge_device_reports_connection_version_and_pairing() {
    let entities = bridge(&context(), "zeesm Test");
    let connection = find(
        &entities,
        &format!("homeassistant/binary_sensor/zeesm_bridge_{NETWORK}_connection_state/config"),
    );
    assert_eq!(connection["device_class"], "connectivity");
    assert_eq!(connection["state_topic"], "zeesm/net/bridge/state");
    let join = find(
        &entities,
        &format!("homeassistant/switch/zeesm_bridge_{NETWORK}_permit_join/config"),
    );
    assert_eq!(
        join["command_topic"],
        "zeesm/net/bridge/request/permit_join"
    );
    assert_eq!(join["payload_on"], "{\"time\": 254}");
    // Restart and log level reach the `restart` and `options` requests.
    let restart = find(
        &entities,
        &format!("homeassistant/button/zeesm_bridge_{NETWORK}_restart/config"),
    );
    assert_eq!(restart["command_topic"], "zeesm/net/bridge/request/restart");
    assert_eq!(restart["payload_press"], "");
    assert_eq!(restart["device_class"], "restart");
    let level = find(
        &entities,
        &format!("homeassistant/select/zeesm_bridge_{NETWORK}_log_level/config"),
    );
    assert_eq!(level["state_topic"], "zeesm/net/bridge/info");
    assert_eq!(level["command_topic"], "zeesm/net/bridge/request/options");
    assert_eq!(
        level["options"],
        json!(["error", "warning", "info", "debug"])
    );
    // The rendered command is the request `options` accepts.
    let command = level["command_template"]
        .as_str()
        .unwrap()
        .replace("{{ value }}", "warning");
    let request: Value = serde_json::from_str(&command).unwrap();
    assert_eq!(
        Value::Object(crate::mqtt_management::options::parse(&request).unwrap()),
        json!({"logging":{"level":"warn"}})
    );
}

#[test]
fn health_reports_add_coordinator_and_gateway_sensors_to_the_bridge() {
    let off = bridge(&context(), "zeesm Test");
    assert_eq!(off.len(), 5);
    let on = bridge(
        &Context {
            health: true,
            ..context()
        },
        "zeesm Test",
    );
    assert_eq!(on.len(), 16);
    let sensor = |role: &str| {
        find(
            &on,
            &format!("homeassistant/sensor/zeesm_bridge_{NETWORK}_{role}/config"),
        )
    };
    let memory = sensor("memory_used");
    assert_eq!(memory["state_topic"], "zeesm/net/bridge/health");
    assert_eq!(
        memory["value_template"],
        "{{ (value_json.process.memory_used_mb) if value_json is defined and value_json.process.memory_used_mb is not none else 'None' }}"
    );
    assert_eq!(memory["unit_of_measurement"], "MiB");
    assert_eq!(memory["device_class"], "data_size");
    assert_eq!(memory["availability_topic"], "zeesm/net/bridge/state");
    assert_eq!(memory["entity_category"], "diagnostic");
    assert_eq!(sensor("started")["device_class"], "timestamp");
    assert_eq!(sensor("cpu")["unit_of_measurement"], "%");
    // The PAN ID shows as hexadecimal digits.
    let pan = sensor("pan_id");
    assert_eq!(pan["state_topic"], "zeesm/net/bridge/info");
    assert_eq!(
        pan["value_template"],
        "{{ ('0x%04x' % value_json.network.pan_id) if value_json is defined and value_json.network.pan_id is not none else 'None' }}"
    );
}

#[test]
fn calibrating_curtain_motors_get_a_calibrate_button_mapped_to_the_vendor_action() {
    let model = crate::vendor_lumi_reports::zigbee_models()
        .find(|m| {
            crate::vendor::matching("LUMI", m)
                .is_some_and(|v| v.has(crate::vendor_lumi_reports::AUTO_CALIBRATION))
        })
        .unwrap();
    let vendor = crate::vendor::matching("LUMI", model).unwrap();
    let r = resource(json!([{"id":"v","endpoint":1,"capabilities":[vendor.capability()]}]));
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    let button = find(&entities, "homeassistant/button/zeesm_v_calibrate/config");
    assert_eq!(button["payload_press"], "{\"calibrate\":\"calibrate\"}");
    assert_eq!(button["entity_category"], "config");
    let operations =
        crate::mqtt_model::commands(&r, "set", &json!({"calibrate":"calibrate"}), None).unwrap();
    assert_eq!(operations.len(), 1);
    assert_eq!(operations[0].action, "vendor.calibrate");
    assert!(crate::mqtt_model::commands(&r, "set", &json!({"calibrate":"now"}), None).is_err());
    // A device without the feature has neither the button nor the command.
    let plain = crate::vendor::matching("LUMI", "lumi.sensor_magnet.aq2").unwrap();
    let r = resource(json!([{"id":"v","endpoint":1,"capabilities":[plain.capability()]}]));
    assert!(
        !plan(&r, &Value::Null, &json!({}), &context())
            .iter()
            .any(|e| e.topic.contains("calibrate"))
    );
    assert!(
        crate::mqtt_model::commands(&r, "set", &json!({"calibrate":"calibrate"}), None).is_err()
    );
}

#[test]
fn starkvind_purifier_is_a_fan_with_preset_modes_and_readings() {
    let vendor = crate::vendor::matching("IKEA of Sweden", "STARKVIND Air purifier").unwrap();
    let r = resource(json!([{"id":"v","endpoint":1,"capabilities":[vendor.capability()]}]));
    let entities = plan(&r, &Value::Null, &json!({}), &context());
    let fan = find(&entities, "homeassistant/fan/zeesm_v_fan/config");
    assert_eq!(fan["state_value_template"], "{{ value_json.fan_state }}");
    assert_eq!(fan["payload_on"], "{\"fan_state\":\"ON\"}");
    assert_eq!(fan["payload_off"], "{\"fan_state\":\"OFF\"}");
    assert_eq!(
        fan["preset_modes"],
        json!(["auto", "1", "2", "3", "4", "5", "6", "7", "8", "9"])
    );
    assert_eq!(
        fan["preset_mode_command_template"],
        "{\"fan_mode\": {{ value | tojson }}}"
    );
    // The fan's two settings are the fan; readings and settings keep their own entities.
    assert!(
        !entities.iter().any(
            |e| e.topic.ends_with("_fan_mode/config") || e.topic.ends_with("_fan_state/config")
        )
    );
    let pm25 = find(&entities, "homeassistant/sensor/zeesm_v_pm25/config");
    assert_eq!(pm25["device_class"], "pm25");
    assert_eq!(pm25["unit_of_measurement"], "µg/m³");
    let filter = find(
        &entities,
        "homeassistant/binary_sensor/zeesm_v_replace_filter/config",
    );
    assert_eq!(filter["payload_on"], "true");
    assert_eq!(filter["state_topic"], "zeesm/net/0x00124b0000000001");
    let quality = find(&entities, "homeassistant/sensor/zeesm_v_air_quality/config");
    assert_eq!(quality["device_class"], "enum");
    // Zigbee2MQTT requests switch the fan and choose its mode.
    let operations =
        crate::mqtt_model::commands(&r, "set", &json!({"fan_state":"ON"}), None).unwrap();
    assert_eq!(
        (operations[0].action.as_str(), &operations[0].arguments),
        ("vendor.set", &json!({"fan_state":"ON"}))
    );
    let exposes = crate::mqtt_model::exposes(&r, &Value::Null);
    let quality = exposes.iter().find(|e| e["name"] == "air_quality").unwrap();
    assert_eq!(quality["type"], "enum");
    assert_eq!(quality["access"], 5);
    let state = exposes.iter().find(|e| e["name"] == "fan_state").unwrap();
    assert_eq!(
        (state["type"].clone(), state["values"].clone()),
        (json!("enum"), json!(["ON", "OFF"]))
    );
}

#[test]
fn per_endpoint_vendor_settings_name_their_endpoint() {
    // SONOFF MINI-ZB2GS: the external trigger mode of each of its two relays (`l1`, `l2`).
    let vendor = crate::vendor::matching("SONOFF", "MINI-ZB2GS").unwrap();
    let capability = vendor.capability();
    let second = &capability["properties"]["external_trigger_mode_l2"];
    assert_eq!(second["endpoint"], 2, "{capability}");
    assert_eq!(second["endpoint_name"], "l2");
    assert_eq!(second["label"], "external trigger mode (l2)");
    assert!(
        capability["properties"]["turbo_mode"]
            .get("endpoint")
            .is_none()
    );
    let r = resource(json!([{"id":"v","endpoint":1,"capabilities":[capability]}]));
    let operations = crate::mqtt_model::commands(
        &r,
        "set",
        &json!({"external_trigger_mode_l2":"pulse"}),
        None,
    )
    .unwrap();
    assert_eq!(
        operations[0].arguments,
        json!({"external_trigger_mode_l2":"pulse"})
    );
}

#[test]
fn every_planned_topic_fits_the_ledger_under_the_longest_prefix() {
    let r = resource(json!([
        {"id":"sw","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"cv","endpoint":2,"capabilities":[crate::model::capability("zeesm.cover@1")]},
        {"id":"b","endpoint":3,"capabilities":[{"id":"zeesm.button",
            "events":{"action":{"properties":{"action":{"enum":["on","a rather long action name beyond the object id limit"]}}}}}]}
    ]));
    let mut long = context();
    long.prefix = "a-very_long-discovery-prefix-of-sixty-four-characters-0123456789";
    assert_eq!(long.prefix.len(), 64);
    let entities = plan(
        &r,
        &Value::Null,
        &json!({"identify":true,"ota":true}),
        &long,
    );
    assert!(entities.len() > 6);
    for entity in &entities {
        assert!(entity.topic.len() <= 192, "{}", entity.topic);
        assert!(
            crate::mqtt_discovery::valid_topic(&entity.topic),
            "{}",
            entity.topic
        );
    }
}

/// A device brought over from Zigbee2MQTT keeps the unique IDs, discovery topics and device
/// identifier Zigbee2MQTT gave it, so Home Assistant updates those entities in place.
#[test]
fn zigbee2mqtt_identities_keep_unique_ids_topics_and_the_device() {
    let r = resource(json!([
        {"id":"sw","endpoint":1,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"lv","endpoint":1,"capabilities":[{"id":"zeesm.level"}]},
        {"id":"t","endpoint":1,"capabilities":[{"id":"zeesm.temperature"}]},
        {"id":"b","endpoint":2,"capabilities":[{"id":"zeesm.button",
            "events":{"action":{"properties":{"action":{"enum":["single","double tap"]}}}}}]}
    ]));
    let facts = json!({"identify":true,"identity":{"zigbee2mqtt":"z2m/home"}});
    let entities = plan(&r, &Value::Null, &facts, &context());
    let light = find(
        &entities,
        "homeassistant/light/0x00124b0000000001/light/config",
    );
    assert_eq!(light["unique_id"], "0x00124b0000000001_light_z2m/home");
    assert_eq!(
        light["device"]["identifiers"],
        json!([
            "zigbee2mqtt_0x00124b0000000001",
            format!("zeesm_{NETWORK}_r1")
        ])
    );
    let temperature = find(
        &entities,
        "homeassistant/sensor/0x00124b0000000001/temperature/config",
    );
    assert_eq!(
        temperature["unique_id"],
        "0x00124b0000000001_temperature_z2m/home"
    );
    find(
        &entities,
        "homeassistant/sensor/0x00124b0000000001/linkquality/config",
    );
    find(
        &entities,
        "homeassistant/button/0x00124b0000000001/identify/config",
    );
    find(
        &entities,
        "homeassistant/event/0x00124b0000000001/action/config",
    );
    // A trigger whose action is outside the topic alphabet keeps zeesm's own record.
    let trigger = find(
        &entities,
        "homeassistant/device_automation/0x00124b0000000001/action_single/config",
    );
    assert_eq!(trigger["subtype"], "single");
    assert!(trigger.get("unique_id").is_none());
    assert!(entities.iter().any(|e| {
        e.topic
            .starts_with("homeassistant/device_automation/zeesm_r1_action_")
    }));
    for entity in &entities {
        assert!(
            crate::mqtt_discovery::valid_topic(&entity.topic),
            "{}",
            entity.topic
        );
    }
    // Without the identity the same device keeps zeesm's own IDs.
    let own = plan(&r, &Value::Null, &json!({"identify":true}), &context());
    let light = find(&own, "homeassistant/light/zeesm_sw_light/config");
    assert_eq!(light["unique_id"], format!("zeesm_{NETWORK}_sw_light"));
}

/// A device that ZHA presented gets the entity IDs ZHA's entities had, each once, and its
/// area as the suggested area; entities without a matching ZHA entity keep zeesm's naming.
#[test]
fn zha_identities_name_entities_once_and_suggest_the_area() {
    let r = resource(json!([
        {"id":"sw","endpoint":11,"capabilities":[{"id":"zeesm.switch"}]},
        {"id":"lv","endpoint":11,"capabilities":[{"id":"zeesm.level"}]},
        {"id":"t","endpoint":1,"capabilities":[{"id":"zeesm.temperature"}]},
        {"id":"h","endpoint":1,"capabilities":[{"id":"zeesm.humidity"}]}
    ]));
    let identity = json!({"area":"Kitchen","zha":{
        "light:11":"light.kitchen_lamp",
        "sensor:1-1026":"sensor.kitchen_temperature",
        "switch:11":"switch.not_this_one"}});
    let facts = json!({"identity":identity});
    let entities = plan(&r, &Value::Null, &facts, &context());
    let light = find(&entities, "homeassistant/light/zeesm_sw_light/config");
    assert_eq!(light["default_entity_id"], "light.kitchen_lamp");
    assert_eq!(light["object_id"], "kitchen_lamp");
    assert_eq!(light["unique_id"], format!("zeesm_{NETWORK}_sw_light"));
    assert_eq!(light["device"]["suggested_area"], "Kitchen");
    assert_eq!(
        light["device"]["identifiers"],
        json!([format!("zeesm_{NETWORK}_r1")])
    );
    let temperature = find(&entities, "homeassistant/sensor/zeesm_t/config");
    assert_eq!(
        temperature["default_entity_id"],
        "sensor.kitchen_temperature"
    );
    let humidity = find(&entities, "homeassistant/sensor/zeesm_h/config");
    assert!(humidity.get("default_entity_id").is_none());
    // The light took the endpoint's entity ID; no switch entity exists to take the other.
    assert_eq!(
        entities
            .iter()
            .filter(|e| e.payload.get("default_entity_id").is_some())
            .count(),
        2
    );
}
