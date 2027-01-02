//! Description of the gateway settings form. Kinds, limits, defaults and activation come
//! from the types, constants and review table the daemon validates with; tests below fail
//! when a configuration field is neither described nor assigned to another settings page.
use crate::{availability, backup_export, configuration::SECTIONS, device_setup};
use serde_json::{Value, json};

fn activation(path: &str) -> &'static str {
    let key = path.split('.').next().unwrap_or(path);
    match SECTIONS.iter().find(|(name, _)| *name == key) {
        Some((_, true)) => "restart",
        _ => "live",
    }
}
fn field(path: &str, kind: &str, extra: Value) -> Value {
    let mut value = json!({"path":path,"kind":kind,"activation":activation(path)});
    if let (Some(value), Value::Object(extra)) = (value.as_object_mut(), extra) {
        value.extend(extra);
    }
    value
}
fn range<T: Copy + Into<u64>>(range: &std::ops::RangeInclusive<T>) -> Value {
    json!({"min":(*range.start()).into(),"max":(*range.end()).into()})
}
fn merge(mut base: Value, extra: Value) -> Value {
    if let (Some(base), Value::Object(extra)) = (base.as_object_mut(), extra) {
        base.extend(extra);
    }
    base
}
/// Settings sections rendered as form fields, settings edited on other pages, and fixed values.
pub fn describe() -> Value {
    let availability = availability::Settings::default();
    let setup = device_setup::Settings::default();
    let backup = backup_export::Settings::default();
    json!({
        "sections":[
            {"id":"general","fields":[
                field("data_dir","directory",json!({"max_length":4096})),
            ]},
            {"id":"devices","fields":[
                field("availability.enabled","switch",json!({"default":availability.enabled})),
                field("availability.ping","switch",json!({"default":availability.ping})),
                field("availability.active_timeout_seconds","seconds",merge(range(&availability::ACTIVE_TIMEOUT_SECONDS),json!({"default":availability.active_timeout_seconds}))),
                field("availability.passive_timeout_seconds","seconds",merge(range(&availability::PASSIVE_TIMEOUT_SECONDS),json!({"default":availability.passive_timeout_seconds}))),
                field("device_setup.enabled","switch",json!({"default":setup.enabled})),
                field("device_setup.attempts","count",merge(range(&device_setup::ATTEMPTS),json!({"default":setup.attempts}))),
                field("ota.index_sources","list",json!({"max_items":crate::ota_index::SOURCES,"max_length":2048,"default":crate::ota_index::Settings::default().index_sources})),
                field("ota.image_hosts","list",json!({"max_items":crate::ota_index::HOSTS,"max_length":253,"default":[]})),
                field("ota.local_directories","list",json!({"max_items":crate::ota_local::DIRECTORIES,"max_length":1024,"absolute":true,"default":[]})),
            ]},
            {"id":"backup","fields":[
                field("backup.automatic_refresh","switch",json!({"default":backup.automatic_refresh})),
                field("backup.refresh_interval_seconds","seconds",merge(range(&backup_export::REFRESH_INTERVAL_SECONDS),json!({"default":backup.refresh_interval_seconds}))),
                field("backup.recipients","list",json!({"max_items":backup_export::RECIPIENTS,"max_length":backup_export::RECIPIENT_BYTES,"default":[]})),
                field("backup.restore_identity_file","file",json!({"optional":true,"absolute":true,"max_length":4096})),
                field("backup.mqtt_exports","switch",json!({"default":backup.mqtt_exports})),
                field("backup.mqtt_snapshots","switch",json!({"default":backup.mqtt_snapshots})),
                field("backup.mqtt_recovery","switch",json!({"default":backup.mqtt_recovery})),
            ]},
            {"id":"catalog","optional_group":"catalog_repository","fields":[
                field("catalog_repository.list_url","url",json!({"max_length":2048})),
                field("development_catalog","file",json!({"optional":true,"max_length":4096})),
            ]},
        ],
        "elsewhere":[
            {"id":"connectors","paths":["api","ui","mqtt","mcp","zha"]},
            {"id":"networks","paths":["networks","coordinators"]},
            // The Host stack page; builds without ZigbeeHostStack do not offer it.
            {"id":"host_stack","paths":["host_stack"],"available":cfg!(feature = "radio-zhs")},
        ],
        "fixed":["schema_version"],
        // Read from older files and ignored; never written or shown.
        "retired":["resource_profile"],
    })
}

