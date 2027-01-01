//! Authorize through compact metadata before loading a terminal operation body. Operations
//! that are no longer recent are found through the index and read from their stored rows.
use super::*;
use crate::operation_log::{Previous, Prior};
impl Actor {
    /// The operation this principal's request ID already admitted: from the index while it is
    /// recent, otherwise from its stored row.
    pub(super) async fn previous_request(
        &self,
        principal: &str,
        request: Uuid,
    ) -> ApiResult<Option<Previous>> {
        match self.operations.find(principal, request) {
            Prior::Recent(metadata) => Ok(Some(metadata.previous())),
            Prior::Unused => Ok(None),
            Prior::Stored => self
                .store
                .operation_request(principal, request)
                .await
                .map_err(|_| ApiError::unavailable())?
                .map(|(id, hash, status)| {
                    Previous::stored(id, &hash, &status).ok_or_else(ApiError::unavailable)
                })
                .transpose(),
        }
    }
    /// A retained operation with its principal and request digest: the running copy while it
    /// runs, otherwise its stored row. `None` when the index retains no such operation.
    pub(super) async fn retained_operation(&self, id: Uuid) -> ApiResult<Option<Operation>> {
        if let Some(active) = self.operations.get(&id) {
            return Ok(Some(active.clone()));
        }
        if self.operations.status(&id).is_none() {
            return Ok(None);
        }
        let row = self
            .store
            .operation_record(id)
            .await
            .map_err(|_| ApiError::unavailable())?;
        let mut op: Operation =
            serde_json::from_slice(&row.body).map_err(|_| ApiError::unavailable())?;
        if op.operation_id != id
            || self
                .operations
                .metadata(&id)
                .is_some_and(|m| m.request_id != op.request_id)
        {
            return Err(ApiError::unavailable());
        }
        op.principal_id = row.principal;
        op.request_hash = row.hash;
        Ok(Some(op))
    }
    pub(super) async fn operation_record(
        &self,
        principal: &str,
        policy: &crate::permissions::Policy,
        id: Uuid,
    ) -> ApiResult<Operation> {
        let not_found = || ApiError::new(404, "not_found", "operation not found");
        let visible = |owner: &str, target: &Target| {
            policy.admin || (owner == principal && policy.target(&self.inventory, target))
        };
        match self.operations.metadata(&id) {
            Some(metadata) if !visible(&metadata.principal_id, &metadata.target.target()) => {
                return Err(not_found());
            }
            Some(_) => {}
            None if self.operations.is_retired(&id) => {}
            None => return Err(not_found()),
        }
        let op = self
            .retained_operation(id)
            .await?
            .ok_or_else(ApiError::unavailable)?;
        // A retired operation's scope is checked on its stored row.
        if !visible(op.principal_id.as_str(), &op.target) {
            return Err(not_found());
        }
        Ok(op)
    }
    pub(super) async fn operation_object(
        &self,
        principal: &str,
        policy: &crate::permissions::Policy,
        id: &str,
    ) -> ApiResult<Value> {
        let id = id
            .parse::<Uuid>()
            .ok()
            .filter(|v| v.to_string() == id)
            .ok_or_else(|| ApiError::new(404, "not_found", "operation not found"))?;
        let op = self.operation_record(principal, policy, id).await?;
        Ok(json!(op))
    }
    pub(super) async fn operation_page(
        &self,
        principal: &str,
        policy: &crate::permissions::Policy,
    ) -> ApiResult<pages::Items> {
        let mut items = self.collect_page(std::iter::empty())?;
        // Selection keeps the sorted IDs the index retains; bodies are read in ID order at
        // most 32/1 MiB per worker job and charged to the existing frozen-snapshot pool before
        // retaining them. Another principal's rows are not read.
        items.reserve(self.operations.len() * std::mem::size_of::<Uuid>() + 128)?;
        let retained = self.operations.ids();
        let owner = (!policy.admin).then(|| principal.to_owned());
        let (mut after, mut listed) = (None, 0);
        loop {
            let rows = self
                .store
                .operation_page(after, owner.clone())
                .await
                .map_err(|_| ApiError::unavailable())?;
            let Some(last) = rows.last() else {
                break;
            };
            after = Some(last.id);
            for row in rows {
                if retained.binary_search(&row.id).is_err() {
                    continue;
                }
                listed += 1;
                if !(policy.admin
                    || (row.principal == principal && policy.target(&self.inventory, &row.target)))
                {
                    continue;
                }
                if let Some(active) = self.operations.get(&row.id) {
                    items.push(pages::encode(active)?)?;
                } else {
                    items.push(row.body)?;
                }
            }
        }
        // Every operation the index retains has its row.
        if policy.admin && listed != retained.len() {
            return Err(ApiError::unavailable());
        }
        Ok(items)
    }
}
