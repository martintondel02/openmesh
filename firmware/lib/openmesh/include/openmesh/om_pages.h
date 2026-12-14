// SPDX-License-Identifier: AGPL-3.0-or-later
// Opt-in repeater / room-server page cache (v0.9).
//
// The cache stores OMPage blocks and signed page manifests that arrived as ordinary Attachment
// resources on a channel that the local configuration marks **public**. It never stores private
// or direct-message content, never crawls and never proxies: a lookup either hits a cached,
// already-verified block or returns nothing.
//
// Units and limits: one cache slot holds one page block (page document or signed manifest) of at
// most `kPageSlotBytes` = 2 KiB. The number of slots per board class is a compile-time constant
// derived from the documented flash size (see docs/design/pages-repeater-cache.md and
// docs/hardware/boards.md). The runtime quota `pages.max_bytes` can only lower it.
//
// Persistence uses the existing StorageBackend blob primitives: each block is one content-
// addressed blob (`om_pg_<32 hex>.bin`) and the small LRU index is `om_pgidx.bin`. Writes go to a
// `.tmp` name first and are read back and hash-checked before hand-over, so a served block is
// never corrupt; flash endurance and write amplification remain hardware QA (not claimed here).
#ifndef OPENMESH_OM_PAGES_H
#define OPENMESH_OM_PAGES_H

#include <cstddef>
#include <cstdint>

#include "openmesh/om_identity.h"
#include "openmesh/om_store.h"

// Compile-time cache capacity in bytes. Board environments set this from their documented flash
// class (1 MiB -> 16 KiB, 2 MiB -> 32 KiB, 8 MiB -> 64 KiB); 0 compiles the cache out.
#ifndef OM_PAGE_CACHE_BYTES
#define OM_PAGE_CACHE_BYTES 8192
#endif
#ifndef OM_PAGE_SLOT_BYTES
#define OM_PAGE_SLOT_BYTES 2048
#endif

namespace om {

constexpr size_t kPageSlotBytes = OM_PAGE_SLOT_BYTES;
// One sealed resource blob is payload_flags(1) || nonce(12) || ciphertext || tag(16).
constexpr size_t kPageBlobBytes = 1 + 12 + kPageSlotBytes + 16;
constexpr size_t kPageSlots =
    (OM_PAGE_CACHE_BYTES / kPageSlotBytes) > 0 ? (OM_PAGE_CACHE_BYTES / kPageSlotBytes) : 1;
#if OM_PAGE_CACHE_BYTES >= OM_PAGE_SLOT_BYTES && OM_PAGE_SLOT_BYTES > 0
#define OM_PAGE_CACHE_STORAGE 1
#else
#define OM_PAGE_CACHE_STORAGE 0
#endif
constexpr bool kPageCacheCompiledIn = OM_PAGE_CACHE_STORAGE != 0;

// Page resource MIME strings (pages.md §4.4). The delta MIME is deliberately not cached by the
// firmware in v0.9: a delta is not a content-addressed block.
constexpr char kPageMimePage[] = "application/openmesh-page+cbor";
constexpr char kPageMimeManifest[] = "application/openmesh-page-manifest+cbor";

// Flow-C request limits (pages.md §6.3): at most one request per second and 60 per minute per
// sender. The table is bounded; the oldest sender window is reused when it is full.
constexpr uint32_t kPageRequestMinIntervalMs = 1000;
constexpr uint32_t kPageRequestWindowMs = 60000;
constexpr uint8_t kPageRequestMaxPerWindow = 60;
constexpr size_t kPageRequesterSlots = 8;

enum class PageKind : uint8_t { Block = 0, Manifest = 1 };
enum class PageMime : uint8_t { PageCbor = 0, ManifestCbor = 1 };

struct PageBlockId {
    uint8_t b[32]{};

    static bool fromHex(const char* text, PageBlockId& out);
    void toHex(char* out) const;  // writes 64 hex chars + NUL (>= 65 bytes)
    bool operator==(const PageBlockId& other) const;
};

struct PageSiteKey {
    uint8_t b[32]{};

    static bool fromHex(const char* text, PageSiteKey& out);
    bool operator==(const PageSiteKey& other) const;
};

struct PageManifestInfo {
    PageSiteKey site{};
    uint64_t version = 0;
};

// Parses `{body: bstr, sig: bstr(64)}` and the body's `site`/`v` fields, then verifies the Ed25519
// signature over `"openmesh/v1/page-manifest" || SHA-256(body)`. No other manifest field is
// interpreted. Used before a manifest is admitted to the cache.
bool verifyPageManifest(const Identity& identity, const uint8_t* envelope, size_t len,
                        PageManifestInfo& out);

struct PageRequest {
    enum class Kind : uint8_t { None = 0, Root = 1, Block = 2 };
    Kind kind = Kind::None;
    PageSiteKey site{};
    PageBlockId block{};

