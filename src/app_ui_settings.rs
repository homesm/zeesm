//! The caller's own web UI settings, read and replaced in storage outside the actor: the
//! actor only checks that the principal may read, so settings never occupy gateway memory
//! between requests.
use super::*;
use crate::storage::ui_settings::Request;
use crate::ui_settings::{Stored, Update};

impl App {
    /// The caller's settings, or the defaults at revision 0 when none are stored.
    pub async fn ui_settings(&self, principal: &str) -> ApiResult<Stored> {
        self.call(principal, Action::RequireScope("read")).await?;
        let request = Request::Read(principal.into());
        self.artifacts.store.ui_settings(request).await
    }
    /// Replace the caller's settings at the revision the caller read.
    pub async fn save_ui_settings(&self, principal: &str, update: Update) -> ApiResult<Stored> {
        self.call(principal, Action::RequireScope("read")).await?;
        let request = Request::Save(principal.into(), Box::new(update));
        self.artifacts.store.ui_settings(request).await
    }
}
