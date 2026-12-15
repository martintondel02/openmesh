//! Persistent bridge storage on redb (pure-Rust embedded database, no C dependencies).
//!
//! Schema v2 ([ADR-0015](../../../docs/adr/0015-composite-storage-keys.md)) keys messages by the
//! authenticated sender *and* the per-sender id:
//!
//! * `history_v2`  — ordered index by (scope, peer/channel, sent_at, msg_id, sender)
//! * `messages_v2` — message body by (sender, msg_id) (fast ack/retry/read lookups)
//! * `contacts`    — known peers with their 72-byte identity
//! * `channels`    — channel name + PSK (so restarts keep group keys)
//! * `nodes`       — last announced node metadata for the UI
//! * `attachments` — attachment metadata (bytes live in the data dir)
//! * `meta`        — bridge configuration, small counters and `schema_version`
//!
//! The v1 tables (`history`, `messages`, keyed by `msg_id` alone) are only read by the one-time
//! migration in [`Store::open`]; they are dropped in the same write transaction that writes
//! `meta.schema_version = 2`.
//!
//! Message records are stored as JSON: the bridge API is JSON anyway and this keeps the
//! on-disk format debuggable with standard tools.

use std::collections::HashSet;
use std::ops::Bound;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use redb::{
    Database, ReadableTable, ReadableTableMetadata, TableDefinition, TableError, TableHandle,
};
use serde::{Deserialize, Serialize};

use openmesh_core::{MessageKind, NodeId, Position};

use crate::json::{AttachmentJson, GroupMessageJson, MessageJson, NodeJson, b64, b64_decode};

/// Current on-disk schema version, stored in `meta.schema_version` (u64 big-endian).
pub const SCHEMA_VERSION: u64 = 2;

/// `meta` key holding the schema version. Written only after a successful migration.
const SCHEMA_VERSION_KEY: &str = "schema_version";

/// Rows written per write transaction during the v1 → v2 migration.
const MIGRATION_BATCH: usize = 256;

/// Suffix of the pre-migration database copy kept beside the database file.
const MIGRATION_BACKUP_SUFFIX: &str = ".pre-v2.bak";

const HISTORY_V2: TableDefinition<(u8, u64, u64, u32, u64), &[u8]> =
    TableDefinition::new("history_v2");
const MESSAGES_V2: TableDefinition<(u64, u32), &[u8]> = TableDefinition::new("messages_v2");
/// Legacy v1 index: only read by the migration, never created on a v2 database.
const V1_HISTORY: TableDefinition<(u8, u64, u64, u32), &[u8]> = TableDefinition::new("history");
/// Legacy v1 body index: only read by the migration, never created on a v2 database.
const V1_MESSAGES: TableDefinition<u32, &[u8]> = TableDefinition::new("messages");
const CONTACTS: TableDefinition<u64, &[u8]> = TableDefinition::new("contacts");
const CHANNELS: TableDefinition<u64, &[u8]> = TableDefinition::new("channels");
const NODES: TableDefinition<u64, &[u8]> = TableDefinition::new("nodes");
const ATTACHMENTS: TableDefinition<&str, &[u8]> = TableDefinition::new("attachments");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");

/// Scope discriminator used in the `history` index.
const SCOPE_DIRECT: u8 = 0;
const SCOPE_CHANNEL: u8 = 1;

#[inline]
fn id_key(id: NodeId) -> u64 {
    u64::from_be_bytes(id.0)
}

#[inline]
fn key_id(key: u64) -> NodeId {
    NodeId(key.to_be_bytes())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredAttachment {
    pub id: String,
    pub mime: String,
    pub size: u32,
    pub sha256: String,
    pub duration_ms: Option<u32>,
    pub name: Option<String>,
    /// 0.0..=1.0; 1.0 once the resource transfer completed.
    pub progress: f32,
}

impl StoredAttachment {
    pub fn to_json(&self) -> AttachmentJson {
        AttachmentJson {
            id: self.id.clone(),
            mime: self.mime.clone(),
            size: self.size,
            sha256: Some(self.sha256.clone()),
            duration_ms: self.duration_ms,
            name: self.name.clone(),
            progress: self.progress as f64,
        }
    }
}

/// One stored direct or group message.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredMessage {
    pub msg_id: u32,
    /// Direct conversation partner (recipient for outgoing, sender for incoming).
    #[serde(default)]
    pub peer: Option<NodeId>,
    #[serde(default)]
    pub channel_id: Option<NodeId>,
    #[serde(default)]
    pub channel_name: Option<String>,
    pub from: NodeId,
    pub to: NodeId,
    #[serde(default)]
    pub from_name: Option<String>,
    pub kind: MessageKind,
    #[serde(default)]
    pub text: Option<String>,
    pub sent_at_ms: u64,
    pub received_at_ms: u64,
    pub outgoing: bool,
    pub delivered: bool,
    pub read: bool,
    /// True when the user cancelled this outgoing message/resource transfer (terminal state).
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub reply_to: Option<u32>,
    #[serde(default)]
    pub thread: Option<u32>,
    #[serde(default)]
    pub attachment: Option<StoredAttachment>,
    #[serde(default)]
    pub position: Option<Position>,
    /// Group messages only: whether the sender signature verified.
    #[serde(default)]
    pub signature_valid: bool,
    /// Group messages only: base64 72-byte sender identity from the inner envelope.
    #[serde(default)]
    pub sender_key: Option<String>,
    /// True when the envelope was replayed from a relay's store-and-forward queue.
    #[serde(default)]
    pub via_store: bool,
}

impl StoredMessage {
    /// v2 history key: v1 key plus the authenticated sender (ADR-0015 §2.1).
    fn index_key(&self) -> (u8, u64, u64, u32, u64) {
        let (scope, target) = if let Some(channel) = self.channel_id {
            (SCOPE_CHANNEL, id_key(channel))
        } else {
            (SCOPE_DIRECT, id_key(self.peer.unwrap_or(self.from)))
        };
        (
            scope,
            target,
            self.sent_at_ms,
            self.msg_id,
            id_key(self.from),
        )
    }

    /// The legacy v1 history key (no sender); only used to validate and migrate old databases.
    fn legacy_index_key(&self) -> (u8, u64, u64, u32) {
        if let Some(channel) = self.channel_id {
            (SCOPE_CHANNEL, id_key(channel), self.sent_at_ms, self.msg_id)
        } else {
            let peer = self.peer.unwrap_or(self.from);
            (SCOPE_DIRECT, id_key(peer), self.sent_at_ms, self.msg_id)
        }
    }

