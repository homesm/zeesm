//! Web UI settings, one row per principal that saved them. A row is read when that principal's
//! UI asks for it and replaced only at the revision the UI read, so two open pages cannot
//! overwrite each other unnoticed. Rows stay when a credential is revoked; the table holds at
//! most `PRINCIPALS` rows. Archives leave them out: they are personal preferences, not gateway
//! state, and a restored gateway starts every principal with the defaults.
use super::*;
use crate::model::{ApiError, ApiResult};
use crate::ui_settings::{DOCUMENT_BYTES, PRINCIPALS, Settings, Stored, Update};

pub(super) const TABLE: &str = "CREATE TABLE ui_settings (principal TEXT PRIMARY KEY, revision INTEGER NOT NULL, body TEXT NOT NULL) WITHOUT ROWID";

pub(crate) enum Request {
    Read(String),
    Save(String, Box<Update>),
}
impl Request {
    pub(crate) fn read_only(&self) -> bool {
        matches!(self, Self::Read(_))
    }
}

pub(super) fn apply(conn: &mut Connection, request: Request) -> ApiResult<Stored> {
    match request {
        Request::Read(principal) => read(conn, &principal).map_err(|error| {
            tracing::error!(%error, "reading UI settings failed");
            ApiError::unavailable()
        }),
        Request::Save(principal, update) => save(conn, &principal, *update),
    }
}

