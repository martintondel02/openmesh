// SPDX-License-Identifier: AGPL-3.0-or-later
// Store-and-forward queue (PROTOCOL.md §10): fixed-size, encrypted envelopes only, no heap.
//
// Relays retain complete original frame bytes so they can replay them verbatim with a fresh
// TTL (the AEAD AAD excludes the TTL, so the ciphertext survives the replay). Retention is
// keyed by (dst unicast node id, clear-text msg_ref). Announces/ACKs/offers/wants are never
// stored, and channel-addressed frames are never stored (address-class bit, §3).
#ifndef OPENMESH_OM_STORE_H
#define OPENMESH_OM_STORE_H

#include <cstddef>
#include <cstdint>

#include "openmesh/om_types.h"

#ifndef OM_STORE_CAPACITY
#define OM_STORE_CAPACITY 48
#endif

namespace om {

// Storage backend injected by the board HAL (LittleFS on ESP32, InternalFileSystem on nRF52,
// in-memory on host). Defined here (not om_engine.h) so the page cache can use it without
// depending on the engine.
class StorageBackend {
public:
    virtual ~StorageBackend() = default;
    virtual bool load(const char* name, uint8_t* out, size_t capacity, size_t& len) = 0;
    virtual bool save(const char* name, const uint8_t* data, size_t len) = 0;
    virtual bool remove(const char* name) = 0;
    // Distinguishes "missing" from "present but unreadable" where the filesystem can. Sequence
    // persistence uses this to fail closed on a corrupt/unreadable slot instead of treating it
    // as a fresh device. Backends without a cheap existence check may keep the default.
    virtual bool exists(const char* name) {
        (void)name;
        return false;
    }
};

struct StoredEnvelope {
    bool used = false;
    NodeId dst{};
    NodeId src{};
    uint32_t msg_ref = 0;
    uint32_t seq = 0;
    uint32_t stored_at_ms = 0;   // low 32 bits of monotonic ms
    uint32_t expires_at_ms = 0;  // low 32 bits
    uint8_t frame_len = 0;
    uint8_t frame[kMtu]{};  // original frame bytes including header
};

class StoreQueue {
public:
    static constexpr size_t kCapacity = OM_STORE_CAPACITY;
    static constexpr size_t kRecordSize =
        1 + 8 + 8 + 4 + 4 + 4 + 4 + 1 + kMtu + 4;  // includes trailing CRC32
    // Legacy (pre-ADR-0017) overwrite-in-place blob: magic + fixed records. Still read for
    // migration; new writes use the record-slot format below.
    static constexpr size_t kSerializedSize = 4 + kCapacity * kRecordSize;  // magic + records
    static constexpr size_t kEnvelopePayloadSize = kRecordSize - 4;  // record bytes without CRC
    // Record header: magic "OMR1" | epoch | payload_len | crc32(payload). Header first, so a
    // reader can reject an incomplete record without trusting its payload.
    static constexpr size_t kSlotRecordHeaderSize = 16;
    // Trailing commit marker, written last in the slot byte stream: readers only trust a slot
    // whose trailer matches the records region. A partial write has no valid trailer.
    static constexpr size_t kSlotTrailerSize = 20;
    static constexpr size_t kSlotMaxSize =
        kSlotTrailerSize + kCapacity * (kSlotRecordHeaderSize + kEnvelopePayloadSize);
    static constexpr uint8_t kSlotCount = 2;
    static constexpr const char* kSlotName[kSlotCount] = {"om_store.s0", "om_store.s1"};
    static constexpr const char* kLegacyName = "om_store.bin";

    explicit StoreQueue(uint32_t ttl_ms = (uint32_t)kStoreTtlMs) : ttl_ms_(ttl_ms) {}

    void clear();
    // Retains the frame when it is storable, addressed to a unicast node other than `me`, and
    // not already queued. When full, the oldest envelope is evicted first (PROTOCOL.md §10).
    bool retain(const Frame& frame, const NodeId& me, uint32_t msg_ref, uint64_t now_ms);
    void prune(uint64_t now_ms);
    bool contains(const NodeId& dst, uint32_t msg_ref) const;
    size_t idsFor(const NodeId& dst, uint32_t* ids, size_t max_ids) const;
    // Removes and returns the retained envelope for (dst, msg_ref); false when absent.
    bool take(const NodeId& dst, uint32_t msg_ref, StoredEnvelope& out);
    size_t size() const { return count_; }
    size_t capacity() const { return kCapacity; }
    bool dirty() const { return dirty_; }
    void clearDirty() { dirty_ = false; }

    // Legacy fixed-size serialisation for the board flash backend (big-endian fields, CRC32 per
    // record, magic "OMSQ" at the front). Kept for reading old blobs and for API compatibility.
    size_t serialize(uint8_t* out, size_t capacity) const;
    bool deserialize(const uint8_t* data, size_t len, uint64_t now_ms);

    // Atomic record-slot format (ADR-0017 §2 "Firmware", item 3). Each used envelope is written
    // as record header || payload, followed by a commit trailer at the end of the slot. The
    // trailer is the commit point; a slot without a valid trailer is Partial at best and a
    // reader ignores any incomplete/corrupt record tail. `serializeSlot` returns the bytes
    // written (records + trailer) or 0 when the buffer is too small.
    size_t serializeSlot(uint8_t* out, size_t capacity, uint32_t epoch) const;
    enum class SlotState : uint8_t { Invalid = 0, Partial = 1, Complete = 2 };
    // Parses a slot into this queue. For Partial slots the complete record prefix is retained
    // and dirty_ is set so the next save republishes a full snapshot.
    SlotState deserializeSlot(const uint8_t* data, size_t len, uint64_t now_ms);
    // Read-only probe: returns Complete / Partial / Invalid and the slot's epoch / record count.
    static SlotState inspectSlot(const uint8_t* data, size_t len, uint32_t& epoch,
                                 uint32_t& record_count);
    // Read-back verification after a save: the slot must decode completely and match the epoch
    // and record count we intended to commit.
    static bool validateSlot(const uint8_t* data, size_t len, uint32_t epoch,
                             uint32_t record_count);
    static bool slotNameValid(uint8_t index) { return index < kSlotCount; }

private:
    static bool expired(const StoredEnvelope& e, uint32_t now32) {
        return (int32_t)(now32 - e.expires_at_ms) >= 0;
    }
    StoredEnvelope entries_[kCapacity]{};
    size_t count_ = 0;
    uint32_t ttl_ms_ = 0;
    bool dirty_ = false;
};

uint32_t crc32(const uint8_t* data, size_t len);

}  // namespace om

#endif  // OPENMESH_OM_STORE_H