#[cfg(test)]
mod tests {
    use super::describe;
    use serde::{Deserialize, de::Visitor};
    use std::collections::BTreeSet;

    /// Reads the field names a derived `Deserialize` declares, without a value.
    struct Capture<'a>(&'a mut &'static [&'static str]);
    impl<'de> serde::Deserializer<'de> for Capture<'_> {
        type Error = serde::de::value::Error;
        fn deserialize_struct<V: Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = fields;
            Err(serde::de::Error::custom("captured"))
        }
        fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not a struct"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
            byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum
            identifier ignored_any
        }
    }
    fn fields<'de, T: Deserialize<'de>>() -> &'static [&'static str] {
        let mut fields: &'static [&'static str] = &[];
        let _ = T::deserialize(Capture(&mut fields));
        assert!(!fields.is_empty());
        fields
    }
    fn described() -> BTreeSet<String> {
        let form = describe();
        let mut paths = BTreeSet::new();
        for section in form["sections"].as_array().unwrap() {
            for field in section["fields"].as_array().unwrap() {
                assert!(paths.insert(field["path"].as_str().unwrap().to_owned()));
            }
        }
        paths
    }

    #[test]
    fn every_configuration_field_has_a_form_field_or_another_page() {
        let form = describe();
        let paths = described();
        let elsewhere: Vec<&str> = form["elsewhere"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|s| s["paths"].as_array().unwrap())
            .chain(form["fixed"].as_array().unwrap())
            .chain(form["retired"].as_array().unwrap())
            .map(|v| v.as_str().unwrap())
            .collect();
        for key in fields::<crate::config::Config>() {
            let in_form = paths
                .iter()
                .any(|p| p == key || p.starts_with(&format!("{key}.")));
            assert!(
                in_form ^ elsewhere.contains(key),
                "`{key}` needs exactly one place in the settings form description"
            );
        }
        for (section, names) in [
            ("availability", fields::<crate::availability::Settings>()),
            ("device_setup", fields::<crate::device_setup::Settings>()),
            ("ota", fields::<crate::ota_index::Settings>()),
            ("backup", fields::<crate::backup_export::Settings>()),
            (
                "catalog_repository",
                fields::<crate::catalog_install::Repository>(),
            ),
        ] {
            for name in names {
                assert!(
                    paths.contains(&format!("{section}.{name}")),
                    "`{section}.{name}` is missing from the settings form"
                );
            }
        }
    }

    #[test]
    fn reviews_report_every_top_level_setting() {
        let form = describe();
        let reviewed: Vec<&str> = crate::configuration::SECTIONS
            .iter()
            .map(|(key, _)| *key)
            .chain(["api", "networks", "coordinators"])
            .chain(
                form["fixed"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .chain(form["retired"].as_array().unwrap())
                    .map(|v| v.as_str().unwrap()),
            )
            .collect();
        for key in fields::<crate::config::Config>() {
            assert!(reviewed.contains(key), "`{key}` changes are not reviewed");
        }
        for key in fields::<crate::config::Api>() {
            assert!(
                crate::configuration::API_SETTINGS
                    .iter()
                    .any(|(name, _)| name == key),
                "`api.{key}` changes are not reviewed"
            );
        }
    }

    #[test]
    fn defaults_pass_the_daemon_limits() {
        for section in describe()["sections"].as_array().unwrap() {
            for field in section["fields"].as_array().unwrap() {
                if let (Some(min), Some(max), Some(default)) = (
                    field["min"].as_u64(),
                    field["max"].as_u64(),
                    field["default"].as_u64(),
                ) {
                    assert!((min..=max).contains(&default), "{field}");
                }
            }
        }
    }
}
