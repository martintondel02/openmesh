// SPDX-License-Identifier: AGPL-3.0-or-later
#include "openmesh/om_pages.h"

#include <cstdio>
#include <cstring>

#include "openmesh/om_cbor.h"
#include "openmesh/om_sha256.h"

namespace om {

namespace {

constexpr char kIndexFile[] = "om_pgidx.bin";
constexpr char kIndexTmpFile[] = "om_pgidx.tmp";
constexpr uint32_t kIndexMagic = 0x4F4D5049u;  // "OMPI" big-endian
constexpr uint8_t kIndexVersion = 1;
constexpr size_t kIndexHeaderLen = 7;  // magic(4) + version(1) + count(2)
constexpr size_t kIndexEntryLen = 85;
constexpr size_t kBlobNameCapacity = 64;

bool hexNibble(char c) {
    if (c >= '0' && c <= '9') return true;
    if (c >= 'a' && c <= 'f') return true;
    if (c >= 'A' && c <= 'F') return true;  // pages.md §7.1 normalizes uppercase input
    return false;
}

int hexValue(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

bool parseHex32(const char* text, uint8_t out[32]) {
    if (text == nullptr) return false;
    for (size_t i = 0; i < 64; ++i) {
        if (!hexNibble(text[i])) return false;
    }
    for (size_t i = 0; i < 32; ++i) {
        out[i] = (uint8_t)((hexValue(text[i * 2]) << 4) | hexValue(text[i * 2 + 1]));
    }
    return true;
}

void writeHex32(const uint8_t in[32], char* out) {
    static const char digits[] = "0123456789abcdef";
    for (size_t i = 0; i < 32; ++i) {
        out[i * 2] = digits[in[i] >> 4];
        out[i * 2 + 1] = digits[in[i] & 0x0F];
    }
    out[64] = '\0';
}

bool elapsedAtLeast(uint32_t now32, uint32_t then32, uint32_t span) {
    return (uint32_t)(now32 - then32) >= span;
}

}  // namespace

// --- Ids and requests ------------------------------------------------------------------------
bool PageBlockId::fromHex(const char* text, PageBlockId& out) {
    return text != nullptr && std::strlen(text) == 64 && parseHex32(text, out.b);
}

void PageBlockId::toHex(char* out) const { writeHex32(b, out); }

bool PageBlockId::operator==(const PageBlockId& other) const {
    return std::memcmp(b, other.b, sizeof(b)) == 0;
}

bool PageSiteKey::fromHex(const char* text, PageSiteKey& out) {
    return text != nullptr && std::strlen(text) == 64 && parseHex32(text, out.b);
}

bool PageSiteKey::operator==(const PageSiteKey& other) const {
    return std::memcmp(b, other.b, sizeof(b)) == 0;
}

PageRequest PageRequest::parse(const char* text) {
    PageRequest request;
    if (text == nullptr) return request;
    const char prefix[] = "OM/page/1";
    const size_t prefix_len = sizeof(prefix) - 1;
    if (std::strncmp(text, prefix, prefix_len) != 0) return request;
    const char* p = text + prefix_len;
    if (*p != ' ' && *p != '\t') return request;
    while (*p == ' ' || *p == '\t') ++p;
    const char* verb = p;
    while (*p != ' ' && *p != '\t' && *p != '\0') ++p;
    const size_t verb_len = (size_t)(p - verb);
    if (*p == '\0') return request;
    while (*p == ' ' || *p == '\t') ++p;
    const char* arg = p;
    while (*p != ' ' && *p != '\t' && *p != '\0') ++p;
    const size_t arg_len = (size_t)(p - arg);
    while (*p == ' ' || *p == '\t') ++p;
    if (*p != '\0') return request;  // trailing garbage: not a request
    if (verb_len == 4 && std::strncmp(verb, "root", 4) == 0) {
        if (arg_len != 64) return request;
        char hex[65];
        std::memcpy(hex, arg, 64);
        hex[64] = '\0';
        if (!PageSiteKey::fromHex(hex, request.site)) return request;
        request.kind = Kind::Root;
        return request;
    }
    if (verb_len == 5 && std::strncmp(verb, "block", 5) == 0) {
        if (arg_len != 64) return request;
        char hex[65];
        std::memcpy(hex, arg, 64);
        hex[64] = '\0';
        if (!PageBlockId::fromHex(hex, request.block)) return request;
        request.kind = Kind::Block;
        return request;
    }
    return request;
}

// --- Manifest envelope verification ---------------------------------------------------------
bool verifyPageManifest(const Identity& identity, const uint8_t* envelope, size_t len,
                        PageManifestInfo& out) {
    if (envelope == nullptr || len == 0) return false;
    CborReader outer(envelope, len);
    size_t pairs = 0;
    if (!outer.mapHeader(pairs)) return false;
    const uint8_t* body = nullptr;
    size_t body_len = 0;
    const uint8_t* signature = nullptr;
    size_t signature_len = 0;
    for (size_t i = 0; i < pairs; ++i) {
        const uint8_t* key = nullptr;
        size_t key_len = 0;
        if (!outer.readKeySpan(key, key_len)) return false;
        if (key_len == 4 && std::memcmp(key, "body", 4) == 0) {
            if (!outer.readBytes(body, body_len)) return false;
        } else if (key_len == 3 && std::memcmp(key, "sig", 3) == 0) {
            if (!outer.readBytes(signature, signature_len)) return false;
        } else if (!outer.skipValue()) {
            return false;
        }
    }
    if (body == nullptr || body_len == 0 || body_len > kPageSlotBytes) return false;
    if (signature == nullptr || signature_len != kSignatureLen) return false;

    CborReader inner(body, body_len);
    size_t body_pairs = 0;
    if (!inner.mapHeader(body_pairs)) return false;
    uint64_t version = 0;
    bool have_version = false;
    bool have_site = false;
    for (size_t i = 0; i < body_pairs; ++i) {
        const uint8_t* key = nullptr;
        size_t key_len = 0;
        if (!inner.readKeySpan(key, key_len)) return false;
        if (key_len == 1 && key[0] == 'v') {
            if (!inner.readUint(version)) return false;
            have_version = true;
        } else if (key_len == 4 && std::memcmp(key, "site", 4) == 0) {
            const uint8_t* site = nullptr;
            size_t site_len = 0;
            if (!inner.readBytes(site, site_len) || site_len != 32) return false;
            std::memcpy(out.site.b, site, 32);
            have_site = true;
        } else if (!inner.skipValue()) {
            return false;
        }
    }
    if (!have_site || !have_version || version != 1) return false;
    out.version = version;

    static const char kDomain[] = "openmesh/v1/page-manifest";
    uint8_t digest[32];
    om_sha256(body, body_len, digest);
    uint8_t payload[sizeof(kDomain) - 1 + 32];
    std::memcpy(payload, kDomain, sizeof(kDomain) - 1);
    std::memcpy(payload + sizeof(kDomain) - 1, digest, 32);
    PublicIdentity signer;
    std::memcpy(signer.sign_pk, out.site.b, 32);
    return identity.verifyPeer(signer, payload, sizeof(payload), signature);
}

// --- Cache ----------------------------------------------------------------------------------
void PageCache::blobName(const PageBlockId& id, char* out, size_t capacity, const char* suffix) {
    char hex[65];
    id.toHex(hex);
    // 32 hex characters are enough to address a slot uniquely among <= 32 slots; the full id is
    // re-checked after every load, so a truncated name can never serve different bytes.
    std::snprintf(out, capacity, "om_pg_%.32s%s", hex, suffix);
}

void PageCache::begin(StorageBackend* storage) {
    storage_ = storage;
    for (auto& requester : requesters_) requester = Requester{};
    stats_ = PageCacheStats{};
    active_slots_ = 0;
    enabled_ = false;
    dirty_ = false;
    ttl_ms_ = 0;
    stamp_ = 0;
    for (size_t i = 0; i < slotCount(); ++i) *slotAt(i) = Slot{};
    if (storage_ != nullptr) load(0);
}

void PageCache::configure(bool enabled, uint32_t max_bytes, uint32_t ttl_ms, uint64_t now_ms) {
    uint32_t slots = 0;
    if (kPageCacheCompiledIn && max_bytes > 0) {
        if (max_bytes > (uint32_t)OM_PAGE_CACHE_BYTES) max_bytes = (uint32_t)OM_PAGE_CACHE_BYTES;
        if (max_bytes < (uint32_t)kPageSlotBytes) max_bytes = (uint32_t)kPageSlotBytes;
        slots = max_bytes / (uint32_t)kPageSlotBytes;
        if (slots > (uint32_t)kPageSlots) slots = (uint32_t)kPageSlots;
    }
    active_slots_ = slots;
    enabled_ = enabled && slots > 0;
    ttl_ms_ = ttl_ms;
    // A lowered quota takes effect immediately; evict LRU entries until the quota fits.
    if (active_slots_ > 0) {
        size_t used = 0;
        for (size_t i = 0; i < slotCount(); ++i) used += slotAt(i)->used ? 1u : 0u;
        while (used > active_slots_ && enabled_) {
            Slot* oldest = nullptr;
            for (size_t i = 0; i < slotCount(); ++i) {
                Slot& slot = *slotAt(i);
                if (!slot.used) continue;
                if (oldest == nullptr || slot.stamp < oldest->stamp) oldest = &slot;
            }
            if (oldest == nullptr) break;
            evict(*oldest);
            --used;
        }
    }
    stats_.entries = (uint32_t)entries();
    stats_.bytes = usedBytes();
    (void)now_ms;
}

uint32_t PageCache::usedBytes() const {
    uint32_t total = 0;
    for (size_t i = 0; i < slotCount(); ++i) {
        const Slot& slot = *slotAt(i);
        if (slot.used) total += slot.len;
    }
    return total;
}

size_t PageCache::entries() const {
    size_t count = 0;
    for (size_t i = 0; i < slotCount(); ++i) count += slotAt(i)->used ? 1u : 0u;
    return count;
}

PageCache::Slot* PageCache::slotAt(size_t index) {
#if OM_PAGE_CACHE_STORAGE
    return &slots_[index];
#else
    (void)index;
    return nullptr;
#endif
}

const PageCache::Slot* PageCache::slotAt(size_t index) const {
#if OM_PAGE_CACHE_STORAGE
    return &slots_[index];
#else
    (void)index;
    return nullptr;
#endif
}

PageCache::Slot* PageCache::findBlock(const PageBlockId& id) {
    for (size_t i = 0; i < slotCount(); ++i) {
        Slot& slot = *slotAt(i);
        if (slot.used && slot.kind == PageKind::Block && slot.id == id) return &slot;
    }
    return nullptr;
}

PageCache::Slot* PageCache::findManifest(const PageSiteKey& site) {
    for (size_t i = 0; i < slotCount(); ++i) {
        Slot& slot = *slotAt(i);
        if (slot.used && slot.kind == PageKind::Manifest && slot.site == site) return &slot;
    }
    return nullptr;
}

void PageCache::evict(Slot& slot) {
    if (slot.used) {
        removeBlockBlob(slot.id);
        dirty_ = true;
        ++stats_.evictions;
    }
    slot = Slot{};
}

PageCache::Slot* PageCache::allocate(uint64_t now_ms) {
    if (active_slots_ == 0) return nullptr;
    size_t used = 0;
    Slot* free_slot = nullptr;
    Slot* oldest = nullptr;
    for (size_t i = 0; i < slotCount(); ++i) {
        Slot& slot = *slotAt(i);
        if (slot.used) {
            ++used;
            if (oldest == nullptr || slot.stamp < oldest->stamp) oldest = &slot;
        } else if (free_slot == nullptr) {
            free_slot = &slot;
        }
    }
    if (used >= active_slots_) {
        if (oldest == nullptr) return nullptr;
        evict(*oldest);
        return oldest;
    }
    (void)now_ms;
    return free_slot;
}

bool PageCache::putBlock(const PageBlockId& id, const uint8_t* data, size_t len,
                         bool public_content, uint64_t now_ms) {
    if (!enabled_ || !public_content || data == nullptr || len == 0 || len > kPageSlotBytes) {
        return false;
    }
    uint8_t digest[32];
    om_sha256(data, len, digest);
    if (std::memcmp(digest, id.b, 32) != 0) return false;  // never store unverified bytes
    if (Slot* existing = findBlock(id)) {
        if (existing->len == len && std::memcmp(existing->data, data, len) == 0) {
            existing->stamp = ++stamp_;
            existing->last_used_ms = (uint32_t)now_ms;
            ++stats_.duplicates;
            return true;
        }
        return false;  // same id, different bytes: never overwrite a verified block
    }
    Slot* slot = allocate(now_ms);
    if (slot == nullptr) return false;
    slot->used = true;
    slot->public_content = true;
    slot->kind = PageKind::Block;
    slot->mime = PageMime::PageCbor;
    slot->id = id;
    slot->site = PageSiteKey{};
    slot->len = (uint16_t)len;
    slot->stamp = ++stamp_;
    slot->last_used_ms = (uint32_t)now_ms;
    slot->persisted = false;
    std::memcpy(slot->data, data, len);
    dirty_ = true;
    ++stats_.puts;
    stats_.entries = (uint32_t)entries();
    stats_.bytes = usedBytes();
    return true;
}

bool PageCache::putManifest(const PageSiteKey& site, const uint8_t* data, size_t len,
                            bool public_content, uint64_t version, uint64_t now_ms) {
    if (!enabled_ || !public_content || data == nullptr || len == 0 || len > kPageSlotBytes) {
        return false;
    }
    PageBlockId id;
    om_sha256(data, len, id.b);
    if (Slot* existing = findManifest(site)) {
        if (existing->len == len && std::memcmp(existing->data, data, len) == 0) {
            existing->id = id;
            existing->manifest_version = version;
            existing->stamp = ++stamp_;
            existing->last_used_ms = (uint32_t)now_ms;
            ++stats_.duplicates;
            return true;
        }
        // Monotonic versions only: a replayed older manifest (or an equivocating same-version
        // manifest with different bytes) must not replace a newer verified one.
        if (version <= existing->manifest_version) return false;
        // A newer signed manifest for the same site replaces the old one (the caller has already
        // verified the signature). This is still not a silent cache of private content: an
        // existing public entry is being updated.
        evict(*existing);
    }
    Slot* slot = allocate(now_ms);
    if (slot == nullptr) return false;
    slot->used = true;
    slot->public_content = true;
    slot->kind = PageKind::Manifest;
    slot->mime = PageMime::ManifestCbor;
    slot->id = id;
    slot->site = site;
    slot->manifest_version = version;
    slot->len = (uint16_t)len;
    slot->stamp = ++stamp_;
    slot->last_used_ms = (uint32_t)now_ms;
    slot->persisted = false;
    std::memcpy(slot->data, data, len);
    dirty_ = true;
    ++stats_.puts;
    stats_.entries = (uint32_t)entries();
    stats_.bytes = usedBytes();
    return true;
}

bool PageCache::getBlock(const PageBlockId& id, uint64_t now_ms, PageCacheReply& out) {
    out = PageCacheReply{};
    if (!enabled_) return false;
    Slot* slot = findBlock(id);
    if (slot == nullptr) {
        ++stats_.misses;
        return false;
    }
    slot->stamp = ++stamp_;
    slot->last_used_ms = (uint32_t)now_ms;
    out.hit = true;
    out.mime = slot->mime;
    out.data = slot->data;
    out.len = slot->len;
    ++stats_.hits;
    return true;
}

bool PageCache::getManifest(const PageSiteKey& site, uint64_t now_ms, PageCacheReply& out) {
    out = PageCacheReply{};
    if (!enabled_) return false;
    Slot* slot = findManifest(site);
    if (slot == nullptr) {
        ++stats_.misses;
        return false;
    }
    slot->stamp = ++stamp_;
    slot->last_used_ms = (uint32_t)now_ms;
    out.hit = true;
    out.mime = slot->mime;
    out.data = slot->data;
    out.len = slot->len;
    ++stats_.hits;
    return true;
}

bool PageCache::allowRequest(const NodeId& sender, uint64_t now_ms) {
    const uint32_t now32 = (uint32_t)now_ms;
    Requester* slot = nullptr;
    Requester* unused = nullptr;
    Requester* oldest = nullptr;
    for (auto& requester : requesters_) {
        if (requester.used && requester.sender == sender) {
            slot = &requester;
            break;
        }
        if (!requester.used) {
            if (unused == nullptr) unused = &requester;
        } else if (oldest == nullptr || requester.window_start_ms < oldest->window_start_ms) {
            oldest = &requester;
        }
    }
    if (slot == nullptr) {
        slot = unused != nullptr ? unused : oldest;
        if (slot == nullptr) return false;
        *slot = Requester{};
        slot->used = true;
        slot->sender = sender;
        slot->window_start_ms = now32;
    }
    // The window is inclusive of exactly 60 s, matching the bridge limiter: a request at t+60 s
    // still sees the requests from t..t+60 s. It resets only once the span is strictly greater.
    if ((uint32_t)(now32 - slot->window_start_ms) > kPageRequestWindowMs) {
        slot->window_start_ms = now32;
        slot->count = 0;
    }
    if (slot->count >= kPageRequestMaxPerWindow) return false;
    if (slot->count > 0 &&
        !elapsedAtLeast(now32, slot->last_request_ms, kPageRequestMinIntervalMs)) {
        return false;
    }
    ++slot->count;
    slot->last_request_ms = now32;
    return true;
}

bool PageCache::handleRequest(const char* text, const NodeId& sender, uint64_t now_ms,
                              PageCacheReply& out) {
    out = PageCacheReply{};
    if (!enabled_) return false;
    const PageRequest request = PageRequest::parse(text);
    if (request.kind == PageRequest::Kind::None) return false;
    if (!allowRequest(sender, now_ms)) {
        ++stats_.requests_rate_limited;
        return false;
    }
    bool hit = false;
    if (request.kind == PageRequest::Kind::Root) {
        hit = getManifest(request.site, now_ms, out);
    } else {
        hit = getBlock(request.block, now_ms, out);
    }
    if (hit) ++stats_.requests_served;
    return hit;
}

void PageCache::prune(uint64_t now_ms) {
    if (enabled_ && ttl_ms_ > 0) {
        for (size_t i = 0; i < slotCount(); ++i) {
            Slot& slot = *slotAt(i);
            if (!slot.used) continue;
            if (elapsedAtLeast((uint32_t)now_ms, slot.last_used_ms, ttl_ms_)) evict(slot);
        }
        stats_.entries = (uint32_t)entries();
        stats_.bytes = usedBytes();
    }
    for (auto& requester : requesters_) {
        if (requester.used && (uint32_t)((uint32_t)now_ms - requester.window_start_ms) >
                                   kPageRequestWindowMs) {
            requester = Requester{};
        }
    }
}

bool PageCache::removeBlockBlob(const PageBlockId& id) {
    if (storage_ == nullptr) return true;
    char name[kBlobNameCapacity];
    blobName(id, name, sizeof(name), ".bin");
    storage_->remove(name);
    return true;
}

bool PageCache::writeBlockBlob(const Slot& slot) {
    if (storage_ == nullptr) return true;
    char name[kBlobNameCapacity];
    blobName(slot.id, name, sizeof(name), ".bin");
    // Write once, then read back and compare: a block is content-addressed and is only added to
    // the index after this check, so an interrupted write can never be served (it is an
    // unreferenced orphan until the next filesystem-level reset). No second copy is written,
    // which keeps the page cache's write amplification to one write per new block.
    if (!storage_->save(name, slot.data, slot.len)) return false;
    size_t read_len = 0;
    if (!storage_->load(name, verify_scratch_, sizeof(verify_scratch_), read_len) ||
        read_len != slot.len || std::memcmp(verify_scratch_, slot.data, slot.len) != 0) {
        storage_->remove(name);
        return false;
    }
    return true;
}

bool PageCache::writeIndex() {
    if (storage_ == nullptr) return true;
    uint8_t* buf = index_scratch_;
    const size_t capacity = sizeof(index_scratch_);
    writeU32Be(buf, kIndexMagic);
    size_t off = 4;
    buf[off++] = kIndexVersion;
    uint16_t count = 0;
    for (size_t i = 0; i < slotCount(); ++i) {
        const Slot& slot = *slotAt(i);
        if (slot.used && slot.public_content) ++count;
    }
    writeU16Be(buf + off, count);
    off += 2;
    for (size_t i = 0; i < slotCount(); ++i) {
        const Slot& slot = *slotAt(i);
        if (!slot.used || !slot.public_content) continue;
        if (off + kIndexEntryLen > capacity) return false;
        buf[off++] = (uint8_t)slot.kind;
        buf[off++] = (uint8_t)slot.mime;
        buf[off++] = slot.public_content ? 1 : 0;
        std::memcpy(buf + off, slot.id.b, 32);
        off += 32;
        std::memcpy(buf + off, slot.site.b, 32);
        off += 32;
        writeU16Be(buf + off, slot.len);
        off += 2;
        writeU32Be(buf + off, slot.stamp);
        off += 4;
        writeU32Be(buf + off, slot.last_used_ms);
        off += 4;
        writeU64Be(buf + off, slot.manifest_version);
        off += 8;
    }
    writeU32Be(buf + off, crc32(buf, off));
    off += 4;
    if (!storage_->save(kIndexTmpFile, buf, off)) return false;
    size_t check_len = 0;
    if (!storage_->load(kIndexTmpFile, verify_scratch_, sizeof(verify_scratch_), check_len) ||
        check_len != off) {
        storage_->remove(kIndexTmpFile);
        return false;
    }
    if (check_len < 4 || readU32Be(verify_scratch_ + check_len - 4) != crc32(buf, off - 4) ||
        std::memcmp(verify_scratch_, buf, off) != 0) {
        storage_->remove(kIndexTmpFile);
        return false;
    }
    if (!storage_->save(kIndexFile, buf, off)) {
        storage_->remove(kIndexTmpFile);
        return false;
    }
    storage_->remove(kIndexTmpFile);
    return true;
}

bool PageCache::save() {
    if (!kPageCacheCompiledIn || storage_ == nullptr || !dirty_) return false;
    bool ok = true;
    for (size_t i = 0; i < slotCount(); ++i) {
        Slot& slot = *slotAt(i);
        if (!slot.used || slot.persisted) continue;
        if (writeBlockBlob(slot)) slot.persisted = true;
        else ok = false;
    }
    if (!writeIndex()) ok = false;
    if (ok) dirty_ = false;
    return ok;
}

bool PageCache::load(uint64_t now_ms) {
    if (!kPageCacheCompiledIn || storage_ == nullptr) return false;
    uint8_t* buf = index_scratch_;
    size_t len = 0;
    if (!storage_->load(kIndexFile, buf, sizeof(index_scratch_), len)) {
        // Recover a committed-but-unrenamed index (single-file temp hand-over).
        if (!storage_->load(kIndexTmpFile, buf, sizeof(index_scratch_), len)) return false;
        if (!storage_->save(kIndexFile, buf, len)) return false;
        storage_->remove(kIndexTmpFile);
    }
    if (len < kIndexHeaderLen + 4) return false;
    if (readU32Be(buf) != kIndexMagic || buf[4] != kIndexVersion) return false;
    const uint32_t expected = readU32Be(buf + len - 4);
    if (crc32(buf, len - 4) != expected) return false;
    const size_t count = readU16Be(buf + 5);
    size_t off = kIndexHeaderLen;
    size_t slot_index = 0;
    uint32_t max_stamp = 0;
    for (size_t i = 0; i < count; ++i) {
        if (off + kIndexEntryLen > len - 4 || slot_index >= slotCount()) break;
        const PageKind kind = (PageKind)buf[off++];
        const PageMime mime = (PageMime)buf[off++];
        const bool is_public = buf[off++] != 0;
        PageBlockId id;
        std::memcpy(id.b, buf + off, 32);
        off += 32;
        PageSiteKey site;
        std::memcpy(site.b, buf + off, 32);
        off += 32;
        const uint16_t payload_len = readU16Be(buf + off);
        off += 2;
        const uint32_t stamp = readU32Be(buf + off);
        off += 4;
        const uint32_t last_used = readU32Be(buf + off);
        off += 4;
        (void)last_used;  // persisted for diagnostics; TTL restarts at boot, see header
        const uint64_t manifest_version = readU64Be(buf + off);
        off += 8;
        if (!is_public || payload_len == 0 || payload_len > kPageSlotBytes) continue;
        if (kind != PageKind::Block && kind != PageKind::Manifest) continue;
        if (mime != PageMime::PageCbor && mime != PageMime::ManifestCbor) continue;
        char name[kBlobNameCapacity];
        blobName(id, name, sizeof(name), ".bin");
        size_t read_len = 0;
        Slot& target = *slotAt(slot_index);
        if (!storage_->load(name, target.data, kPageSlotBytes, read_len)) continue;
        if (read_len != payload_len) continue;
        uint8_t digest[32];
        om_sha256(target.data, read_len, digest);
        if (std::memcmp(digest, id.b, 32) != 0) continue;
        Slot& slot = target;
        slot.used = true;
        slot.public_content = true;
        slot.kind = kind;
        slot.mime = mime;
        slot.id = id;
        slot.site = site;
        slot.manifest_version = manifest_version;
        slot.len = payload_len;
        slot.stamp = stamp;
        slot.last_used_ms = (uint32_t)now_ms;  // TTL starts fresh after a reboot
        slot.persisted = true;
        if (stamp > max_stamp) max_stamp = stamp;
        ++slot_index;
    }
    stamp_ = max_stamp;
    stats_.entries = (uint32_t)slot_index;
    stats_.bytes = usedBytes();
    return slot_index > 0;
}

bool PageCache::clear() {
    for (size_t i = 0; i < slotCount(); ++i) {
        Slot& slot = *slotAt(i);
        if (slot.used) removeBlockBlob(slot.id);
        slot = Slot{};
    }
    if (storage_ != nullptr) {
        storage_->remove(kIndexFile);
        storage_->remove(kIndexTmpFile);
    }
    for (auto& requester : requesters_) requester = Requester{};
    dirty_ = false;
    stamp_ = 0;
    stats_ = PageCacheStats{};
    return true;
}

}  // namespace om