fn row(conn: &Connection, principal: &str) -> Result<Option<(i64, String)>> {
    anyhow::ensure!(
        !principal.is_empty() && principal.len() <= 128,
        "principal name out of bounds"
    );
    let row: Option<(i64, i64, String)> = conn
        .prepare_cached(
            "SELECT revision, length(CAST(body AS BLOB)), body FROM ui_settings WHERE principal=?1",
        )?
        .query_row([principal], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    row.map(|(revision, length, body)| {
        anyhow::ensure!(
            revision > 0 && length <= DOCUMENT_BYTES as i64,
            "stored UI settings out of bounds"
        );
        Ok((revision, body))
    })
    .transpose()
}

fn read(conn: &Connection, principal: &str) -> Result<Stored> {
    let Some((revision, body)) = row(conn, principal)? else {
        return Ok(Stored {
            revision: 0,
            settings: Settings::default(),
        });
    };
    let mut document: serde_json::Value = serde_json::from_str(&body)?;
    crate::ui_settings::upgrade(&mut document);
    let settings: Settings = serde_json::from_value(document)?;
    settings
        .validate()
        .map_err(|error| anyhow::anyhow!("stored UI settings are invalid: {error}"))?;
    Ok(Stored { revision, settings })
}

fn save(conn: &mut Connection, principal: &str, update: Update) -> ApiResult<Stored> {
    update.settings.validate().map_err(ApiError::invalid)?;
    if update.expected_revision < 0 {
        return Err(ApiError::invalid("expected_revision must not be negative"));
    }
    let body = super::encode(&update.settings, DOCUMENT_BYTES)
        .map_err(|_| ApiError::new(413, "resource_limit", "the settings exceed 8 KiB"))?;
    let storage = |error: anyhow::Error| {
        tracing::error!(%error, "saving UI settings failed");
        ApiError::unavailable()
    };
    let transaction = conn.transaction().map_err(|e| storage(e.into()))?;
    let current = row(&transaction, principal)
        .map_err(storage)?
        .map_or(0, |(revision, _)| revision);
    if current != update.expected_revision {
        return Err(ApiError::new(
            409,
            "revision_conflict",
            format!(
                "the settings changed since they were read (revision {current}); read them again"
            ),
        ));
    }
    if current == 0 {
        let rows: i64 = transaction
            .query_row("SELECT count(*) FROM ui_settings", [], |r| r.get(0))
            .map_err(|e| storage(e.into()))?;
        if rows >= PRINCIPALS {
            return Err(ApiError::new(
                429,
                "resource_limit",
                format!("settings are stored for {PRINCIPALS} principals already"),
            ));
        }
    }
    let revision = current + 1;
    transaction
        .execute(
            "INSERT INTO ui_settings VALUES(?1,?2,?3) ON CONFLICT(principal) DO UPDATE SET revision=excluded.revision, body=excluded.body",
            params![principal, revision, body],
        )
        .map_err(|e| storage(e.into()))?;
    transaction.commit().map_err(|e| storage(e.into()))?;
    Ok(Stored {
        revision,
        settings: update.settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_settings::{Level, Presentation};

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(TABLE).unwrap();
        conn
    }
    fn save_as(
        conn: &mut Connection,
        principal: &str,
        expected: i64,
        settings: &Settings,
    ) -> ApiResult<Stored> {
        let update = Update {
            expected_revision: expected,
            settings: settings.clone(),
        };
        apply(conn, Request::Save(principal.into(), Box::new(update)))
    }

    #[test]
    fn each_principal_reads_its_own_settings_and_writes_only_at_the_revision_it_read() {
        let mut conn = database();
        let read = |conn: &mut Connection, principal: &str| {
            apply(conn, Request::Read(principal.into())).unwrap()
        };
        assert_eq!(
            read(&mut conn, "admin"),
            Stored {
                revision: 0,
                settings: Settings::default()
            }
        );

        let mut quiet = Settings::default();
        quiet.notifications.presentation = Presentation::Highlights;
        quiet.notifications.categories.switches = Level::Off;
        assert_eq!(save_as(&mut conn, "admin", 0, &quiet).unwrap().revision, 1);
        assert_eq!(
            read(&mut conn, "admin"),
            Stored {
                revision: 1,
                settings: quiet.clone()
            }
        );
        // Another principal still has the defaults.
        assert_eq!(read(&mut conn, "kitchen-tablet").revision, 0);

        // A page that read revision 0 cannot overwrite revision 1.
        let stale = save_as(&mut conn, "admin", 0, &Settings::default()).unwrap_err();
        assert_eq!(
            (stale.status, stale.code.as_str()),
            (409, "revision_conflict")
        );
        assert_eq!(read(&mut conn, "admin").settings, quiet);

        let mut dark = quiet.clone();
        dark.appearance.mode = crate::ui_settings::Mode::Dark;
        assert_eq!(save_as(&mut conn, "admin", 1, &dark).unwrap().revision, 2);
        assert_eq!(
            read(&mut conn, "admin"),
            Stored {
                revision: 2,
                settings: dark
            }
        );
    }

    #[test]
    fn invalid_documents_and_a_full_table_are_refused_without_writing() {
        let mut conn = database();
        let mut bad = Settings::default();
        bad.appearance.style = "Bad Style".into();
        let error = save_as(&mut conn, "admin", 0, &bad).unwrap_err();
        assert_eq!(
            (error.status, error.code.as_str()),
            (422, "invalid_arguments")
        );
        let error = save_as(&mut conn, "admin", -1, &Settings::default()).unwrap_err();
        assert_eq!(error.status, 422);

        for n in 0..PRINCIPALS {
            save_as(&mut conn, &format!("p{n}"), 0, &Settings::default()).unwrap();
        }
        let full = save_as(&mut conn, "one-more", 0, &Settings::default()).unwrap_err();
        assert_eq!((full.status, full.code.as_str()), (429, "resource_limit"));
        // A principal that already has a row can still change it.
        assert_eq!(
            save_as(&mut conn, "p0", 1, &Settings::default())
                .unwrap()
                .revision,
            2
        );
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM ui_settings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, PRINCIPALS);
    }

    /// A document stored before the Logs view kept its choices reads with their defaults; a
    /// request without them is still refused.
    #[test]
    fn a_document_stored_before_the_logs_choices_reads_with_their_defaults() {
        let mut conn = database();
        let mut chosen = Settings::default();
        chosen.notifications.presentation = Presentation::Cards;
        let mut document = serde_json::to_value(&chosen).unwrap();
        document.as_object_mut().unwrap().remove("logs");
        conn.execute(
            "INSERT INTO ui_settings VALUES('admin',4,?1)",
            [document.to_string()],
        )
        .unwrap();
        let stored = apply(&mut conn, Request::Read("admin".into())).unwrap();
        assert_eq!(stored.revision, 4);
        assert_eq!(stored.settings, chosen);
        let request = serde_json::json!({"expected_revision": 4, "settings": document});
        assert!(serde_json::from_value::<Update>(request).is_err());
    }

    /// A document stored before the device lists had a view choice reads with the default view
    /// and keeps its other layout; a request without the choice is still refused.
    #[test]
    fn a_document_stored_before_the_device_view_reads_with_the_default_view() {
        let mut conn = database();
        let mut chosen = Settings::default();
        chosen.layouts.supported_devices = crate::ui_settings::Layout::Tiles;
        let mut document = serde_json::to_value(&chosen).unwrap();
        document["layouts"]
            .as_object_mut()
            .unwrap()
            .remove("devices");
        conn.execute(
            "INSERT INTO ui_settings VALUES('admin',2,?1)",
            [document.to_string()],
        )
        .unwrap();
        let stored = apply(&mut conn, Request::Read("admin".into())).unwrap();
        assert_eq!(stored.revision, 2);
        assert_eq!(stored.settings, chosen);
        assert_eq!(
            stored.settings.layouts.devices,
            crate::ui_settings::DeviceView::Default
        );
        let request = serde_json::json!({"expected_revision": 2, "settings": document});
        assert!(serde_json::from_value::<Update>(request).is_err());

        let mut listed = chosen.clone();
        listed.layouts.devices = crate::ui_settings::DeviceView::List;
        assert_eq!(save_as(&mut conn, "admin", 2, &listed).unwrap().revision, 3);
        assert_eq!(
            apply(&mut conn, Request::Read("admin".into()))
                .unwrap()
                .settings
                .layouts
                .devices,
            crate::ui_settings::DeviceView::List
        );
    }

    #[test]
    fn a_corrupt_stored_row_fails_closed() {
        let mut conn = database();
        conn.execute(
            "INSERT INTO ui_settings VALUES('admin',1,'{\"language\":null}')",
            [],
        )
        .unwrap();
        assert_eq!(
            apply(&mut conn, Request::Read("admin".into()))
                .unwrap_err()
                .status,
            503
        );
        conn.execute("UPDATE ui_settings SET revision=0", [])
            .unwrap();
        assert_eq!(
            apply(&mut conn, Request::Read("admin".into()))
                .unwrap_err()
                .status,
            503
        );
    }
}