    pub fn is_group(&self) -> bool {
        self.channel_id.is_some()
    }

    pub fn to_message_json(&self) -> MessageJson {
        MessageJson {
            msg_id: self.msg_id,
            src: self.from.to_hex(),
            peer: self
                .peer
                .map(|p| p.to_hex())
                .unwrap_or_else(|| self.to.to_hex()),
            from: self.from.to_hex(),
            to: self.to.to_hex(),
            kind: crate::json::message_kind_str(self.kind).to_string(),
            text: self.text.clone(),
            sent_at_ms: self.sent_at_ms,
            received_at_ms: self.received_at_ms,
            outgoing: self.outgoing,
            delivered: self.delivered,
            read: self.read,
            cancelled: self.cancelled,
            reply_to: self.reply_to,
            thread: self.thread,
            attachment: self.attachment.as_ref().map(StoredAttachment::to_json),
            position: self
                .position
                .as_ref()
                .map(crate::json::PositionJson::from_core),
        }
    }

    pub fn to_group_message_json(&self) -> GroupMessageJson {
        GroupMessageJson {
            msg_id: self.msg_id,
            src: self.from.to_hex(),
            channel_id: self.channel_id.map(|c| c.to_hex()).unwrap_or_default(),
            channel_name: self.channel_name.clone().unwrap_or_default(),
            from: self.from.to_hex(),
            from_name: self.from_name.clone().unwrap_or_else(|| self.from.to_hex()),
            sender_key: self.sender_key.clone().unwrap_or_default(),
            kind: crate::json::message_kind_str(self.kind).to_string(),
            text: self.text.clone(),
            sent_at_ms: self.sent_at_ms,
            outgoing: self.outgoing,
            cancelled: self.cancelled,
            signature_valid: self.signature_valid,
            attachment: self.attachment.as_ref().map(StoredAttachment::to_json),
            position: self
                .position
                .as_ref()
                .map(crate::json::PositionJson::from_core),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContactRecord {
    pub node_id: NodeId,
    pub name: Option<String>,
    /// Base64 of the 72-byte public identity.
    pub identity: String,
    pub last_seen_ms: u64,
    pub added_at_ms: u64,
}

impl ContactRecord {
    pub fn ident(&self) -> Option<openmesh_core::PublicIdentity> {
        let bytes = b64_decode(&self.identity)?;
        openmesh_core::PublicIdentity::from_bytes(&bytes).ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelRecord {
    pub channel_id: NodeId,
    pub name: String,
    /// Base64 32-byte PSK; never leaves the daemon except on `create_channel`.
    pub psk: String,
    pub created_at_ms: u64,
    /// True for the built-in Public Mesh channel (deliberately public, cannot be left/deleted).
    /// Old records without the field deserialize as `false`.
    #[serde(default)]
    pub public: bool,
}

impl ChannelRecord {
    pub fn psk_bytes(&self) -> Option<[u8; 32]> {
        let raw = b64_decode(&self.psk)?;
        raw.try_into().ok()
    }
}

/// Records removed by [`Store::clear_all`] (returned by the confirmed admin reset endpoint).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ClearedCounts {
    pub messages: usize,
    pub contacts: usize,
    pub channels: usize,
    pub nodes: usize,
    pub attachments: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachmentMeta {
    pub id: String,
    pub mime: String,
    pub size: u64,
    pub sha256: String,
    pub name: Option<String>,
    pub duration_ms: Option<u32>,
    pub created_at_ms: u64,
}

/// Result of an id-addressed message lookup (ADR-0015 §2.3).
#[derive(Clone, Debug)]
pub enum MessageLookup {
    /// Exactly one message carries the id (or the caller supplied `src`).
    Found(Box<StoredMessage>),
    /// Several senders use the same id. Sorted, deterministic candidate list.
    Ambiguous {
        msg_id: u32,
        senders: Vec<NodeId>,
    },
    NotFound,
}

/// The redb-backed bridge store.
pub struct Store {
    db: Database,
    path: PathBuf,
}

impl Store {
    /// Open (or create) the database at `path`, migrating a v1 store to schema v2.
    ///
    /// Migration is bounded (one write transaction per [`MIGRATION_BATCH`] rows), resumable
    /// (partial v2 rows are rewritten idempotently) and refuses to start when the v1 tables are
    /// inconsistent. `meta.schema_version` is written last, in the same transaction that drops the
    /// legacy tables.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_inner(path, MIGRATION_BATCH, None)
    }

    #[cfg(test)]
    fn open_with_limits(path: &Path, batch: usize, max_batches: usize) -> Result<Self> {
        Self::open_inner(path, batch, Some(max_batches))
    }

    fn open_inner(path: &Path, batch: usize, max_batches: Option<usize>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating data dir {}", parent.display()))?;
        }
        let db = Database::create(path)
            .with_context(|| format!("opening redb database {}", path.display()))?;
        let version = read_schema_version(&db)?;
        if let Some(version) = version {
            if version > SCHEMA_VERSION {
                bail!(
                    "database {} uses schema version {version}, but this bridge only supports up to {SCHEMA_VERSION}; refusing to open it",
                    path.display()
                );
            }
            if !(1..=SCHEMA_VERSION).contains(&version) {
                bail!(
                    "database {} has an unsupported schema version {version}",
                    path.display()
                );
            }
        }
        let has_legacy = legacy_tables_present(&db)?;
        let needs_migration = match version {
            Some(SCHEMA_VERSION) => false,
            Some(_) => true,
            None => has_legacy,
        };
        if needs_migration {
            // Read-only validation first: never touch or discard an inconsistent store.
            preflight_v1(&db)?;
            ensure_pre_migration_copy(path)?;
            ensure_tables(&db)?;
            if migrate_v1(&db, batch.max(1), max_batches)? {
                verify_v1_migration(&db)?;
                finalize_v1_migration(&db)?;
                remove_pre_migration_copy(path);
            }
        } else {
            ensure_tables(&db)?;
            if version != Some(SCHEMA_VERSION) {
                write_schema_version(&db)?;
            }
            // A copy left over from a migration that already committed is no longer needed.
            remove_pre_migration_copy(path);
        }
        Ok(Self {
            db,
            path: path.to_path_buf(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Current on-disk schema version (read from `meta`; `Store::open` guarantees 2).
    pub fn schema_version(&self) -> Result<u64> {
        read_schema_version(&self.db)?
            .with_context(|| format!("database {} has no schema version", self.path.display()))
    }

    /// On-disk size of the database file, used by the `storage.used_bytes` status field.
    pub fn db_bytes(&self) -> u64 {
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }

    // -----------------------------------------------------------------------------------------
    // Messages
    // -----------------------------------------------------------------------------------------

    pub fn put_message(&self, msg: &StoredMessage) -> Result<()> {
        let body = serde_json::to_vec(msg)?;
        let key = msg.index_key();
        let txn = self.db.begin_write()?;
        {
            let mut history = txn.open_table(HISTORY_V2)?;
            history.insert(key, body.as_slice())?;
            let mut messages = txn.open_table(MESSAGES_V2)?;
            messages.insert((id_key(msg.from), msg.msg_id), body.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// Read one message by its authenticated sender and per-sender id.
    pub fn get_message(&self, sender: NodeId, msg_id: u32) -> Result<Option<StoredMessage>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES_V2)?;
        Ok(match table.get((id_key(sender), msg_id))? {
            Some(value) => Some(serde_json::from_slice(value.value())?),
            None => None,
        })
    }

    /// Resolve a message by id, optionally qualified by its sender (ADR-0015 §2.3).
    ///
    /// Without `src` a message id is only actionable when exactly one stored message carries it.
    /// The bridge never picks one arbitrarily: callers get [`MessageLookup::Ambiguous`] with the
    /// candidate senders instead.
    pub fn lookup_message(&self, msg_id: u32, src: Option<NodeId>) -> Result<MessageLookup> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES_V2)?;
        if let Some(src) = src {
            return Ok(match table.get((id_key(src), msg_id))? {
                Some(value) => {
                    MessageLookup::Found(Box::new(serde_json::from_slice(value.value())?))
                }
                None => MessageLookup::NotFound,
            });
        }
        let mut matches: Vec<(u64, Vec<u8>)> = Vec::new();
        for item in table.iter()? {
            let (key, value) = item?;
            let (sender, id) = key.value();
            if id == msg_id {
                matches.push((sender, value.value().to_vec()));
            }
        }
        match matches.len() {
            0 => Ok(MessageLookup::NotFound),
            1 => {
                let (_, body) = matches.pop().expect("one match");
                Ok(MessageLookup::Found(Box::new(serde_json::from_slice(
                    &body,
                )?)))
            }
            _ => {
                matches.sort_by_key(|(sender, _)| *sender);
                Ok(MessageLookup::Ambiguous {
                    msg_id,
                    senders: matches
                        .into_iter()
                        .map(|(sender, _)| key_id(sender))
                        .collect(),
                })
            }
        }
    }

    /// Delete a message from both indexes.
    pub fn delete_message(&self, sender: NodeId, msg_id: u32) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let mut removed = false;
        {
            let mut messages = txn.open_table(MESSAGES_V2)?;
            if let Some(value) = messages.remove((id_key(sender), msg_id))? {
                let msg: StoredMessage = serde_json::from_slice(value.value())?;
                removed = true;
                let mut history = txn.open_table(HISTORY_V2)?;
                history.remove(msg.index_key())?;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    fn collect_range(
        &self,
        lo: (u8, u64, u64, u32, u64),
        hi: (u8, u64, u64, u32, u64),
        limit: usize,
    ) -> Result<Vec<StoredMessage>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(HISTORY_V2)?;
        let range = table.range(lo..=hi)?;
        // Newest first, then reverse so callers get chronological order.
        let mut out: Vec<StoredMessage> = Vec::new();
        for item in range.rev().take(limit) {
            let (_, value) = item?;
            out.push(serde_json::from_slice(value.value())?);
        }
        out.reverse();
        Ok(out)
    }

    /// Direct-message history with one peer, newest `limit` messages, chronological order.
    pub fn direct_history(
        &self,
        peer: NodeId,
        before_ms: Option<u64>,
        limit: usize,
    ) -> Result<Vec<StoredMessage>> {
        let upper = before_ms.map(|b| b.saturating_sub(1)).unwrap_or(u64::MAX);
        self.collect_range(
            (SCOPE_DIRECT, id_key(peer), 0, 0, 0),
            (SCOPE_DIRECT, id_key(peer), upper, u32::MAX, u64::MAX),
            limit.clamp(1, 1000),
        )
    }

    /// Channel history, newest `limit` messages, chronological order.
    pub fn channel_history(
        &self,
        channel: NodeId,
        before_ms: Option<u64>,
        limit: usize,
    ) -> Result<Vec<StoredMessage>> {
        let upper = before_ms.map(|b| b.saturating_sub(1)).unwrap_or(u64::MAX);
        self.collect_range(
            (SCOPE_CHANNEL, id_key(channel), 0, 0, 0),
            (SCOPE_CHANNEL, id_key(channel), upper, u32::MAX, u64::MAX),
            limit.clamp(1, 1000),
        )
    }

    /// All messages sent at or after `since_ms` (capped), oldest first. Used for `sync`.
    pub fn messages_since(&self, since_ms: u64, cap: usize) -> Result<Vec<StoredMessage>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(HISTORY_V2)?;
        let mut out = Vec::new();
        for item in table.range(
            (0u8, 0u64, 0u64, 0u32, 0u64)..=(255u8, u64::MAX, u64::MAX, u32::MAX, u64::MAX),
        )? {
            let (_, value) = item?;
            let msg: StoredMessage = serde_json::from_slice(value.value())?;
            if msg.sent_at_ms >= since_ms {
                out.push(msg);
                if out.len() >= cap {
                    break;
                }
            }
        }
        out.sort_by_key(|m| (m.sent_at_ms, m.msg_id, id_key(m.from)));
        Ok(out)
    }

    pub fn message_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES_V2)?;
        Ok(table.len()? as usize)
    }

    /// Distinct direct peers that have messages, most recent first.
    pub fn direct_peers(&self) -> Result<Vec<NodeId>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(HISTORY_V2)?;
        let mut seen = HashSet::new();
        let mut peers = Vec::new();
        for item in table.range(
            (SCOPE_DIRECT, 0u64, 0u64, 0u32, 0u64)
                ..=(SCOPE_DIRECT, u64::MAX, u64::MAX, u32::MAX, u64::MAX),
        )? {
            let (key, _) = item?;
            let peer = key.value().1;
            if seen.insert(peer) {
                peers.push(key_id(peer));
            }
        }
        Ok(peers)
    }

    // -----------------------------------------------------------------------------------------
    // Contacts
    // -----------------------------------------------------------------------------------------

    pub fn put_contact(&self, contact: &ContactRecord) -> Result<()> {
        let body = serde_json::to_vec(contact)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(CONTACTS)?;
            table.insert(id_key(contact.node_id), body.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_contact(&self, node: NodeId) -> Result<Option<ContactRecord>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CONTACTS)?;
        Ok(match table.get(id_key(node))? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn list_contacts(&self) -> Result<Vec<ContactRecord>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CONTACTS)?;
        let mut out = Vec::new();
        for item in table.range::<u64>(..)? {
            let (_, value) = item?;
            out.push(serde_json::from_slice(value.value())?);
        }
        out.sort_by_key(|c: &ContactRecord| c.added_at_ms);
        Ok(out)
    }

    pub fn remove_contact(&self, node: NodeId) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed;
        {
            let mut table = txn.open_table(CONTACTS)?;
            removed = table.remove(id_key(node))?.is_some();
        }
        txn.commit()?;
        Ok(removed)
    }

    pub fn contact_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CONTACTS)?;
        Ok(table.len()? as usize)
    }

