use super::*;
use crate::{
    coordinator_backup::{Backup, Key},
    model::{Target, now},
};
use serde_json::json;
struct Fixture {
    conn: Connection,
    budget: Budget,
    stats: (i64, i64),
    state: (i64, i64),
    inventory: Inventory,
    id: Uuid,
}
impl Fixture {
    fn new() -> Self {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::schema::create(&mut conn).unwrap();
        super::super::schema::mark(&mut conn).unwrap();
        let config: crate::config::Config =
            toml::from_str("data_dir='/tmp/zeesm-recovery'").unwrap();
        configuration::commit(
            &mut conn,
            toml::to_string(&config).unwrap(),
            crate::configuration::fingerprint(&config),
        )
        .unwrap();
        let id = Uuid::new_v4();
        let mut inventory = Inventory::default();
        let n:Network=serde_json::from_value(json!({"id":id,"name":"Recovery test","backend":"emulator","state":"stopped","revision":"1","channel":15,
            "coordinator_id":id,"coordinator_identity":{"coordinator_ieee":"0x00124b0000000001","extended_pan_id":"0x00124b0000000002","pan_id":6754}})).unwrap();
        inventory.networks.insert(id, n);
        super::entries::write(
            &conn,
            &serde_json::to_string(&inventory).unwrap(),
            &mut None,
        )
        .unwrap();
        Self {
            conn,
            budget: Budget::new(Path::new("/tmp/zeesm-recovery")),
            stats: (0, 0),
            state: (0, 0),
            inventory,
            id,
        }
    }
    fn checkpoint(&self, counter: u32) -> Checkpoint {
        let security:Backup=serde_json::from_value(json!({"metadata":{"format":"zigpy/open-coordinator-backup","version":1,"source":"zeesm-test@1"},
            "coordinator_ieee":"00124b0000000001","pan_id":"1a62","extended_pan_id":"00124b0000000002","channel":15,"channel_mask":[15],"security_level":5,"nwk_update_id":0,
            "network_key":{"key":Key::generate(),"sequence_number":0,"frame_counter":counter},"devices":[]})).unwrap();
        Checkpoint {
            metadata: Metadata {
                network_id: self.id,
                coordinator_id: self.id,
                backend: "emulator".into(),
                firmware: "test@1".into(),
                captured_at: now(),
                sha256: String::new(),
                restorable: true,
            },
            security,
            native: None,
        }
    }
    fn apply(&mut self, change: Change) -> ApiResult<Outcome> {
        apply(
            &mut self.conn,
            &self.budget,
            &mut self.stats,
            &mut self.state,
            change,
        )
    }
    fn save(&mut self, counter: u32) {
        let value = Box::new(self.checkpoint(counter));
        assert!(
            self.apply(Change::Checkpoint { expected: 1, value })
                .is_ok()
        );
    }
    fn begin(&self) -> Change {
        self.begin_as("network.restore")
    }
    fn begin_as(&self, action: &str) -> Change {
        let cp = read(&self.conn, self.id, false).unwrap().unwrap();
        let op = Operation {
            operation_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            target: Target {
                kind: "network".into(),
                id: self.id.to_string(),
            },
            action: action.into(),
            status: "running".into(),
            created_at: now(),
            updated_at: now(),
            deadline: now(),
            state_expectations: vec![],
            evidence: vec![],
            outcomes: vec![],
            result: None,
            error: None,
            progress: None,
            principal_id: "admin".into(),
            request_hash: "a".repeat(64),
        };
        let intent = Intent {
            operation_id: op.operation_id,
            source: cp.metadata,
            target_coordinator_id: self.id,
            target_backend: "emulator".into(),
            target_fingerprint: "b".repeat(64),
            created_at: now(),
            target_coordinator_ieee: None,
            attempts: None,
        };
        Change::Begin {
            expected: 1,
            intent: Box::new(intent),
            security: Box::new(cp.security),
            native: cp.native,
            operation: Box::new(op),
        }
    }
}
#[test]
fn checkpoints_rotate_and_invalidate_both_generations_without_duplicate_history() {
    let mut f = Fixture::new();
    f.save(1);
    f.save(2);
    let current = read(&f.conn, f.id, false).unwrap().unwrap();
    let digest = current.metadata.sha256.clone();
    assert!(
        f.apply(Change::Checkpoint {
            expected: 1,
            value: current
        })
        .is_ok()
    );
    assert_eq!(
        read(&f.conn, f.id, true)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        1
    );
    assert!(f.apply(Change::Invalidate { network: f.id }).is_ok());
    for previous in [false, true] {
        assert!(
            !read(&f.conn, f.id, previous)
                .unwrap()
                .unwrap()
                .metadata
                .restorable
        );
    }
    assert_eq!(
        read(&f.conn, f.id, false).unwrap().unwrap().metadata.sha256,
        digest
    );
    assert!(f.apply(f.begin()).is_err());
    f.save(3);
    assert_eq!(
        read(&f.conn, f.id, true)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        2
    );
}
#[test]
fn a_checkpoint_never_lowers_the_counters_its_network_used_under_the_same_key() {
    let mut f = Fixture::new();
    let first = f.checkpoint(500_000);
    let key = serde_json::to_value(&first.security.network_key.key).unwrap();
    assert!(
        f.apply(Change::Checkpoint {
            expected: 1,
            value: Box::new(first)
        })
        .is_ok()
    );
    // A capture of a copy that ran behind under the same key keeps the higher bound.
    let mut behind = f.checkpoint(1_000);
    behind.security.network_key.key = serde_json::from_value(key).unwrap();
    assert!(
        f.apply(Change::Checkpoint {
            expected: 1,
            value: Box::new(behind)
        })
        .is_ok()
    );
    let saved = read(&f.conn, f.id, false).unwrap().unwrap();
    assert_eq!(saved.security.network_key.frame_counter, 500_000);
    assert!(saved.metadata.restorable);
    // Under another key the counters start again.
    f.save(10);
    assert_eq!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        10
    );
}
#[test]
fn checkpoint_conflict_and_shared_quota_failure_preserve_both_generations() {
    let mut f = Fixture::new();
    f.save(1);
    f.save(2);
    let value = Box::new(f.checkpoint(3));
    assert_eq!(
        f.apply(Change::Checkpoint { expected: 2, value })
            .err()
            .unwrap()
            .code,
        "revision_conflict"
    );
    // Reserve the remaining shared bytes without allocating an artifact payload.
    let used = charged(&f.conn).unwrap();
    f.conn
        .execute(
            "INSERT INTO artifacts VALUES(?1,'backup_import','admin',?2,?3,1,2,0)",
            params![
                Uuid::new_v4().to_string(),
                super::super::artifacts::BYTES - used,
                "a".repeat(64)
            ],
        )
        .unwrap();
    let mut value = f.checkpoint(4);
    value.metadata.firmware = "x".repeat(128);
    assert_eq!(
        f.apply(Change::Checkpoint {
            expected: 1,
            value: Box::new(value)
        })
        .err()
        .unwrap()
        .code,
        "resource_limit"
    );
    assert_eq!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        2
    );
    assert_eq!(
        read(&f.conn, f.id, true)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        1
    );
}
#[test]
fn restore_intent_and_receipt_commit_together_and_pin_uncertainty() {
    let mut f = Fixture::new();
    f.save(1);
    f.budget.operation_count = 0;
    assert!(f.apply(f.begin()).is_err());
    assert!(!has_pending(&f.conn, f.id).unwrap());
    assert_eq!(f.stats, (0, 0));
    f.budget.operation_count = 10;
    assert!(f.apply(f.begin()).is_ok());
    let journal = pending(&f.conn, f.id).unwrap().unwrap();
    let id = journal.intent.operation_id;
    assert!(protects(&f.conn, id).unwrap());
    assert_eq!(f.stats.0, 1);
    assert!(f.apply(Change::Invalidate { network: f.id }).is_err());
    let mut op = operation(&f.conn, id).unwrap();
    op.status = "failed".into();
    assert!(guard_commit(&f.conn, &[op.clone()], None).is_err());
    op.status = "unknown".into();
    assert!(guard_commit(&f.conn, &[op], Some(&f.inventory)).is_ok());
    let mut running = f.inventory.clone();
    running.networks.get_mut(&f.id).unwrap().state = "startup".into();
    assert!(guard_commit(&f.conn, &[], Some(&running)).is_err());
    assert_eq!(
        load(&f.conn, &f.inventory, &Default::default()).unwrap()[&f.id].operation_id,
        id
    );
}
#[test]
fn a_recovery_that_wrote_nothing_releases_only_its_own_journal_with_its_failed_receipt() {
    let mut f = Fixture::new();
    f.save(1);
    assert!(f.apply(f.begin_as("network.recover")).is_ok());
    let id = pending(&f.conn, f.id).unwrap().unwrap().intent.operation_id;
    let mut op = operation(&f.conn, id).unwrap();
    // A receipt that does not end failed, or that of another operation, keeps the journal.
    let mut other = op.clone();
    other.operation_id = Uuid::new_v4();
    other.status = "failed".into();
    for refused in [op.clone(), other] {
        let error = f
            .apply(Change::Release {
                operation: Box::new(refused),
            })
            .err()
            .expect("the journal is kept");
        assert_eq!(error.code, "restore_target_changed");
        assert!(has_pending(&f.conn, f.id).unwrap());
    }
    assert_eq!(operation(&f.conn, id).unwrap().status, "running");
    op.status = "failed".into();
    op.error = Some(json!({"code":"restore_incompatible","message":"Nothing was written."}));
    assert!(
        f.apply(Change::Release {
            operation: Box::new(op)
        })
        .is_ok()
    );
    assert!(!has_pending(&f.conn, f.id).unwrap());
    assert!(!protects(&f.conn, id).unwrap());
    let saved = operation(&f.conn, id).unwrap();
    assert_eq!(saved.status, "failed");
    assert_eq!(saved.error.unwrap()["code"], "restore_incompatible");
    // The checkpoint the restore started from is untouched and can be restored again.
    assert!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .metadata
            .restorable
    );
    // An import's journal stays: its pinned record is the imported network's only source.
    assert!(
        f.apply(f.begin_as(crate::coordinator_recovery::IMPORT))
            .is_ok()
    );
    let import = pending(&f.conn, f.id).unwrap().unwrap().intent.operation_id;
    let mut failed = operation(&f.conn, import).unwrap();
    failed.status = "failed".into();
    assert!(
        f.apply(Change::Release {
            operation: Box::new(failed)
        })
        .is_err()
    );
    assert!(protects(&f.conn, import).unwrap());
}
#[test]
fn restore_attempts_stay_with_the_pinned_intent_and_never_lower_their_counters() {
    use crate::{backup_native_ember::CounterBound, recovery::Attempts};
    let mut f = Fixture::new();
    f.save(1);
    assert!(f.apply(f.begin()).is_ok());
    let journal = pending(&f.conn, f.id).unwrap().unwrap();
    let id = journal.intent.operation_id;
    assert!(journal.intent.attempts.is_none());
    let started = Attempts {
        counters: CounterBound {
            network: 5_000,
            aps: 5_000,
        },
        running_since: Some(now()),
    };
    // Another operation's attempt is refused; nothing is recorded.
    assert_eq!(
        f.apply(Change::Attempt {
            network: f.id,
            operation: Uuid::new_v4(),
            attempts: started.clone(),
        })
        .err()
        .map(|e| e.code),
        Some("restore_target_changed".into())
    );
    assert!(
        pending(&f.conn, f.id)
            .unwrap()
            .unwrap()
            .intent
            .attempts
            .is_none()
    );
    assert!(
        f.apply(Change::Attempt {
            network: f.id,
            operation: id,
            attempts: started.clone(),
        })
        .is_ok()
    );
    // A measured stop replaces the start with higher limits; the source stays pinned.
    let measured = Attempts {
        counters: CounterBound {
            network: 9_000,
            aps: 8_000,
        },
        running_since: None,
    };
    assert!(
        f.apply(Change::Attempt {
            network: f.id,
            operation: id,
            attempts: measured.clone(),
        })
        .is_ok()
    );
    let saved = pending(&f.conn, f.id).unwrap().unwrap();
    assert_eq!(saved.intent.attempts, Some(measured.clone()));
    assert!(saved.intent.source == journal.intent.source);
    // A lower limit would let a retry use a counter an attempt used: refused.
    for lower in [
        CounterBound {
            network: 8_999,
            aps: 9_000,
        },
        CounterBound {
            network: 9_500,
            aps: 7_999,
        },
    ] {
        assert!(
            f.apply(Change::Attempt {
                network: f.id,
                operation: id,
                attempts: Attempts {
                    counters: lower,
                    running_since: None,
                },
            })
            .is_err()
        );
    }
    // The record survives a reload of the journal.
    assert_eq!(
        load(&f.conn, &f.inventory, &Default::default()).unwrap()[&f.id].attempts,
        Some(measured)
    );
}
#[test]
fn restore_completion_requires_security_readback_and_is_atomic_with_inventory() {
    let mut f = Fixture::new();
    f.save(1);
    assert!(f.apply(f.begin()).is_ok());
    let p = pending(&f.conn, f.id).unwrap().unwrap();
    let mut op = operation(&f.conn, p.intent.operation_id).unwrap();
    op.status = "succeeded".into();
    let mismatch = f.checkpoint(256);
    assert!(
        f.apply(Change::Finish {
            reconciliation: None,
            operation: Box::new(op.clone()),
            checkpoint: Box::new(mismatch),
            inventory: Box::new(f.inventory.clone())
        })
        .is_err()
    );
    assert!(has_pending(&f.conn, f.id).unwrap());
    let mut checkpoint = Checkpoint {
        metadata: p.intent.source,
        security: p.security,
        native: p.native,
    };
    checkpoint.security.network_key.frame_counter += 256;
    let mut inventory = f.inventory.clone();
    inventory.networks.get_mut(&f.id).unwrap().revision = "2".into();
    assert!(
        f.apply(Change::Finish {
            reconciliation: None,
            operation: Box::new(op.clone()),
            checkpoint: Box::new(checkpoint),
            inventory: Box::new(inventory)
        })
        .is_ok()
    );
    assert!(!has_pending(&f.conn, f.id).unwrap());
    assert!(!protects(&f.conn, op.operation_id).unwrap());
    assert_eq!(
        operation(&f.conn, op.operation_id).unwrap().status,
        "succeeded"
    );
    assert_eq!(network(&f.conn, f.id).unwrap().revision, "2");
    assert_eq!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        257
    );
}
#[test]
fn retained_secret_corruption_and_missing_owner_fail_closed() {
    let mut f = Fixture::new();
    f.save(1);
    assert!(load(&f.conn, &Inventory::default(), &Default::default()).is_err());
    f.conn
        .execute(
            "UPDATE coordinator_checkpoints SET body=?1",
            [b"private-corruption-marker".as_slice()],
        )
        .unwrap();
    let error = load(&f.conn, &f.inventory, &Default::default())
        .err()
        .unwrap()
        .to_string();
    assert!(!error.contains("private-corruption-marker"));
    f.conn
        .execute(
            "UPDATE coordinator_checkpoints SET body=zeroblob(?1)",
            [(crate::coordinator_backup::LIMIT + 1) as i64],
        )
        .unwrap();
    assert!(load(&f.conn, &f.inventory, &Default::default()).is_err());
}
#[test]
fn schema_seven_upgrades_additively_and_partial_recovery_schema_is_rejected() {
    let mut f = Fixture::new();
    f.conn.execute_batch("DROP TABLE coordinator_checkpoints; DROP TABLE coordinator_restores; PRAGMA user_version=7").unwrap();
    assert!(!super::super::schema::inspect(&f.conn, 1 << 30, false).unwrap());
    assert!(
        load(&f.conn, &f.inventory, &Default::default())
            .unwrap()
            .is_empty()
    );
    super::super::schema::mark(&mut f.conn).unwrap();
    f.save(1);
    f.conn
        .execute_batch("DROP TABLE coordinator_restores")
        .unwrap();
    assert!(super::super::schema::inspect(&f.conn, 1 << 30, false).is_err());
}

