//! The owning application actor awaits at most one catalog job at a time.
//! Optional disk catalogs never parse records on the Tokio I/O thread.
use super::*;
use std::sync::Arc;
impl Catalog {
    /// Resolve or assign a device's plan with the gateway's local profiles as the second
    /// matching layer.
    pub async fn prepare_device(
        self: &Arc<Self>,
        local: &Arc<Catalog>,
        descriptor: &Descriptor,
        assignment: Option<&str>,
    ) -> Result<Option<Plan>> {
        if self.disk.is_none() {
            return match assignment {
                Some(id) => self.assigned_with(Some(local), descriptor, id).map(Some),
                None => self.resolve_with(Some(local), descriptor),
            };
        }
        let catalog = self.clone();
        let local = local.clone();
        let descriptor = descriptor.clone();
        let assignment = assignment.map(String::from);
        tokio::task::spawn_blocking(move || match assignment {
            Some(id) => catalog
                .assigned_with(Some(&local), &descriptor, &id)
                .map(Some),
            None => catalog.resolve_with(Some(&local), &descriptor),
        })
        .await?
    }
    pub async fn candidates_async(
        self: &Arc<Self>,
        local: &Arc<Catalog>,
        descriptor: &Descriptor,
    ) -> Result<Vec<serde_json::Value>> {
        if self.disk.is_none() {
            return Ok(self.candidates_with(Some(local), descriptor));
        }
        let catalog = self.clone();
        let local = local.clone();
        let descriptor = descriptor.clone();
        Ok(
            tokio::task::spawn_blocking(move || catalog.candidates_with(Some(&local), &descriptor))
                .await?,
        )
    }
}
