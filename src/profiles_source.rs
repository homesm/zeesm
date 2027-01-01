//! Compile the fixed authoring schema at build time; no runtime schema cache or retrieval.
use super::*;

#[jsonschema::validator(
    path = "schemas/profile-v1.schema.json",
    draft = Draft202012,
    methods = { is_valid = false, validate = true, iter_errors = false }
)]
struct SourceSchema;

pub(super) fn parse(source: &str) -> Result<Profile> {
    if source.len() > 65536 {
        bail!("profile exceeds 64 KiB");
    }
    // TOML input is bounded before parsing. Validate the original decoded
    // document, before serde defaults or typed conversion can hide a mistake.
    let value: Value = toml::from_str(source).context("invalid profile TOML")?;
    SourceSchema::validate(&value).map_err(|error| {
        // Untrusted field values can contain secrets or terminal controls.
        // Report only a bounded, escaped instance pointer and schema pointer.
        let pointer: String = error
            .instance_path()
            .to_string()
            .chars()
            .take(256)
            .collect();
        anyhow::anyhow!(
            "profile schema violation at {} (schema {})",
            json!(pointer),
            error.schema_path()
        )
    })?;
    let profile: Profile = serde_json::from_value(value).context("invalid profile fields")?;
    profile.validate()?;
    Ok(profile)
}