    // -----------------------------------------------------------------------------------------
    // Channels
    // -----------------------------------------------------------------------------------------

    pub fn put_channel(&self, channel: &ChannelRecord) -> Result<()> {
        let body = serde_json::to_vec(channel)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(CHANNELS)?;
            table.insert(id_key(channel.channel_id), body.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_channel(&self, channel: NodeId) -> Result<Option<ChannelRecord>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CHANNELS)?;
        Ok(match table.get(id_key(channel))? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn list_channels(&self) -> Result<Vec<ChannelRecord>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CHANNELS)?;
        let mut out = Vec::new();
        for item in table.range::<u64>(..)? {
            let (_, value) = item?;
            out.push(serde_json::from_slice(value.value())?);
        }
        out.sort_by_key(|c: &ChannelRecord| c.created_at_ms);
        Ok(out)
    }

    pub fn remove_channel(&self, channel: NodeId) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed;
        {
            let mut table = txn.open_table(CHANNELS)?;
            removed = table.remove(id_key(channel))?.is_some();
        }
        txn.commit()?;
        Ok(removed)
    }

    pub fn channel_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(CHANNELS)?;
        Ok(table.len()? as usize)
    }

    /// Clear all user/mesh data: messages + history, contacts, channels, discovered nodes and
    /// attachment metadata. `meta` (identity/sequence counters/config) is deliberately preserved;
    /// the engine task re-creates the built-in Public Mesh channel after calling this.
    ///
    /// Returns the number of records removed per table. Attachment payload files on disk are
    /// removed separately by [`crate::attachments::AttachmentStore::clear_files`].
    pub fn clear_all(&self) -> Result<ClearedCounts> {
        let txn = self.db.begin_write()?;
        let mut counts = ClearedCounts::default();
        {
            let mut table = txn.open_table(MESSAGES_V2)?;
            counts.messages = table.len()? as usize;
            while table.pop_first()?.is_some() {}
        }
        {
            let mut table = txn.open_table(HISTORY_V2)?;
            while table.pop_first()?.is_some() {}
        }
        {
            let mut table = txn.open_table(CONTACTS)?;
            counts.contacts = table.len()? as usize;
            while table.pop_first()?.is_some() {}
        }
        {
            let mut table = txn.open_table(CHANNELS)?;
            counts.channels = table.len()? as usize;
            while table.pop_first()?.is_some() {}
        }
        {
            let mut table = txn.open_table(NODES)?;
            counts.nodes = table.len()? as usize;
            while table.pop_first()?.is_some() {}
        }
        {
            let mut table = txn.open_table(ATTACHMENTS)?;
            counts.attachments = table.len()? as usize;
            while table.pop_first()?.is_some() {}
        }
        txn.commit()?;
        Ok(counts)
    }

    // -----------------------------------------------------------------------------------------
    // Nodes
    // -----------------------------------------------------------------------------------------

    pub fn put_node(&self, node: &NodeJson) -> Result<()> {
        let Some(id) = NodeId::from_hex(&node.node_id).ok() else {
            anyhow::bail!("invalid node id {}", node.node_id);
        };
        let body = serde_json::to_vec(node)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(NODES)?;
            table.insert(id_key(id), body.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_nodes(&self) -> Result<Vec<NodeJson>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(NODES)?;
        let mut out = Vec::new();
        for item in table.range::<u64>(..)? {
            let (_, value) = item?;
            out.push(serde_json::from_slice(value.value())?);
        }
        out.sort_by_key(|n: &NodeJson| n.last_seen_ms);
        out.reverse();
        Ok(out)
    }

    pub fn node_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(NODES)?;
        Ok(table.len()? as usize)
    }

    // -----------------------------------------------------------------------------------------
    // Attachments
    // -----------------------------------------------------------------------------------------

    pub fn put_attachment(&self, meta: &AttachmentMeta) -> Result<()> {
        let body = serde_json::to_vec(meta)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(ATTACHMENTS)?;
            table.insert(meta.id.as_str(), body.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_attachment(&self, id: &str) -> Result<Option<AttachmentMeta>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(ATTACHMENTS)?;
        Ok(match table.get(id)? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn attachment_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(ATTACHMENTS)?;
        Ok(table.len()? as usize)
    }

    // -----------------------------------------------------------------------------------------
    // Meta
    // -----------------------------------------------------------------------------------------

    pub fn get_meta(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(META)?;
        Ok(table.get(key)?.map(|v| v.value().to_vec()))
    }

    pub fn set_meta(&self, key: &str, value: &[u8]) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(META)?;
            table.insert(key, value)?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_meta_json<T: for<'de> Deserialize<'de>>(&self, key: &str) -> Result<Option<T>> {
        Ok(match self.get_meta(key)? {
            Some(bytes) => Some(serde_json::from_slice(&bytes)?),
            None => None,
        })
    }

    pub fn set_meta_json<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.set_meta(key, &serde_json::to_vec(value)?)
    }
}

