// SPDX-License-Identifier: AGPL-3.0-or-later
#include "openmesh/om_store.h"

#include <cstring>

namespace om {

namespace {

constexpr uint8_t kMagic[4] = {'O', 'M', 'S', 'Q'};
constexpr uint8_t kSlotRecordMagic[4] = {'O', 'M', 'R', '1'};
constexpr uint8_t kSlotTrailerMagic[4] = {'O', 'M', 'C', '1'};

size_t encodeEnvelopePayload(const StoredEnvelope& e, uint8_t* out, size_t capacity) {
    if (capacity < StoreQueue::kEnvelopePayloadSize) return 0;
    size_t off = 0;
    out[off++] = e.used ? 1 : 0;
    std::memcpy(out + off, e.dst.b, 8);
    off += 8;
    std::memcpy(out + off, e.src.b, 8);
    off += 8;
    writeU32Be(out + off, e.msg_ref);
    off += 4;
    writeU32Be(out + off, e.seq);
    off += 4;
    writeU32Be(out + off, e.stored_at_ms);
    off += 4;
    writeU32Be(out + off, e.expires_at_ms);
    off += 4;
    out[off++] = e.frame_len;
    std::memcpy(out + off, e.frame, kMtu);
    off += kMtu;
    return off;
}

bool decodeEnvelopePayload(const uint8_t* in, size_t len, StoredEnvelope& e, bool& used) {
    if (len != StoreQueue::kEnvelopePayloadSize) return false;
    e = StoredEnvelope{};
    used = in[0] != 0;
    size_t p = 1;
    std::memcpy(e.dst.b, in + p, 8);
    p += 8;
    std::memcpy(e.src.b, in + p, 8);
    p += 8;
    e.msg_ref = readU32Be(in + p);
    p += 4;
    e.seq = readU32Be(in + p);
    p += 4;
    e.stored_at_ms = readU32Be(in + p);
    p += 4;
    e.expires_at_ms = readU32Be(in + p);
    p += 4;
    e.frame_len = in[p++];
    std::memcpy(e.frame, in + p, kMtu);
    p += kMtu;
    e.used = used;
    if (used && (e.frame_len < kHeaderLen || e.frame_len > kMtu)) return false;
    return p == len;
}

// Parses a complete record prefix, stopping at the first incomplete or corrupt record. Returns
// the number of complete records found and fills `queue` when non-null.
size_t parseRecordPrefix(const uint8_t* data, size_t len, uint32_t& epoch, bool& have_epoch) {
    size_t off = 0;
    size_t count = 0;
    while (off + StoreQueue::kSlotRecordHeaderSize <= len) {
        const uint8_t* rec = data + off;
        if (std::memcmp(rec, kSlotRecordMagic, sizeof(kSlotRecordMagic)) != 0) break;
        const uint32_t rec_epoch = readU32Be(rec + 4);
        const uint32_t payload_len = readU32Be(rec + 8);
        const uint32_t expected_crc = readU32Be(rec + 12);
        if (payload_len != StoreQueue::kEnvelopePayloadSize) break;
        if (off + StoreQueue::kSlotRecordHeaderSize + payload_len > len) break;
        const uint8_t* payload = rec + StoreQueue::kSlotRecordHeaderSize;
        if (crc32(payload, payload_len) != expected_crc) break;
        StoredEnvelope e;
        bool used = false;
        if (!decodeEnvelopePayload(payload, payload_len, e, used)) break;
        if (!have_epoch) {
            epoch = rec_epoch;
            have_epoch = true;
        }
        if (rec_epoch != epoch) break;
        (void)e;
        (void)used;
        ++count;
        off += StoreQueue::kSlotRecordHeaderSize + payload_len;
    }
    return count;
}

size_t recordBytes(const StoredEnvelope& e, uint32_t now_ignored, uint8_t* out, size_t capacity) {
    (void)now_ignored;
    if (capacity < StoreQueue::kRecordSize) return 0;
    size_t off = 0;
    out[off++] = e.used ? 1 : 0;
    std::memcpy(out + off, e.dst.b, 8);
    off += 8;
    std::memcpy(out + off, e.src.b, 8);
    off += 8;
    writeU32Be(out + off, e.msg_ref);
    off += 4;
    writeU32Be(out + off, e.seq);
    off += 4;
    writeU32Be(out + off, e.stored_at_ms);
    off += 4;
    writeU32Be(out + off, e.expires_at_ms);
    off += 4;
    out[off++] = e.frame_len;
    std::memcpy(out + off, e.frame, kMtu);
    off += kMtu;
    const uint32_t crc = crc32(out, off);
    writeU32Be(out + off, crc);
    off += 4;
    return off;
}

}  // namespace

uint32_t crc32(const uint8_t* data, size_t len) {
    uint32_t crc = 0xFFFFFFFFu;
    for (size_t i = 0; i < len; ++i) {
        crc ^= data[i];
        for (int bit = 0; bit < 8; ++bit) {
            const uint32_t mask = (uint32_t)(-(int32_t)(crc & 1u));
            crc = (crc >> 1) ^ (0xEDB88320u & mask);
        }
    }
    return ~crc;
}

void StoreQueue::clear() {
    for (size_t i = 0; i < kCapacity; ++i) entries_[i].used = false;
    count_ = 0;
    dirty_ = true;
}

bool StoreQueue::contains(const NodeId& dst, uint32_t msg_ref) const {
    for (size_t i = 0; i < kCapacity; ++i) {
        if (entries_[i].used && entries_[i].dst == dst && entries_[i].msg_ref == msg_ref)
            return true;
    }
    return false;
}

bool StoreQueue::retain(const Frame& frame, const NodeId& me, uint32_t msg_ref,
                        uint64_t now_ms) {
    if (!isStorable(frame.type)) return false;
    if (!isUnicastAddress(frame.dst)) return false;  // never store channel traffic
    if (frame.dst == me) return false;
    const uint32_t now32 = (uint32_t)(now_ms & 0xFFFFFFFFu);
    prune(now_ms);
    if (contains(frame.dst, msg_ref)) return false;
    size_t slot = kCapacity;
    for (size_t i = 0; i < kCapacity; ++i) {
        if (!entries_[i].used) {
            slot = i;
            break;
        }
    }
    if (slot == kCapacity) {
        // Full: evict the entry that expires first (oldest by store time).
        size_t oldest = 0;
        for (size_t i = 1; i < kCapacity; ++i) {
            if ((int32_t)(entries_[i].stored_at_ms - entries_[oldest].stored_at_ms) < 0)
                oldest = i;
        }
        slot = oldest;
        --count_;
    }
    StoredEnvelope& e = entries_[slot];
    e = StoredEnvelope{};
    e.used = true;
    e.dst = frame.dst;
    e.src = frame.src;
    e.msg_ref = msg_ref;
    e.seq = frame.seq;
    e.stored_at_ms = now32;
    e.expires_at_ms = now32 + ttl_ms_;
    const size_t frame_len = frame.encode(e.frame, sizeof(e.frame));
    if (frame_len == 0) return false;
    e.frame_len = (uint8_t)frame_len;
    ++count_;
    dirty_ = true;
    return true;
}

void StoreQueue::prune(uint64_t now_ms) {
    const uint32_t now32 = (uint32_t)(now_ms & 0xFFFFFFFFu);
    for (size_t i = 0; i < kCapacity; ++i) {
        if (entries_[i].used && expired(entries_[i], now32)) {
            entries_[i].used = false;
            if (count_ > 0) --count_;
            dirty_ = true;
        }
    }
}

size_t StoreQueue::idsFor(const NodeId& dst, uint32_t* ids, size_t max_ids) const {
    size_t n = 0;
    for (size_t i = 0; i < kCapacity && n < max_ids; ++i) {
        if (entries_[i].used && entries_[i].dst == dst) ids[n++] = entries_[i].msg_ref;
    }
    return n;
}

bool StoreQueue::take(const NodeId& dst, uint32_t msg_ref, StoredEnvelope& out) {
    for (size_t i = 0; i < kCapacity; ++i) {
        if (entries_[i].used && entries_[i].dst == dst && entries_[i].msg_ref == msg_ref) {
            out = entries_[i];
            entries_[i].used = false;
            if (count_ > 0) --count_;
            dirty_ = true;
            return true;
        }
    }
    return false;
}

size_t StoreQueue::serialize(uint8_t* out, size_t capacity) const {
    if (capacity < kSerializedSize) return 0;
    std::memcpy(out, kMagic, sizeof(kMagic));
    size_t off = sizeof(kMagic);
    for (size_t i = 0; i < kCapacity; ++i) {
        const size_t n = recordBytes(entries_[i], 0, out + off, capacity - off);
        if (n == 0) return 0;
        off += n;
    }
    return off;
}

bool StoreQueue::deserialize(const uint8_t* data, size_t len, uint64_t now_ms) {
    if (len < kSerializedSize) return false;
    if (std::memcmp(data, kMagic, sizeof(kMagic)) != 0) return false;
    count_ = 0;
    size_t off = sizeof(kMagic);
    for (size_t i = 0; i < kCapacity; ++i) {
        if (off + kRecordSize > len) return false;
        const uint8_t* rec = data + off;
        const uint32_t expected_crc = readU32Be(rec + kRecordSize - 4);
        const uint32_t actual_crc = crc32(rec, kRecordSize - 4);
        if (expected_crc != actual_crc) {
            entries_[i].used = false;
            off += kRecordSize;
            continue;
        }
        StoredEnvelope& e = entries_[i];
        e = StoredEnvelope{};
        e.used = rec[0] != 0;
        size_t p = 1;
        std::memcpy(e.dst.b, rec + p, 8);
        p += 8;
        std::memcpy(e.src.b, rec + p, 8);
        p += 8;
        e.msg_ref = readU32Be(rec + p);
        p += 4;
        e.seq = readU32Be(rec + p);
        p += 4;
        e.stored_at_ms = readU32Be(rec + p);
        p += 4;
        e.expires_at_ms = readU32Be(rec + p);
        p += 4;
        e.frame_len = rec[p++];
        std::memcpy(e.frame, rec + p, kMtu);
        p += kMtu;
        if (e.used) {
            if (e.frame_len < kHeaderLen || e.frame_len > kMtu) e.used = false;
            else ++count_;
        }
        off += kRecordSize;
    }
    dirty_ = false;
    prune(now_ms);
    return true;
}

// --- Atomic record slots (ADR-0017) ---------------------------------------------------------
size_t StoreQueue::serializeSlot(uint8_t* out, size_t capacity, uint32_t epoch) const {
    if (out == nullptr || epoch == 0) return 0;
    size_t off = 0;
    uint32_t count = 0;
    for (size_t i = 0; i < kCapacity; ++i) {
        const StoredEnvelope& e = entries_[i];
        if (!e.used) continue;
        const size_t need = kSlotRecordHeaderSize + kEnvelopePayloadSize;
        if (capacity - off < need) return 0;
        const size_t rec_off = off;
        const size_t payload_off = rec_off + kSlotRecordHeaderSize;
        const size_t payload_len = encodeEnvelopePayload(e, out + payload_off, capacity - payload_off);
        if (payload_len != kEnvelopePayloadSize) return 0;
        std::memcpy(out + rec_off, kSlotRecordMagic, sizeof(kSlotRecordMagic));
        writeU32Be(out + rec_off + 4, epoch);
        writeU32Be(out + rec_off + 8, (uint32_t)payload_len);
        writeU32Be(out + rec_off + 12, crc32(out + payload_off, payload_len));
        off = payload_off + payload_len;
        ++count;
    }
    if (capacity - off < kSlotTrailerSize) return 0;
    const uint32_t records_len = (uint32_t)off;
    std::memcpy(out + off, kSlotTrailerMagic, sizeof(kSlotTrailerMagic));
    writeU32Be(out + off + 4, epoch);
    writeU32Be(out + off + 8, records_len);
    writeU32Be(out + off + 12, count);
    writeU32Be(out + off + 16, crc32(out, records_len));
    off += kSlotTrailerSize;
    return off;
}

StoreQueue::SlotState StoreQueue::inspectSlot(const uint8_t* data, size_t len, uint32_t& epoch,
                                              uint32_t& record_count) {
    epoch = 0;
    record_count = 0;
    if (data == nullptr || len < kSlotTrailerSize) return SlotState::Invalid;
    const uint8_t* trailer = data + len - kSlotTrailerSize;
    const bool trailer_magic =
        std::memcmp(trailer, kSlotTrailerMagic, sizeof(kSlotTrailerMagic)) == 0;
    uint32_t trailer_epoch = 0;
    uint32_t records_len = 0;
    uint32_t trailer_count = 0;
    uint32_t trailer_crc = 0;
    if (trailer_magic) {
        trailer_epoch = readU32Be(trailer + 4);
        records_len = readU32Be(trailer + 8);
        trailer_count = readU32Be(trailer + 12);
        trailer_crc = readU32Be(trailer + 16);
    }

    uint32_t prefix_epoch = 0;
    bool have_prefix_epoch = false;
    const size_t parsed = parseRecordPrefix(data, len, prefix_epoch, have_prefix_epoch);

    if (trailer_magic && trailer_epoch != 0 && records_len == len - kSlotTrailerSize &&
        trailer_count <= kCapacity && crc32(data, records_len) == trailer_crc &&
        parsed == trailer_count &&
        (parsed == 0 || (have_prefix_epoch && prefix_epoch == trailer_epoch))) {
        epoch = trailer_epoch;
        record_count = trailer_count;
        return SlotState::Complete;
    }
    // No valid commit trailer: retain the complete records before the corrupt/incomplete tail.
    if (parsed > 0 && have_prefix_epoch && prefix_epoch != 0) {
        epoch = prefix_epoch;
        record_count = (uint32_t)parsed;
        return SlotState::Partial;
    }
    return SlotState::Invalid;
}

StoreQueue::SlotState StoreQueue::deserializeSlot(const uint8_t* data, size_t len,
                                                  uint64_t now_ms) {
    for (size_t i = 0; i < kCapacity; ++i) entries_[i].used = false;
    count_ = 0;
    dirty_ = true;
    uint32_t slot_epoch = 0;
    uint32_t record_count = 0;
    const SlotState state = inspectSlot(data, len, slot_epoch, record_count);
    if (state == SlotState::Invalid) return state;

    const size_t limit = state == SlotState::Complete ? len - kSlotTrailerSize : len;
    size_t off = 0;
    while (off + kSlotRecordHeaderSize <= limit) {
        const uint8_t* rec = data + off;
        if (std::memcmp(rec, kSlotRecordMagic, sizeof(kSlotRecordMagic)) != 0) break;
        const uint32_t rec_epoch = readU32Be(rec + 4);
        const uint32_t payload_len = readU32Be(rec + 8);
        const uint32_t expected_crc = readU32Be(rec + 12);
        if (rec_epoch != slot_epoch) break;
        if (payload_len != kEnvelopePayloadSize) break;
        if (off + kSlotRecordHeaderSize + payload_len > limit) break;
        const uint8_t* payload = rec + kSlotRecordHeaderSize;
        if (crc32(payload, payload_len) != expected_crc) break;
        StoredEnvelope e;
        bool used = false;
        if (!decodeEnvelopePayload(payload, payload_len, e, used)) break;
        if (used) {
            if (count_ >= kCapacity) break;
            entries_[count_++] = e;
        }
        off += kSlotRecordHeaderSize + payload_len;
    }
    // A partial slot is usable but must be republished in full on the next save. Set this before
    // prune so expiring records can also leave the queue dirty.
    dirty_ = state != SlotState::Complete;
    prune(now_ms);
    return state;
}

bool StoreQueue::validateSlot(const uint8_t* data, size_t len, uint32_t epoch,
                              uint32_t record_count) {
    uint32_t slot_epoch = 0;
    uint32_t slot_count = 0;
    return inspectSlot(data, len, slot_epoch, slot_count) == SlotState::Complete &&
           slot_epoch == epoch && slot_count == record_count;
}


}  // namespace om
