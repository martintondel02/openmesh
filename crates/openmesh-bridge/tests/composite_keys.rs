//! ADR-0015 step 1: composite `(sender, msg_id)` storage keys and the v1 → v2 migration.
//!
//! These tests build real v1 databases with redb (the same table names/types the old bridge
//! wrote) and open them through [`Store::open`], so the migration runs exactly as it does on an
//! operator's data directory.

use std::path::Path;

use openmesh_bridge::store::{MessageLookup, SCHEMA_VERSION, Store, StoredMessage};
use openmesh_core::{MessageKind, NodeId};
use redb::{Database, ReadableTableMetadata, TableDefinition};
use tempfile::TempDir;

/// v1 tables, exactly as the pre-ADR-0015 bridge created them.
const V1_HISTORY: TableDefinition<(u8, u64, u64, u32), &[u8]> = TableDefinition::new("history");
const V1_MESSAGES: TableDefinition<u32, &[u8]> = TableDefinition::new("messages");
/// v2 tables, used to simulate a migration interrupted after one committed batch.
const HISTORY_V2: TableDefinition<(u8, u64, u64, u32, u64), &[u8]> =
    TableDefinition::new("history_v2");
const MESSAGES_V2: TableDefinition<(u64, u32), &[u8]> = TableDefinition::new("messages_v2");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

const SCHEMA_VERSION_KEY: &str = "schema_version";

fn record(id: u32, peer: NodeId, from: NodeId, sent_at_ms: u64, outgoing: bool) -> StoredMessage {
    StoredMessage {
        msg_id: id,
        peer: Some(peer),
        channel_id: None,
        channel_name: None,
        from,
        to: if outgoing { peer } else { from },
        from_name: None,
        kind: MessageKind::Text,
        text: Some(format!("message {id}")),
        sent_at_ms,
        received_at_ms: sent_at_ms,
        outgoing,
        delivered: !outgoing,
        read: false,
        cancelled: false,
        reply_to: None,
        thread: None,
        attachment: None,
        position: None,
        signature_valid: false,
        sender_key: None,
        via_store: false,
    }
}

fn legacy_index_key(record: &StoredMessage) -> (u8, u64, u64, u32) {
    let peer = record.peer.unwrap_or(record.from);
    (
        0,
        u64::from_be_bytes(peer.0),
        record.sent_at_ms,
        record.msg_id,
    )
}

fn history_v2_key(record: &StoredMessage) -> (u8, u64, u64, u32, u64) {
    let peer = record.peer.unwrap_or(record.from);
    (
        0,
        u64::from_be_bytes(peer.0),
        record.sent_at_ms,
        record.msg_id,
        u64::from_be_bytes(record.from.0),
    )
}

/// Write a v1 store the way the old bridge did: `messages` keyed by id alone (so a later write
/// overwrites an earlier sender) and `history` keyed by conversation + time + id (so both rows
/// survive).
fn write_v1(path: &Path, records: &[StoredMessage]) {
    let db = Database::create(path).expect("create v1 db");
    let txn = db.begin_write().expect("v1 write txn");
    {
        let mut messages = txn.open_table(V1_MESSAGES).unwrap();
        let mut history = txn.open_table(V1_HISTORY).unwrap();
        for record in records {
            let body = serde_json::to_vec(record).unwrap();
            messages.insert(record.msg_id, body.as_slice()).unwrap();
            history
                .insert(legacy_index_key(record), body.as_slice())
                .unwrap();
        }
    }
    txn.commit().unwrap();
}

fn table_names(path: &Path) -> Vec<String> {
    let db = Database::create(path).expect("open db for inspection");
    let txn = db.begin_read().unwrap();
    txn.list_tables()
        .unwrap()
        .map(|handle| {
            use redb::TableHandle;
            handle.name().to_string()
        })
        .collect()
}

fn schema_version_on_disk(path: &Path) -> Option<u64> {
    let db = Database::create(path).expect("open db for inspection");
    let txn = db.begin_read().unwrap();
    let meta = match txn.open_table(META) {
        Ok(table) => table,
        Err(redb::TableError::TableDoesNotExist(_)) => return None,
        Err(error) => panic!("reading meta: {error}"),
    };
    meta.get(SCHEMA_VERSION_KEY).unwrap().map(|value| {
        let raw: [u8; 8] = value.value().try_into().unwrap();
        u64::from_be_bytes(raw)
    })
}

fn backup_path(path: &Path) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".pre-v2.bak");
    std::path::PathBuf::from(name)
}

#[test]
fn fresh_database_is_written_at_schema_v2() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("fresh.redb");
    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    }
    let names = table_names(&path);
    assert!(names.iter().any(|name| name == "messages_v2"));
    assert!(names.iter().any(|name| name == "history_v2"));
    assert!(
        !names
            .iter()
            .any(|name| name == "messages" || name == "history"),
        "a fresh database must not create the legacy tables: {names:?}"
    );
    assert_eq!(schema_version_on_disk(&path), Some(SCHEMA_VERSION));
    assert!(!backup_path(&path).exists());
}