// ---------------------------------------------------------------------------------------------
// Schema v2 migration (ADR-0015 §2.1)
// ---------------------------------------------------------------------------------------------

fn read_schema_version(db: &Database) -> Result<Option<u64>> {
    let txn = db.begin_read()?;
    match txn.open_table(META) {
        Ok(table) => match table.get(SCHEMA_VERSION_KEY)? {
            Some(value) => {
                let raw: [u8; 8] = value
                    .value()
                    .try_into()
                    .context("meta.schema_version is corrupt (expected 8 bytes)")?;
                Ok(Some(u64::from_be_bytes(raw)))
            }
            None => Ok(None),
        },
        Err(TableError::TableDoesNotExist(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn legacy_tables_present(db: &Database) -> Result<bool> {
    let txn = db.begin_read()?;
    for handle in txn.list_tables()? {
        let name = handle.name();
        if name == V1_MESSAGES.name() || name == V1_HISTORY.name() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Create every current table up front so read-only transactions never miss one.
///
/// The legacy v1 tables are deliberately not created: a fresh database starts at schema v2.
fn ensure_tables(db: &Database) -> Result<()> {
    let txn = db.begin_write()?;
    {
        txn.open_table(HISTORY_V2)?;
        txn.open_table(MESSAGES_V2)?;
        txn.open_table(CONTACTS)?;
        txn.open_table(CHANNELS)?;
        txn.open_table(NODES)?;
        txn.open_table(ATTACHMENTS)?;
        txn.open_table(META)?;
    }
    txn.commit()?;
    Ok(())
}

fn write_schema_version(db: &Database) -> Result<()> {
    let txn = db.begin_write()?;
    {
        let mut table = txn.open_table(META)?;
        let version = SCHEMA_VERSION.to_be_bytes();
        table.insert(SCHEMA_VERSION_KEY, version.as_slice())?;
    }
    txn.commit()?;
    Ok(())
}

/// Validate the legacy tables before a single byte is migrated.
///
/// A v1 row is a serialized [`StoredMessage`] (the decoded envelope); `from` is the authenticated
/// sender recovered for the composite key. Malformed records, a missing message/history partner,
/// a mismatched index key or an all-zero sender abort the migration with the store untouched.
fn preflight_v1(db: &Database) -> Result<()> {
    if !legacy_tables_present(db)? {
        return Ok(());
    }
    let txn = db.begin_read()?;
    let messages = match txn.open_table(V1_MESSAGES) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => {
            bail!("legacy store is missing its `messages` table; refusing to migrate")
        }
        Err(error) => return Err(error.into()),
    };
    let history = match txn.open_table(V1_HISTORY) {
        Ok(table) => table,
        Err(TableError::TableDoesNotExist(_)) => {
            bail!("legacy store is missing its `history` table; refusing to migrate")
        }
        Err(error) => return Err(error.into()),
    };
    let message_count = messages.len()? as usize;
    let history_count = history.len()? as usize;
    if message_count > history_count {
        bail!(
            "legacy store is inconsistent: {message_count} message rows but only {history_count} history rows; refusing to migrate without discarding data"
        );
    }
    for item in history.iter()? {
        let (key, value) = item?;
        let record: StoredMessage = serde_json::from_slice(value.value()).with_context(|| {
            format!(
                "legacy history entry {:?} is not a valid message record; refusing to migrate",
                key.value()
            )
        })?;
        if key.value() != record.legacy_index_key() {
            bail!(
                "legacy history entry {:?} does not match its message key {:?}; refusing to migrate",
                key.value(),
                record.legacy_index_key()
            );
        }
        if record.from == NodeId::ZERO {
            bail!(
                "legacy history entry {:?} has no recoverable sender; refusing to migrate",
                key.value()
            );
        }
        if messages.get(record.msg_id)?.is_none() {
            bail!(
                "legacy history entry {:?} has no message row for id {}; refusing to migrate",
                key.value(),
                record.msg_id
            );
        }
    }
    for item in messages.iter()? {
        let (key, value) = item?;
        let record: StoredMessage = serde_json::from_slice(value.value()).with_context(|| {
            format!(
                "legacy message {} is not a valid message record; refusing to migrate",
                key.value()
            )
        })?;
        if record.msg_id != key.value() {
            bail!(
                "legacy message key {} does not match its record id {}; refusing to migrate",
                key.value(),
                record.msg_id
            );
        }
        if record.from == NodeId::ZERO {
            bail!(
                "legacy message {} has no recoverable sender; refusing to migrate",
                key.value()
            );
        }
        match history.get(record.legacy_index_key())? {
            Some(entry) if entry.value() == value.value() => {}
            Some(_) => bail!(
                "legacy message {} and its history entry disagree; refusing to migrate",
                key.value()
            ),
            None => bail!(
                "legacy message {} has no history entry; refusing to migrate",
                key.value()
            ),
        }
    }
    Ok(())
}

/// Migrate the legacy tables in bounded write transactions.
///
/// Every batch re-writes rows that a previous interrupted run already copied, so a restart is
/// idempotent. Returns `true` once the legacy history table is exhausted. `max_batches` is a
/// test-only seam that simulates an interrupted migration.
fn migrate_v1(db: &Database, batch: usize, max_batches: Option<usize>) -> Result<bool> {
    if !legacy_tables_present(db)? {
        return Ok(true);
    }
    let mut start: Option<(u8, u64, u64, u32)> = None;
    let mut batches = 0usize;
    loop {
        if max_batches.is_some_and(|limit| batches >= limit) {
            return Ok(false);
        }
        let (processed, last_key) = {
            let txn = db.begin_write()?;
            let (processed, last_key) = {
                let legacy = txn.open_table(V1_HISTORY)?;
                let mut messages = txn.open_table(MESSAGES_V2)?;
                let mut history = txn.open_table(HISTORY_V2)?;
                let range = match start {
                    Some(key) => legacy.range((Bound::Excluded(key), Bound::Unbounded))?,
                    None => legacy.range::<(u8, u64, u64, u32)>(..)?,
                };
                let mut processed = 0usize;
                let mut last_key = None;
                for item in range {
                    let (key, value) = item?;
                    let record: StoredMessage = serde_json::from_slice(value.value())?;
                    messages.insert((id_key(record.from), record.msg_id), value.value())?;
                    history.insert(record.index_key(), value.value())?;
                    last_key = Some(key.value());
                    processed += 1;
                    if processed >= batch {
                        break;
                    }
                }
                (processed, last_key)
            };
            txn.commit()?;
            (processed, last_key)
        };
        batches += 1;
        start = last_key;
        if processed < batch {
            return Ok(true);
        }
    }
}

/// Confirm that every legacy history row and every distinct `(sender, id)` reached the v2 tables.
fn verify_v1_migration(db: &Database) -> Result<()> {
    let txn = db.begin_read()?;
    let legacy = txn.open_table(V1_HISTORY)?;
    let messages = txn.open_table(MESSAGES_V2)?;
    let history = txn.open_table(HISTORY_V2)?;
    let mut expected: HashSet<(u64, u32)> = HashSet::new();
    let mut rows = 0usize;
    for item in legacy.iter()? {
        let (_, value) = item?;
        let record: StoredMessage = serde_json::from_slice(value.value())?;
        let Some(copied) = history.get(record.index_key())? else {
            bail!(
                "migration verification failed: message id {} from {} is missing from history_v2",
                record.msg_id,
                record.from
            );
        };
        if copied.value() != value.value() {
            bail!(
                "migration verification failed: message id {} from {} changed during migration",
                record.msg_id,
                record.from
            );
        }
        expected.insert((id_key(record.from), record.msg_id));
        rows += 1;
    }
    if rows != history.len()? as usize {
        bail!("migration verification failed: history_v2 row count differs from the legacy table");
    }
    if expected.len() != messages.len()? as usize {
        bail!(
            "migration verification failed: messages_v2 row count differs from the migrated keys"
        );
    }
    for key in &expected {
        if messages.get(*key)?.is_none() {
            bail!(
                "migration verification failed: no messages_v2 row for sender {:016x} and id {}",
                key.0,
                key.1
            );
        }
    }
    Ok(())
}

/// Drop the legacy tables and record the new schema version atomically (version written last).
fn finalize_v1_migration(db: &Database) -> Result<()> {
    let txn = db.begin_write()?;
    txn.delete_table(V1_MESSAGES)?;
    txn.delete_table(V1_HISTORY)?;
    {
        let mut meta = txn.open_table(META)?;
        let version = SCHEMA_VERSION.to_be_bytes();
        meta.insert(SCHEMA_VERSION_KEY, version.as_slice())?;
    }
    txn.commit()?;
    Ok(())
}

fn migration_backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(MIGRATION_BACKUP_SUFFIX);
    PathBuf::from(name)
}

/// Keep one pre-migration copy beside the database (`0600` on Unix). A copy left by an earlier
/// interrupted attempt is reused rather than overwritten, so it always precedes any v2 write.
fn ensure_pre_migration_copy(path: &Path) -> Result<()> {
    let backup = migration_backup_path(path);
    if backup.exists() {
        return Ok(());
    }
    std::fs::copy(path, &backup).with_context(|| {
        format!(
            "copying {} to {} before the schema v2 migration (free disk equal to the database size is required)",
            path.display(),
            backup.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&backup, std::fs::Permissions::from_mode(0o600)).with_context(
            || {
                format!(
                    "setting mode 0600 on the pre-migration copy {}",
                    backup.display()
                )
            },
        )?;
    }
    Ok(())
}

fn remove_pre_migration_copy(path: &Path) {
    let backup = migration_backup_path(path);
    match std::fs::remove_file(&backup) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::warn!(
            path = %backup.display(),
            %error,
            "could not remove the pre-migration database copy"
        ),
    }
}

/// Encode a public identity as the base64 form used in contact records.
pub fn identity_b64(ident: &openmesh_core::PublicIdentity) -> String {
    b64(&ident.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_store() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(&dir.path().join("test.redb")).unwrap();
        (dir, store)
    }

    fn msg(id: u32, peer: NodeId, sent: u64, outgoing: bool) -> StoredMessage {
        StoredMessage {
            msg_id: id,
            peer: Some(peer),
            channel_id: None,
            channel_name: None,
            from: if outgoing { NodeId::new([9; 8]) } else { peer },
            to: if outgoing { peer } else { NodeId::new([9; 8]) },
            from_name: None,
            kind: MessageKind::Text,
            text: Some(format!("message {id}")),
            sent_at_ms: sent,
            received_at_ms: sent,
            outgoing,
            delivered: false,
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

    #[test]
    fn message_roundtrip_and_lookup() {
        let (_dir, store) = temp_store();
        let peer = NodeId::new([7; 8]);
        let mut m = msg(1, peer, 1_000, true);
        m.delivered = true;
        store.put_message(&m).unwrap();
        let found = store.get_message(NodeId::new([9; 8]), 1).unwrap().unwrap();
        assert_eq!(found.text.as_deref(), Some("message 1"));
        assert_eq!(found.peer, Some(peer));
        assert!(found.delivered);
        assert_eq!(store.message_count().unwrap(), 1);
    }

    #[test]
    fn history_is_chronological_and_limited() {
        let (_dir, store) = temp_store();
        let peer = NodeId::new([7; 8]);
        for i in 1..=10u32 {
            store
                .put_message(&msg(i, peer, i as u64 * 100, i % 2 == 0))
                .unwrap();
        }
        let all = store.direct_history(peer, None, 100).unwrap();
        assert_eq!(all.len(), 10);
        assert_eq!(all.first().unwrap().msg_id, 1);
        assert_eq!(all.last().unwrap().msg_id, 10);
        let last3 = store.direct_history(peer, None, 3).unwrap();
        assert_eq!(
            last3.iter().map(|m| m.msg_id).collect::<Vec<_>>(),
            vec![8, 9, 10]
        );
        let before = store.direct_history(peer, Some(550), 100).unwrap();
        assert_eq!(
            before.iter().map(|m| m.msg_id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn group_history_is_separate_from_direct() {
        let (_dir, store) = temp_store();
        let channel = NodeId::new([4; 8]);
        let peer = NodeId::new([7; 8]);
        store.put_message(&msg(1, peer, 100, false)).unwrap();
        let mut group = msg(2, peer, 200, false);
        group.peer = None;
        group.channel_id = Some(channel);
        group.channel_name = Some("family".into());
        store.put_message(&group).unwrap();
        assert_eq!(store.direct_history(peer, None, 100).unwrap().len(), 1);
        let g = store.channel_history(channel, None, 100).unwrap();
        assert_eq!(g.len(), 1);
        assert!(g[0].is_group());
        let json = g[0].to_group_message_json();
        assert_eq!(json.channel_name, "family");
    }

    #[test]
    fn delete_removes_from_both_indexes() {
        let (_dir, store) = temp_store();
        let peer = NodeId::new([7; 8]);
        store.put_message(&msg(1, peer, 100, true)).unwrap();
        assert!(store.delete_message(NodeId::new([9; 8]), 1).unwrap());
        assert!(store.get_message(NodeId::new([9; 8]), 1).unwrap().is_none());
        assert!(store.direct_history(peer, None, 100).unwrap().is_empty());
        assert!(!store.delete_message(NodeId::new([9; 8]), 1).unwrap());
    }

    #[test]
    fn messages_since_returns_chronological() {
        let (_dir, store) = temp_store();
        let a = NodeId::new([1; 8]);
        let b = NodeId::new([2; 8]);
        store.put_message(&msg(1, a, 100, false)).unwrap();
        store.put_message(&msg(2, b, 300, false)).unwrap();
        store.put_message(&msg(3, a, 200, false)).unwrap();
        let since = store.messages_since(150, 100).unwrap();
        assert_eq!(
            since.iter().map(|m| m.msg_id).collect::<Vec<_>>(),
            vec![3, 2]
        );
        assert_eq!(store.messages_since(0, 2).unwrap().len(), 2);
    }

    #[test]
    fn persistence_survives_reopen() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("persist.redb");
        let peer = NodeId::new([7; 8]);
        {
            let store = Store::open(&path).unwrap();
            store.put_message(&msg(1, peer, 100, true)).unwrap();
            store
                .put_channel(&ChannelRecord {
                    channel_id: NodeId::new([3; 8]),
                    name: "family".into(),
                    psk: b64(&[7u8; 32]),
                    created_at_ms: 1,
                    public: false,
                })
                .unwrap();
            let ident = openmesh_core::Identity::from_seed(&[2u8; 32]).public();
            store
                .put_contact(&ContactRecord {
                    node_id: ident.node_id,
                    name: Some("bob".into()),
                    identity: identity_b64(&ident),
                    last_seen_ms: 5,
                    added_at_ms: 5,
                })
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.message_count().unwrap(), 1);
        let channels = store.list_channels().unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].psk_bytes().unwrap(), [7u8; 32]);
        let contacts = store.list_contacts().unwrap();
        assert_eq!(contacts.len(), 1);
        assert!(contacts[0].ident().is_some());
    }

    #[test]
    fn clear_all_removes_user_data_but_keeps_meta() {
        let (_dir, store) = temp_store();
        let peer = NodeId::new([7; 8]);
        store.put_message(&msg(1, peer, 100, true)).unwrap();
        let ident = openmesh_core::Identity::from_seed(&[2u8; 32]).public();
        store
            .put_contact(&ContactRecord {
                node_id: ident.node_id,
                name: Some("bob".into()),
                identity: identity_b64(&ident),
                last_seen_ms: 5,
                added_at_ms: 5,
            })
            .unwrap();
        store
            .put_channel(&ChannelRecord {
                channel_id: NodeId::new([3; 8]),
                name: "family".into(),
                psk: b64(&[7u8; 32]),
                created_at_ms: 1,
                public: false,
            })
            .unwrap();
        store
            .put_node(&NodeJson::from_identity(&ident, "bob", false))
            .unwrap();
        let meta = AttachmentMeta {
            id: "att_0123456789ab".into(),
            mime: "image/png".into(),
            size: 3,
            sha256: "ab".repeat(32),
            name: None,
            duration_ms: None,
            created_at_ms: 1,
        };
        store.put_attachment(&meta).unwrap();
        store
            .set_meta_json("config", &serde_json::json!({"name":"keep"}))
            .unwrap();

        let counts = store.clear_all().unwrap();
        assert_eq!(counts.messages, 1);
        assert_eq!(counts.contacts, 1);
        assert_eq!(counts.channels, 1);
        assert_eq!(counts.nodes, 1);
        assert_eq!(counts.attachments, 1);
        assert_eq!(store.message_count().unwrap(), 0);
        assert_eq!(store.contact_count().unwrap(), 0);
        assert_eq!(store.channel_count().unwrap(), 0);
        assert_eq!(store.list_nodes().unwrap().len(), 0);
        assert!(store.get_attachment(&meta.id).unwrap().is_none());
        let config: Option<serde_json::Value> = store.get_meta_json("config").unwrap();
        assert_eq!(
            config.unwrap()["name"],
            "keep",
            "meta/config must be preserved"
        );
    }

    #[test]
    fn nodes_and_meta_roundtrip() {
        let (_dir, store) = temp_store();
        let ident = openmesh_core::Identity::from_seed(&[3u8; 32]).public();
        let node = NodeJson::from_identity(&ident, "solar-ridge", false);
        store.put_node(&node).unwrap();
        let nodes = store.list_nodes().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].name, "solar-ridge");
        store
            .set_meta_json("config", &serde_json::json!({"name":"x"}))
            .unwrap();
        let config: Option<serde_json::Value> = store.get_meta_json("config").unwrap();
        assert_eq!(config.unwrap()["name"], "x");
    }

    #[test]
    fn attachment_meta_roundtrip() {
        let (_dir, store) = temp_store();
        let meta = AttachmentMeta {
            id: "att_0123456789ab".into(),
            mime: "image/jpeg".into(),
            size: 5120,
            sha256: "ab".repeat(32),
            name: Some("trail.jpg".into()),
            duration_ms: None,
            created_at_ms: 1,
        };
        store.put_attachment(&meta).unwrap();
        let got = store.get_attachment(&meta.id).unwrap().unwrap();
        assert_eq!(got.mime, "image/jpeg");
        assert_eq!(store.attachment_count().unwrap(), 1);
        assert!(store.get_attachment("att_missing").unwrap().is_none());
    }

    // -------------------------------------------------------------------------------------
    // Schema v2 (ADR-0015)
    // -------------------------------------------------------------------------------------

    /// Write a v1 (`messages`/`history` keyed by msg_id alone) database the way old bridges did.
    fn seed_v1_db(path: &Path, records: &[StoredMessage]) {
        let db = Database::create(path).unwrap();
        let txn = db.begin_write().unwrap();
        {
            let mut messages = txn.open_table(V1_MESSAGES).unwrap();
            let mut history = txn.open_table(V1_HISTORY).unwrap();
            for record in records {
                let body = serde_json::to_vec(record).unwrap();
                messages.insert(record.msg_id, body.as_slice()).unwrap();
                history
                    .insert(record.legacy_index_key(), body.as_slice())
                    .unwrap();
            }
        }
        txn.commit().unwrap();
    }

    #[test]
    fn fresh_store_starts_at_schema_v2_without_legacy_tables() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("fresh.redb");
        {
            let store = Store::open(&path).unwrap();
            assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
            assert!(!legacy_tables_present(&store.db).unwrap());
        }
        // Reopening a v2 store is a no-op: no v1 tables are recreated.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert!(!legacy_tables_present(&store.db).unwrap());
        assert!(!migration_backup_path(&path).exists());
    }

    #[test]
    fn same_id_from_two_senders_is_ambiguous_without_src() {
        let (_dir, store) = temp_store();
        let alice = NodeId::new([1; 8]);
        let bob = NodeId::new([2; 8]);
        store.put_message(&msg(7, alice, 100, false)).unwrap();
        store.put_message(&msg(7, bob, 200, false)).unwrap();
        assert_eq!(store.message_count().unwrap(), 2);
        match store.lookup_message(7, None).unwrap() {
            MessageLookup::Ambiguous { msg_id, senders } => {
                assert_eq!(msg_id, 7);
                assert_eq!(senders, vec![alice, bob]);
            }
            other => panic!("expected ambiguity, got {other:?}"),
        }
        assert!(matches!(
            store.lookup_message(7, Some(alice)).unwrap(),
            MessageLookup::Found(ref message) if message.from == alice
        ));
        assert!(matches!(
            store.lookup_message(7, Some(bob)).unwrap(),
            MessageLookup::Found(ref message) if message.from == bob
        ));
        assert!(matches!(
            store.lookup_message(8, None).unwrap(),
            MessageLookup::NotFound
        ));
        assert!(matches!(
            store.lookup_message(7, Some(NodeId::new([3; 8]))).unwrap(),
            MessageLookup::NotFound
        ));
        // Sender-qualified delete touches only one row.
        assert!(store.delete_message(alice, 7).unwrap());
        assert!(store.get_message(alice, 7).unwrap().is_none());
        assert!(store.get_message(bob, 7).unwrap().is_some());
        assert_eq!(store.message_count().unwrap(), 1);
        // The remaining id is now unique.
        assert!(matches!(
            store.lookup_message(7, None).unwrap(),
            MessageLookup::Found(ref message) if message.from == bob
        ));
    }

    #[test]
    fn v1_migration_preserves_colliding_senders_and_ordering() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("legacy.redb");
        let alice = NodeId::new([1; 8]);
        let bob = NodeId::new([2; 8]);
        // v1 could only keep one body per id; both history rows carry the full record.
        let first = msg(7, alice, 100, false);
        let second = msg(7, bob, 200, false);
        seed_v1_db(&path, &[first, second]);
        // Unrelated meta (the persisted runtime config) must survive the migration.
        {
            let db = Database::create(&path).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut meta = txn.open_table(META).unwrap();
                meta.insert("config", br#"{"name":"keep"}"#.as_slice())
                    .unwrap();
            }
            txn.commit().unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.message_count().unwrap(), 2);
        assert!(!legacy_tables_present(&store.db).unwrap());
        assert!(!migration_backup_path(&path).exists());
        let config: Option<serde_json::Value> = store.get_meta_json("config").unwrap();
        assert_eq!(config.unwrap()["name"], "keep");

        let alice_row = store.get_message(alice, 7).unwrap().expect("alice row");
        assert_eq!(alice_row.from, alice);
        assert_eq!(alice_row.text.as_deref(), Some("message 7"));
        let bob_row = store.get_message(bob, 7).unwrap().expect("bob row");
        assert_eq!(bob_row.from, bob);
        assert_eq!(store.direct_history(alice, None, 10).unwrap().len(), 1);
        assert_eq!(store.direct_history(bob, None, 10).unwrap().len(), 1);
        let all = store.messages_since(0, 10).unwrap();
        assert_eq!(
            all.iter().map(|m| m.from).collect::<Vec<_>>(),
            vec![alice, bob],
            "history_v2 ordering keeps the two senders distinct"
        );
    }

    #[test]
    fn v1_migration_resumes_after_an_interrupted_batch_run() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("resume.redb");
        let peer = NodeId::new([7; 8]);
        let records: Vec<StoredMessage> = (1..=5u32)
            .map(|id| msg(id, peer, id as u64, false))
            .collect();
        seed_v1_db(&path, &records);

        // First "process run": one batch of two rows, then the store is dropped mid-migration.
        {
            let store = Store::open_with_limits(&path, 2, 1).unwrap();
            let backup = migration_backup_path(&path);
            assert!(
                backup.exists(),
                "the pre-migration copy is kept until verification commits"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
                assert_eq!(
                    mode, 0o600,
                    "the pre-migration copy must not be world-readable"
                );
            }
            assert!(legacy_tables_present(&store.db).unwrap());
            assert!(store.schema_version().is_err(), "version is written last");
        }
        // Second run finishes the migration idempotently.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert_eq!(store.message_count().unwrap(), 5);
        assert_eq!(store.direct_history(peer, None, 10).unwrap().len(), 5);
        assert!(!legacy_tables_present(&store.db).unwrap());
        assert!(!migration_backup_path(&path).exists());
    }

    #[test]
    fn v1_migration_refuses_an_inconsistent_store_without_discarding_data() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("broken.redb");
        let peer = NodeId::new([7; 8]);
        let record = msg(3, peer, 300, false);
        {
            let db = Database::create(&path).unwrap();
            let txn = db.begin_write().unwrap();
            {
                let mut messages = txn.open_table(V1_MESSAGES).unwrap();
                let _history = txn.open_table(V1_HISTORY).unwrap();
                let body = serde_json::to_vec(&record).unwrap();
                messages.insert(record.msg_id, body.as_slice()).unwrap();
                // Deliberately no matching history row: an orphaned message row is inconsistent.
            }
            txn.commit().unwrap();
        }
        let error = match Store::open(&path) {
            Ok(_) => panic!("an inconsistent v1 store must not open"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains("refusing to migrate"), "{error}");
        assert!(!migration_backup_path(&path).exists());
        // The legacy data is still there and untouched.
        let db = Database::create(&path).unwrap();
        let txn = db.begin_read().unwrap();
        let messages = txn.open_table(V1_MESSAGES).unwrap();
        assert_eq!(messages.len().unwrap(), 1);
        let history = txn.open_table(V1_HISTORY).unwrap();
        assert_eq!(history.len().unwrap(), 0);
    }

    #[test]
    fn v1_migration_keeps_a_retry_duplicate_in_order() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("retry.redb");
        let peer = NodeId::new([7; 8]);
        // A retried message leaves the old (older sent_at) history row behind in v1.
        let old = msg(4, peer, 100, true);
        let mut new = old.clone();
        new.sent_at_ms = 200;
        new.text = Some("retried".into());
        seed_v1_db(&path, &[old, new]);

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        // messages_v2 is keyed by (sender, id), so the newest body wins deterministically.
        let local = NodeId::new([9; 8]);
        let current = store.get_message(local, 4).unwrap().unwrap();
        assert_eq!(current.text.as_deref(), Some("retried"));
        // Both ordered history rows survive, matching the v1 behaviour.
        let history = store.direct_history(peer, None, 10).unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].text.as_deref(), Some("message 4"));
        assert_eq!(history[1].text.as_deref(), Some("retried"));
    }
}