#[test]
fn recovery_validation_precedes_legacy_artifact_migration_without_losing_checkpoints() {
    let mut f = Fixture::new();
    f.save(37);
    f.conn
        .execute_batch("DROP TABLE artifacts; PRAGMA user_version=2")
        .unwrap();
    assert!(!super::super::schema::inspect(&f.conn, 1 << 30, false).unwrap());
    assert!(
        load(&f.conn, &f.inventory, &Default::default())
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        37
    );
    super::super::schema::mark(&mut f.conn).unwrap();
    assert_eq!(
        read(&f.conn, f.id, false)
            .unwrap()
            .unwrap()
            .security
            .network_key
            .frame_counter,
        37
    );
}

#[test]
fn saved_restore_source_cannot_change_between_inspection_and_intent() {
    let mut f = Fixture::new();
    f.save(1);
    let Change::Begin {
        expected,
        intent,
        operation,
        ..
    } = f.begin()
    else {
        unreachable!()
    };
    f.save(2);
    assert_eq!(
        f.apply(Change::BeginSaved {
            expected,
            intent,
            operation
        })
        .err()
        .unwrap()
        .code,
        "checkpoint_changed"
    );
    assert!(!has_pending(&f.conn, f.id).unwrap());
    assert_eq!(f.stats.0, 0);
    let Change::Begin {
        expected,
        intent,
        operation,
        ..
    } = f.begin()
    else {
        unreachable!()
    };
    assert!(
        f.apply(Change::BeginSaved {
            expected,
            intent,
            operation
        })
        .is_ok()
    );
    assert!(has_pending(&f.conn, f.id).unwrap());
}
#[test]
fn reconciliation_failure_retains_intent_original_receipt_and_checkpoint_atomically() {
    let mut f = Fixture::new();
    f.save(1);
    assert!(f.apply(f.begin()).is_ok());
    let p = pending(&f.conn, f.id).unwrap().unwrap();
    let original = p.intent.operation_id;
    let mut op = operation(&f.conn, original).unwrap();
    op.status = "succeeded".into();
    let mut retry = op.clone();
    retry.operation_id = Uuid::new_v4();
    retry.request_id = Uuid::new_v4();
    retry.action = "network.recover".into();
    f.conn.execute_batch("CREATE TRIGGER fail_reconciliation BEFORE INSERT ON operations WHEN json_extract(NEW.body,'$.action')='network.recover' BEGIN SELECT RAISE(ABORT,'injected reconciliation failure'); END").unwrap();
    let checkpoint = Checkpoint {
        metadata: p.intent.source,
        security: p.security,
        native: p.native,
    };
    let digest = checkpoint.metadata.sha256.clone();
    let mut inventory = f.inventory.clone();
    inventory.networks.get_mut(&f.id).unwrap().revision = "2".into();
    assert!(
        f.apply(Change::Finish {
            operation: Box::new(op),
            reconciliation: Some(Box::new(retry)),
            checkpoint: Box::new(checkpoint),
            inventory: Box::new(inventory)
        })
        .is_err()
    );
    assert!(has_pending(&f.conn, f.id).unwrap());
    assert_eq!(operation(&f.conn, original).unwrap().status, "running");
    assert_eq!(network(&f.conn, f.id).unwrap().revision, "1");
    assert_eq!(
        read(&f.conn, f.id, false).unwrap().unwrap().metadata.sha256,
        digest
    );
    assert_eq!(f.stats.0, 1);
}

