//! Protected token hashes and public grants. Plain tokens exist only at issuance.
use crate::{
    config::Config,
    model::*,
    permissions::{Policy, SCOPES},
};
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub principal: String,
    pub generation: u64,
    token_hash: [u8; 32],
    pub scopes: Vec<String>,
    pub networks: Vec<Uuid>,
    pub resources: Vec<Uuid>,
    pub expires_at: Option<String>,
    pub created_at: String,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {
    pub request_id: Uuid,
    pub admit_before: String,
    pub principal: String,
    pub scopes: Vec<String>,
    #[serde(default)]
    pub networks: Vec<Uuid>,
    #[serde(default)]
    pub resources: Vec<Uuid>,
    #[serde(default)]
    pub expires_at: Option<String>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rotate {
    pub request_id: Uuid,
    pub admit_before: String,
    pub expected_revision: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub clear_expiry: bool,
}
#[derive(Deserialize, Serialize)]
pub struct Authentication {
    pub principal: String,
    pub generation: u64,
    pub epoch: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Authority {
    pub generation: u64,
    pub epoch: u64,
    /// Browser password sessions bind to the password generation, not a token.
    pub password: bool,
}
impl Authentication {
    pub fn authority(&self) -> Authority {
        Authority {
            generation: self.generation,
            epoch: self.epoch,
            password: false,
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub struct Registry(Vec<([u8; 32], String)>);

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
pub(crate) fn validate_grants(
    scopes: &[String],
    networks: &[Uuid],
    resources: &[Uuid],
    expiry: Option<&str>,
) -> Result<()> {
    if scopes
        .iter()
        .any(|s| s == crate::permissions::RETIRED_SCOPE)
    {
        bail!(
            "the confirm scope no longer exists; dangerous actions need only their own scope, so remove confirm from the credential's scopes"
        );
    }
    if scopes.is_empty()
        || scopes.len() > SCOPES.len()
        || scopes.iter().any(|s| !SCOPES.contains(&s.as_str()))
        || scopes
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != scopes.len()
        || networks.len() > 4
        || resources.len() > 1000
        || networks
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != networks.len()
        || resources
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != resources.len()
    {
        bail!("invalid credential grants");
    }
    if let Some(expiry) = expiry {
        if expiry.len() > 40 {
            bail!("invalid credential expiry");
        }
        DateTime::parse_from_rfc3339(expiry)?;
    }
    Ok(())
}
impl Issue {
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.principal) || ["admin", "mqtt"].contains(&self.principal.as_str()) {
            bail!("invalid or reserved principal");
        }
        validate_grants(
            &self.scopes,
            &self.networks,
            &self.resources,
            self.expires_at.as_deref(),
        )?;
        if self
            .expires_at
            .as_ref()
            .is_some_and(|e| DateTime::parse_from_rfc3339(e).is_ok_and(|t| t <= Utc::now()))
        {
            bail!("credential expiry must be in the future");
        }
        Ok(())
    }
    pub fn allocation_cost(&self) -> usize {
        self.admit_before.capacity()
            + self.principal.capacity()
            + self.expires_at.as_ref().map_or(0, String::capacity)
            + self.scopes.capacity() * std::mem::size_of::<String>()
            + self.scopes.iter().map(String::capacity).sum::<usize>()
            + (self.networks.capacity() + self.resources.capacity()) * std::mem::size_of::<Uuid>()
    }
}
impl Record {
    pub fn new(
        principal: String,
        generation: u64,
        scopes: Vec<String>,
        networks: Vec<Uuid>,
        resources: Vec<Uuid>,
        expires_at: Option<String>,
    ) -> (Self, String) {
        let token = hex::encode(rand::random::<[u8; 32]>());
        (
            Self {
                principal,
                generation,
                token_hash: Sha256::digest(token.as_bytes()).into(),
                scopes,
                networks,
                resources,
                expires_at,
                created_at: now(),
            },
            token,
        )
    }
    pub fn validate(&self) -> Result<()> {
        if !valid_name(&self.principal) || self.principal == "mqtt" || self.generation == 0 {
            bail!("invalid stored credential identity");
        }
        validate_grants(
            &self.scopes,
            &self.networks,
            &self.resources,
            self.expires_at.as_deref(),
        )?;
        if self.principal == "admin"
            && (self.scopes.len() != SCOPES.len()
                || !self.networks.is_empty()
                || !self.resources.is_empty())
        {
            bail!("invalid administrator grants");
        }
        if self.created_at.len() > 40 {
            bail!("invalid credential creation time");
        }
        DateTime::parse_from_rfc3339(&self.created_at)?;
        Ok(())
    }
    pub fn policy(&self) -> ApiResult<Policy> {
        if self
            .expires_at
            .as_ref()
            .is_some_and(|e| DateTime::parse_from_rfc3339(e).is_ok_and(|t| t <= Utc::now()))
        {
            return Err(unavailable());
        }
        Ok(Policy {
            admin: self.principal == "admin",
            scopes: self.scopes.clone(),
            networks: self.networks.clone(),
            resources: self.resources.clone(),
        })
    }
    pub fn public(&self, revoked: bool) -> Value {
        json!({"principal":self.principal,"revision":self.generation.to_string(),"scopes":self.scopes,
            "networks":self.networks,"resources":self.resources,"expires_at":self.expires_at,
            "created_at":self.created_at,"revoked":revoked,"source":"managed"})
    }
}
pub fn unavailable() -> ApiError {
    ApiError::new(401, "unauthenticated", "credential unavailable")
}
impl Registry {
    pub fn load(config: &Config) -> Result<Self> {
        let mut values = vec![];
        if let Some(path) = &config.api.token_file {
            let token = crate::permissions::read_token(path)?;
            values.push((Sha256::digest(token.as_bytes()).into(), "admin".into()));
        }
        for credential in &config.api.credentials {
            let token = crate::permissions::read_token(&credential.token_file)?;
            let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
            if values.iter().any(|(h, _)| *h == hash) {
                bail!("credential tokens must be unique");
            }
            values.push((hash, credential.principal.clone()));
        }
        Ok(Self(values))
    }
    pub fn authenticate(
        &self,
        inventory: &Inventory,
        hash: &[u8; 32],
    ) -> ApiResult<Authentication> {
        let mut found = None;
        for (expected, name) in &self.0 {
            if bool::from(expected.ct_eq(hash)) && !inventory.managed_credentials.contains_key(name)
            {
                found = Some(Authentication {
                    principal: name.clone(),
                    generation: 0,
                    epoch: 0,
                });
            }
        }
        for record in inventory.managed_credentials.values() {
            if bool::from(record.token_hash.ct_eq(hash)) {
                found = Some(Authentication {
                    principal: record.principal.clone(),
                    generation: record.generation,
                    epoch: 0,
                });
            }
        }
        found.ok_or_else(unavailable)
    }
}
pub fn generation(inventory: &Inventory, principal: &str) -> u64 {
    inventory
        .managed_credentials
        .get(principal)
        .map_or(0, |r| r.generation)
}
pub fn metadata(config: &Config, inventory: &Inventory, principal: &str) -> Option<Value> {
    let revoked = inventory.revoked_principals.contains(principal);
    if let Some(record) = inventory.managed_credentials.get(principal) {
        return Some(record.public(revoked));
    }
    if principal == "admin" {
        return config.api.token_file.as_ref().map(|_|json!({"principal":"admin","revision":"0","scopes":SCOPES,
            "networks":[],"resources":[],"expires_at":null,"created_at":null,"revoked":false,"source":"provisioned"}));
    }
    config
        .api
        .credentials
        .iter()
        .find(|c| c.principal == principal)
        .map(|c| {
            json!({"principal":c.principal,"revision":"0",
        "scopes":c.scopes,"networks":c.networks,"resources":c.resources,"expires_at":c.expires_at,
        "created_at":null,"revoked":revoked,"source":"provisioned"})
        })
}

pub fn validate_inventory(config: &Config, inventory: &Inventory) -> Result<()> {
    let names = config
        .api
        .credentials
        .iter()
        .map(|c| c.principal.as_str())
        .chain(inventory.managed_credentials.keys().map(String::as_str))
        .filter(|p| *p != "admin")
        .collect::<std::collections::BTreeSet<_>>();
    let grant_count = config
        .api
        .credentials
        .iter()
        .filter(|c| !inventory.managed_credentials.contains_key(&c.principal))
        .map(|c| c.resources.len())
        .sum::<usize>()
        + inventory
            .managed_credentials
            .values()
            .map(|c| c.resources.len())
            .sum::<usize>();
    let oauth_grants = if config.mcp.enabled {
        config
            .mcp
            .principals
            .iter()
            .map(|p| p.resources.len())
            .sum()
    } else {
        0
    };
    if grant_count + oauth_grants > 4000 {
        bail!("combined resource grant quota exceeds 4000 entries");
    }
    if names.len()
        + if config.mcp.enabled {
            config.mcp.principals.len()
        } else {
            0
        }
        > 64
    {
        bail!("combined credential quota exceeds 64 principals");
    }
    #[cfg(unix)]
    if config.api.token_file.is_none()
        && !inventory.managed_credentials.contains_key("admin")
        && !no_api()
        && config.api.unix_socket.as_os_str().is_empty()
    {
        bail!("administrator token or local Unix bootstrap socket required");
    }
    // Without Unix sockets the web UI's first-start setup code is the local bootstrap.
    #[cfg(not(unix))]
    if config.api.token_file.is_none()
        && !inventory.managed_credentials.contains_key("admin")
        && !no_api()
        && !config.ui.enabled
    {
        bail!("administrator token or the web UI required");
    }
    Ok(())
}
/// Set by a role that serves no HTTP API, such as HomeSM's module role: nobody signs in, so
/// the gateway needs no administrator credential.
static NO_API: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Marks this process as serving no HTTP API ([`NO_API`]).
pub fn serve_no_api() {
    NO_API.store(true, std::sync::atomic::Ordering::Relaxed);
}
fn no_api() -> bool {
    NO_API.load(std::sync::atomic::Ordering::Relaxed)
}