#[test]
fn v1_migration_preserves_two_senders_sharing_an_id() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("legacy.redb");
    let alice = NodeId::new([0xa1; 8]);
    let bob = NodeId::new([0xb2; 8]);
    let first = record(7, alice, alice, 100, false);
    let second = record(7, bob, bob, 200, false);
    write_v1(&path, &[first, second]);

    {
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(
            store.message_count().unwrap(),
            2,
            "both senders survive even though v1 messages kept only the last body"
        );
        let alice_row = match store.lookup_message(7, Some(alice)).unwrap() {
            MessageLookup::Found(row) => row,
            other => panic!("alice row missing: {other:?}"),
        };
        assert_eq!(alice_row.from, alice);
        let bob_row = match store.lookup_message(7, Some(bob)).unwrap() {
            MessageLookup::Found(row) => row,
            other => panic!("bob row missing: {other:?}"),
        };
        assert_eq!(bob_row.from, bob);
        // The id alone is ambiguous; both candidates are reported.
        match store.lookup_message(7, None).unwrap() {
            MessageLookup::Ambiguous { senders, .. } => {
                assert_eq!(senders, vec![alice, bob]);
            }
            other => panic!("expected ambiguity: {other:?}"),
        }
        assert_eq!(store.direct_history(alice, None, 10).unwrap().len(), 1);
        assert_eq!(store.direct_history(bob, None, 10).unwrap().len(), 1);
        assert_eq!(
            store
                .messages_since(0, 10)
                .unwrap()
                .iter()
                .map(|message| message.from)
                .collect::<Vec<_>>(),
            vec![alice, bob],
            "history_v2 keeps the original chronological order across senders"
        );
    }

    assert!(
        !backup_path(&path).exists(),
        "the pre-migration copy is removed after a verified migration"
    );
    let names = table_names(&path);
    assert!(
        !names
            .iter()
            .any(|name| name == "messages" || name == "history"),
        "legacy tables are dropped after verification: {names:?}"
    );
    assert_eq!(schema_version_on_disk(&path), Some(SCHEMA_VERSION));

    // Reopening a migrated store is idempotent.
    let store = Store::open(&path).unwrap();
    assert_eq!(store.message_count().unwrap(), 2);
}

#[test]
fn interrupted_migration_resumes_without_losing_or_duplicating_rows() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("resume.redb");
    let peer = NodeId::new([0x11; 8]);
    let sender = NodeId::new([0x22; 8]);
    let records: Vec<StoredMessage> = (1..=3u32)
        .map(|id| record(id, peer, sender, u64::from(id) * 100, false))
        .collect();
    write_v1(&path, &records);

    // Simulate a run that committed one batch and then stopped: the backup exists, one v2 row is
    // present, the legacy tables are intact and no schema version has been written yet.
    std::fs::copy(&path, backup_path(&path)).unwrap();
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut messages = txn.open_table(MESSAGES_V2).unwrap();
            let mut history = txn.open_table(HISTORY_V2).unwrap();
            let first = &records[0];
            let body = serde_json::to_vec(first).unwrap();
            messages
                .insert(
                    (u64::from_be_bytes(first.from.0), first.msg_id),
                    body.as_slice(),
                )
                .unwrap();
            history
                .insert(history_v2_key(first), body.as_slice())
                .unwrap();
        }
        txn.commit().unwrap();
    }

    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(store.message_count().unwrap(), 3);
    assert_eq!(store.direct_history(peer, None, 10).unwrap().len(), 3);
    drop(store);
    assert!(!backup_path(&path).exists());
    assert!(
        !table_names(&path)
            .iter()
            .any(|name| name == "messages" || name == "history")
    );
}

#[test]
fn inconsistent_v1_store_is_refused_without_touching_data() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("broken.redb");
    let peer = NodeId::new([0x33; 8]);
    let sender = NodeId::new([0x44; 8]);
    let lonely = record(9, peer, sender, 900, false);
    {
        let db = Database::create(&path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut messages = txn.open_table(V1_MESSAGES).unwrap();
            let _history = txn.open_table(V1_HISTORY).unwrap();
            let body = serde_json::to_vec(&lonely).unwrap();
            // A message row without its history entry: the store cannot be migrated safely.
            messages.insert(lonely.msg_id, body.as_slice()).unwrap();
        }
        txn.commit().unwrap();
    }

    let error = match Store::open(&path) {
        Ok(_) => panic!("an inconsistent v1 store must not open"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("refusing to migrate"), "{error}");
    assert!(
        !backup_path(&path).exists(),
        "validation runs before the pre-migration copy"
    );

    let db = Database::create(&path).unwrap();
    let txn = db.begin_read().unwrap();
    assert_eq!(txn.open_table(V1_MESSAGES).unwrap().len().unwrap(), 1);
    assert_eq!(txn.open_table(V1_HISTORY).unwrap().len().unwrap(), 0);
    drop(txn);
    drop(db);
    assert_eq!(schema_version_on_disk(&path), None);
}