fn ember_checkpoint(f: &mut Fixture) -> Checkpoint {
    let mut cp = f.checkpoint(100);
    cp.metadata.backend = "ember".into();
    cp.metadata.firmware = "EZSP/19/8432".into();
    let root = Key::generate();
    cp.security.stack_specific.ezsp = Some(crate::coordinator_backup::Ezsp {
        hashed_tclk: Some(Key::from_bytes(root.bytes()).unwrap()),
    });
    cp.native = Some(Box::new(crate::backup_native_ember::Extra {
        authentication_tokens: vec![],
        converted: false,
        protocol: 19,
        stack_version: 0x8432,
        security_flags: 0x94,
        extended_security_flags: 0,
        trust_center_key: root,
        aps_frame_counter: 200,
        alternate_network_key: None,
        key_table_capacity: 3,
        child_table_capacity: 2,
        link_metadata: vec![],
        children: vec![],
        counter_bound: None,
    }));
    f.inventory.networks.get_mut(&f.id).unwrap().backend = "ember".into();
    super::entries::write(
        &f.conn,
        &serde_json::to_string(&f.inventory).unwrap(),
        &mut None,
    )
    .unwrap();
    cp
}
#[test]
fn native_checkpoint_keeps_its_companion_in_private_storage_and_pinned_intent() {
    let mut f = Fixture::new();
    let cp = ember_checkpoint(&mut f);
    f.apply(Change::Checkpoint {
        expected: 1,
        value: Box::new(cp),
    })
    .unwrap();
    let mut cp = read(&f.conn, f.id, false).unwrap().unwrap();
    assert_eq!(cp.native.as_ref().unwrap().aps_frame_counter, 200);
    cp.native.as_mut().unwrap().aps_frame_counter += 5;
    f.apply(Change::Checkpoint {
        expected: 1,
        value: cp,
    })
    .unwrap();
    assert_eq!(
        read(&f.conn, f.id, true)
            .unwrap()
            .unwrap()
            .native
            .as_ref()
            .unwrap()
            .aps_frame_counter,
        200
    );
    let Change::Begin {
        expected,
        mut intent,
        operation: receipt,
        ..
    } = f.begin()
    else {
        unreachable!()
    };
    intent.target_backend = "ember".into();
    f.apply(Change::BeginSaved {
        expected,
        intent,
        operation: receipt,
    })
    .unwrap();
    let p = pending(&f.conn, f.id).unwrap().unwrap();
    assert_eq!(p.native.as_ref().unwrap().aps_frame_counter, 205);
    let mut op = operation(&f.conn, p.intent.operation_id).unwrap();
    op.status = "succeeded".into();
    let cp = Checkpoint {
        metadata: p.intent.source,
        security: p.security,
        native: None,
    };
    assert!(
        f.apply(Change::Finish {
            operation: Box::new(op),
            reconciliation: None,
            checkpoint: Box::new(cp),
            inventory: Box::new(f.inventory.clone())
        })
        .is_err()
    );
    assert!(has_pending(&f.conn, f.id).unwrap());
}
#[test]
fn native_checkpoint_firmware_missing_companion_and_corrupt_extensions_are_rejected() {
    let mut f = Fixture::new();
    let mut cp = ember_checkpoint(&mut f);
    cp.metadata.firmware = "EZSP/14/8432".into();
    assert!(cp.encoded().is_err());
    cp.metadata.firmware = "EZSP/19/8432".into();
    let native = cp.native.take();
    assert!(cp.encoded().is_err());
    cp.native = native;
    f.apply(Change::Checkpoint {
        expected: 1,
        value: Box::new(cp),
    })
    .unwrap();
    f.conn.execute("UPDATE coordinator_checkpoints SET body=CAST(json_set(CAST(body AS TEXT),'$.extra.security_flags',65535) AS BLOB) WHERE slot=0",[]).unwrap();
    let body: Vec<u8> = f
        .conn
        .query_row(
            "SELECT body FROM coordinator_checkpoints WHERE slot=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    use sha2::{Digest, Sha256};
    f.conn
        .execute(
            "UPDATE coordinator_checkpoints SET metadata=json_set(metadata,'$.sha256',?1)",
            [hex::encode(Sha256::digest(&body))],
        )
        .unwrap();
    assert!(read(&f.conn, f.id, false).is_err());
}