    static PageRequest parse(const char* text);
};

struct PageCacheReply {
    bool hit = false;
    PageMime mime = PageMime::PageCbor;
    const uint8_t* data = nullptr;
    size_t len = 0;
};

struct PageCacheStats {
    uint32_t puts = 0;
    uint32_t duplicates = 0;
    uint32_t evictions = 0;
    uint32_t hits = 0;
    uint32_t misses = 0;
    uint32_t requests_served = 0;
    uint32_t requests_rate_limited = 0;
    uint32_t bytes = 0;  // payload bytes currently cached
    uint32_t entries = 0;
};

// Bounded, allocation-free cache. One instance per node; all methods are single-threaded and
// time is injected (`now_ms` monotonic).
class PageCache {
public:
    // `storage` may be null (RAM-only operation, e.g. host tests). Loads persisted entries when a
    // backend is attached.
    void begin(StorageBackend* storage);
    // Enables the cache and applies the runtime quota. `max_bytes` is clamped to the compiled
    // capacity and rounded down to whole slots; 0 or a disabled cache turns every operation into
    // a no-op. `ttl_ms` = 0 disables age-based expiry (LRU still applies).
    void configure(bool enabled, uint32_t max_bytes, uint32_t ttl_ms, uint64_t now_ms);
    bool enabled() const { return enabled_; }
    uint32_t capacityBytes() const { return (uint32_t)(active_slots_ * kPageSlotBytes); }
    uint32_t usedBytes() const;
    size_t entries() const;
    const PageCacheStats& stats() const { return stats_; }

    // Ingest a verified page block / signed manifest. `public_content` must be true; the cache
    // refuses direct-message or private-channel content even if a caller asks. The block id is
    // SHA-256(payload bytes). Returns true when stored (or already present with identical bytes).
    bool putBlock(const PageBlockId& id, const uint8_t* data, size_t len, bool public_content,
                  uint64_t now_ms);
    // `version` is the verified manifest's monotonic version. A manifest older than the cached
    // one (or the same version with different bytes) is refused, so a replay cannot roll a site
    // back to an earlier signed version.
    bool putManifest(const PageSiteKey& site, const uint8_t* data, size_t len,
                     bool public_content, uint64_t version, uint64_t now_ms);

    // Look up a block / manifest for a flow-C response. A hit refreshes LRU and counts as a hit;
    // the reply points into the cache and stays valid until the next mutation.
    bool getBlock(const PageBlockId& id, uint64_t now_ms, PageCacheReply& out);
    bool getManifest(const PageSiteKey& site, uint64_t now_ms, PageCacheReply& out);

    // Parses a flow-C control body, applies the per-sender rate limit and answers from cache.
    // Public content is enforced at ingest; `public_only` is also re-checked at lookup. A cache
    // miss or a rate-limited request returns false and produces no reply (the protocol is
    // silent about misses). Every syntactically valid request counts against the limiter.
    bool handleRequest(const char* text, const NodeId& sender, uint64_t now_ms,
                       PageCacheReply& out);

    // Removes entries whose last use is older than the configured TTL. LRU eviction is implicit in
    // put*(); call this from the periodic tick.
    void prune(uint64_t now_ms);

    // Deletes every cached block and the index (factory-reset hook). Returns true when the
    // storage operations that the backend exposes all succeeded (RAM entries are always cleared).
    bool clear();
    bool dirty() const { return dirty_; }
    // Persists dirty entries. Blocks are written to a temporary name, read back and hash-checked
    // before the final name is written; the index is committed last. Returns false only when the
    // backend refused a write; the RAM cache keeps working.
    bool save();
    bool load(uint64_t now_ms);

private:
    struct Slot {
        bool used = false;
        bool public_content = false;
        PageKind kind = PageKind::Block;
        PageMime mime = PageMime::PageCbor;
        PageBlockId id{};
        PageSiteKey site{};
        uint64_t manifest_version = 0;
        uint16_t len = 0;
        uint32_t stamp = 0;       // monotonic LRU access counter
        uint32_t last_used_ms = 0;  // low 32 bits of monotonic time, for in-session TTL
        bool persisted = false;     // blob is known to be on the storage backend
        uint8_t data[kPageSlotBytes]{};
    };

    struct Requester {
        bool used = false;
        NodeId sender{};
        uint32_t window_start_ms = 0;
        uint32_t last_request_ms = 0;
        uint8_t count = 0;
    };

    static constexpr size_t slotCount() { return kPageCacheCompiledIn ? kPageSlots : 0; }
    Slot* slotAt(size_t index);
    const Slot* slotAt(size_t index) const;
    Slot* findBlock(const PageBlockId& id);
    Slot* findManifest(const PageSiteKey& site);
    Slot* allocate(uint64_t now_ms);
    void evict(Slot& slot);
    bool allowRequest(const NodeId& sender, uint64_t now_ms);
    bool writeBlockBlob(const Slot& slot);
    bool removeBlockBlob(const PageBlockId& id);
    bool writeIndex();
    static void blobName(const PageBlockId& id, char* out, size_t capacity, const char* suffix);

#if OM_PAGE_CACHE_STORAGE
    Slot slots_[kPageSlots]{};
#else
    // A build without cache capacity is a genuinely compiled-out instance: no slot arena.
    Slot* slots_ = nullptr;
#endif
    Requester requesters_[kPageRequesterSlots]{};
    StorageBackend* storage_ = nullptr;
    bool enabled_ = false;
    bool dirty_ = false;
    uint32_t active_slots_ = 0;  // runtime quota in slots (<= kPageSlots)
    uint32_t ttl_ms_ = 0;
    uint32_t stamp_ = 0;
    // Serialisation scratch, kept off the loop stack (the nRF52 main task stack is 4 KiB).
    static constexpr size_t kIndexScratchBytes =
        kPageCacheCompiledIn ? (8 + kPageSlots * 85 + 4) : 1;
    static constexpr size_t kVerifyScratchBytes =
        kPageCacheCompiledIn
            ? (kIndexScratchBytes > kPageSlotBytes ? kIndexScratchBytes : kPageSlotBytes)
            : 1;
    uint8_t index_scratch_[kIndexScratchBytes]{};
    uint8_t verify_scratch_[kVerifyScratchBytes]{};
    PageCacheStats stats_{};
};

}  // namespace om

#endif  // OPENMESH_OM_PAGES_H
