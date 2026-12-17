// SPDX-License-Identifier: AGPL-3.0-or-later
// OMP/1 node engine implementation.
#include "openmesh/om_engine.h"

#include <cstdlib>
#include <cstring>

#include "openmesh/om_identity.h"
#include "openmesh/om_sequence.h"
#include "openmesh/om_sha256.h"

#ifndef OM_FW_VERSION
#define OM_FW_VERSION "0.1.0"
#endif

namespace om {

namespace {

// Companion-aware relay prioritisation. While the app link is active (frames have been forwarded
// to the companion within this window), relay copies are best-effort: they are skipped during a
// resource (media) transfer and when the TX queue is already holding work, so the phone's ACKs
// and app-forwarded frames are never delayed or dropped behind relay copies.
constexpr uint32_t kCompanionActivityWindowMs = 10000;
// Longer than the bridge's paced resource batch interval (~12.22 s) plus jitter: a media transfer
// keeps relay copies deferred across the gaps between batches.
constexpr uint32_t kResourceActiveWindowMs = 30000;
constexpr size_t kRelayBackpressureDepth = 1;

void copyName(char* dst, size_t cap, const char* src, size_t src_len) {
    if (src_len >= cap) src_len = cap - 1;
    if (src_len > 0) std::memcpy(dst, src, src_len);
    dst[src_len] = '\0';
}

uint64_t wallOrBoot(uint64_t wall_base_unix, uint64_t wall_base_mono, bool valid, uint64_t now) {
    if (!valid) return now;
    if (now < wall_base_mono) return wall_base_unix;
    return wall_base_unix + (now - wall_base_mono);
}

void u64ToText(uint64_t v, char* out, size_t cap) {
    char tmp[24];
    size_t pos = sizeof(tmp);
    do {
        tmp[--pos] = (char)('0' + (v % 10));
        v /= 10;
    } while (v > 0 && pos > 0);
    size_t n = sizeof(tmp) - pos;
    if (n >= cap) n = cap - 1;
    std::memcpy(out, tmp + pos, n);
    out[n] = '\0';
}

}  // namespace

// --- Outbox / EventQueue --------------------------------------------------------------------
bool Outbox::push(const Frame& frame, bool broadcast, const NodeId& peer, bool relay,
                  bool app, uint32_t not_before_ms) {
    if (count_ >= kCapacity) return false;
    items_[count_].frame = frame;
    items_[count_].broadcast = broadcast;
    items_[count_].peer = peer;
    items_[count_].relay = relay;
    items_[count_].app = app;
    items_[count_].not_before_ms = not_before_ms;
    ++count_;
    return true;
}

bool Engine::relayCopyDue(const OutFrame& out, uint32_t now_ms) {
    return out.not_before_ms == 0 || static_cast<int32_t>(now_ms - out.not_before_ms) >= 0;
}

void Outbox::popFront() {
    if (count_ == 0) return;
    for (size_t i = 1; i < count_; ++i) items_[i - 1] = items_[i];
    --count_;
}

void Outbox::removeAt(size_t index) {
    if (index >= count_) return;
    for (size_t i = index + 1; i < count_; ++i) items_[i - 1] = items_[i];
    --count_;
}

bool EventQueue::push(const EngineEvent& e) {
    if (count_ >= kCapacity) return false;
    items_[(head_ + count_) % kCapacity] = e;
    ++count_;
    return true;
}

void EventQueue::popFront() {
    if (count_ == 0) return;
    head_ = (head_ + 1) % kCapacity;
    --count_;
}

// --- Engine ---------------------------------------------------------------------------------
bool Engine::begin(const Identity& identity, const EngineConfig& config, RngFn rng,
                   void* rng_ctx, StorageBackend* storage) {
    identity_ = identity;
    config_ = config;
    rng_gate_.fn = rng;
    rng_gate_.ctx = rng_ctx;
    rng_gate_.failed = false;
    storage_ = storage;
    if (!identity_.valid) return false;
    if (config_.name_len >= sizeof(config_.name)) config_.name_len = sizeof(config_.name) - 1;
    config_.name[config_.name_len] = '\0';

    dedup_.clear();
    store_.clear();
    outbox_.clear();
    events_.clear();
    stats_ = EngineStats{};
    std::memset(peers_, 0, sizeof(peers_));
    peer_count_ = 0;
    std::memset(offers_, 0, sizeof(offers_));
    offer_count_ = 0;
    std::memset(app_dedup_, 0, sizeof(app_dedup_));
    app_dedup_head_ = 0;
    seq_ = 0;
    sequence_available_ = true;
    rng_faulted_ = false;
    tx_blocked_ = false;
    store_epoch_ = 0;
    store_slot_ = 0;
    store_slot_valid_ = false;
    companion_active_until_ms_ = 0;
    resource_active_until_ms_ = 0;
    relay_hold_armed_ms_ = 0;
    relay_hold_until_ms_ = 0;
    companion_link_active_ = false;
    wall_valid_ = false;
    power_ = PowerPolicy{};
    battery_ = BatteryReading{};

    // Wear-leveled sequence state. With no storage backend this is a RAM-only test/native
    // configuration; production boards always pass a StorageBackend. When storage exists but
    // both reserved slots are invalid, the engine latches fail-closed and will not transmit.
    sequence_.begin(storage_);
    if (storage_ == nullptr) {
        sequence_available_ = true;  // RAM-only: the host tests exercise the engine directly
    } else {
        sequence_available_ = sequence_.available();
        if (!sequence_available_) {
            tx_blocked_ = true;
            pushError("sequence_unavailable");
        }
    }
    if (rng == nullptr) {
        // No CSPRNG is a permanent fault, not permission to originate frames that happen not to
        // need a nonce (announces, store offers). Production always supplies hal::randomBytes.
        rng_faulted_ = true;
        tx_blocked_ = true;
        pushError("rng_failed");
    }

    if (config_.relay_role) config_.caps |= kCapRelay;
    if (config_.store_role) config_.caps |= kCapStore;
    recomputeRegulatoryPolicy();
    pages_.begin(storage_);
    loadPersistedConfig();
    pages_.configure(config_.pages_cache, config_.pages_max_bytes,
                     config_.pages_ttl_seconds * 1000u, 0);
    loadStore(0);
    return true;
}

void Engine::start(uint64_t now_ms) {
    boot_ms_ = now_ms;
    started_ = true;
    originate_.reset(now_ms);
    budget_.reset(now_ms);
    scheduleNextAnnounce(now_ms, true);
    next_telemetry_ms_ = now_ms + config_.telemetry_interval_ms;
    last_offer_scan_ms_ = now_ms;
}

void Engine::stop() {
    started_ = false;
    if (pages_.dirty()) pages_.save();
}

uint32_t Engine::jitter(uint32_t interval_ms) {
    const uint32_t span = interval_ms / 10;  // +-10 %
    if (span == 0) return 0;
    uint8_t bytes[4];
    if (!secureRandom(rngGateThunk, &rng_gate_, bytes, sizeof(bytes))) {
        noteRngFault();
        return 0;
    }
    const uint32_t r = readU32Be(bytes) % (2 * span + 1);
    return r - span;
}

void Engine::scheduleNextAnnounce(uint64_t now_ms, bool announce_now) {
    if (announce_now) {
        next_announce_ms_ = now_ms;
        return;
    }
    const uint32_t base = (uint32_t)config_.announce_interval_ms;
    int64_t delta = (int64_t)base + (int64_t)jitter(base);
    if (delta < (int64_t)kAnnounceMinIntervalMs) delta = (int64_t)kAnnounceMinIntervalMs;
    next_announce_ms_ = now_ms + (uint64_t)delta;
}

bool Engine::transmitBudgetOk(size_t frame_len, uint64_t now_ms) {
    const uint32_t airtime = loraAirtimeMs(*config_.profile, frame_len);
    if (!budget_.tryConsume(airtime, now_ms)) {
        ++stats_.budget_drops;
        return false;
    }
    stats_.airtime_ms += airtime;
    return true;
}

bool Engine::queueTx(const Frame& frame, bool broadcast, const NodeId& peer, uint64_t now_ms,
                     bool is_relay, uint32_t not_before_ms) {
    if (tx_blocked_) {
        // Fail closed: no new frame leaves the node after an unrecoverable sequence or RNG
        // fault. Existing queued frames are dropped by the firmware TX path (see drainOutbox).
        ++stats_.dropped;
        return false;
    }
    if (!started_ && frame.src == identity_.nodeId()) {
        // Origination before start() is a bug; drop defensively.
        ++stats_.dropped;
        return false;
    }
    if (power_.critical && frame.type != FrameType::Announce) {
        // Critical battery: only announces go out, everything else is deferred/dropped.
        ++stats_.dropped;
        return false;
    }
    uint8_t encoded[kMtu];
    const size_t len = frame.encode(encoded, sizeof(encoded));
    if (len == 0) {
        ++stats_.dropped;
        return false;
    }
    // Best-effort relay copies never consume the last slot: app-forwarded frames must always have
    // room even if the queue is momentarily full.
    if (is_relay && outbox_.full()) {
        ++stats_.relay_deferred;
        return false;
    }
    if (!transmitBudgetOk(len, now_ms)) return false;
    if (!outbox_.push(frame, broadcast, peer, is_relay, /*app=*/false, not_before_ms)) {
        ++stats_.dropped;
        return false;
    }
    // Mark as seen so an echo relayed back by another node is not processed again.
    dedup_.checkAndInsert(frame.src, frame.seq, now_ms);
    ++stats_.tx_frames;
    return true;
}

void Engine::pushError(const char* detail) {
    EngineEvent e;
    e.type = EventType::Error;
    copyName(e.detail, sizeof(e.detail), detail, std::strlen(detail));
    events_.push(e);
}

void Engine::emitFrameEvent(const Frame& frame, Link link, int16_t rssi, int16_t snr) {
    EngineEvent e;
    e.type = EventType::RxFrame;
    e.link = link;
    e.rssi = rssi;
    e.snr = snr;
    e.peer = frame.src;
    const size_t n = frame.encode(e.frame, sizeof(e.frame));
    e.frame_len = (uint16_t)n;
    if (!events_.push(e)) {
        // The companion link did not drain the queue fast enough (resource bursts). Counted so the
        // loss is observable instead of silent.
        ++stats_.events_dropped;
    }
}

bool Engine::onBytes(const uint8_t* data, size_t len, Link link, int16_t rssi, int16_t snr,
                     uint64_t now_ms) {
    Frame frame;
    const DecodeResult r = decodeFrame(data, len, frame);
    if (!r.ok()) {
        if (r.shouldIgnore()) {
            // Reserved frame type: ignore silently (PROTOCOL.md §16).
            return true;
        }
        ++stats_.malformed;
        return false;
    }
    onFrame(frame, link, rssi, snr, now_ms);
    return true;
}

void Engine::onFrame(const Frame& frame, Link link, int16_t rssi, int16_t snr, uint64_t now_ms) {
    ++stats_.rx_frames;
    emitFrameEvent(frame, link, rssi, snr);

    // PROTOCOL.md §11: dedup first, then learn and dispatch.
    if (!dedup_.checkAndInsert(frame.src, frame.seq, now_ms)) {
        ++stats_.duplicates;
        return;
    }
    // A resource (media) frame means a transfer is in progress; while the companion app is
    // active, relay copies are deferred so reception and ACK transmission win the airtime.
    if (frame.type == FrameType::Resource) {
        resource_active_until_ms_ = now_ms + kResourceActiveWindowMs;
    }
    // The sealed resource manifest that opens a sender's burst counts as that transfer too, and
    // starts the relay hold: its copy must not go out over the sender's first chunk batch.
    if (frame.src != identity_.nodeId() && frame.type == FrameType::Data &&
        (frame.flags & kFlagEncrypted) != 0 && frame.body_len >= 1 &&
        (frame.body[0] & kPayloadFlagIsManifest) != 0) {
        resource_active_until_ms_ = now_ms + kResourceActiveWindowMs;
        armRelayHold(frame.src, static_cast<uint32_t>(now_ms));
    }
    const bool for_me = (frame.dst == identity_.nodeId());
    const bool for_my_channel = (channelIndex(frame.dst) >= 0);

    // A TTL of zero means the frame cannot be forwarded; it is only useful to us.
    if (frame.ttl == 0 && !for_me && !for_my_channel && !frame.isBroadcast()) {
        // Nothing to do, but it was a valid frame and has been reported to the companion.
        return;
    }

    learnPeer(frame.src, nullptr, nullptr, 0, NodeClass::Client, 0, 0, rssi, snr, now_ms);

    switch (frame.type) {
        case FrameType::Announce:
            handleAnnounce(frame, link, rssi, snr, now_ms);
            break;
        case FrameType::Data:
            if (for_me) deliverDirect(frame, link, rssi, snr, now_ms);
            else if (for_my_channel) deliverChannel(frame, link, rssi, snr, now_ms);
            if (isStorable(frame.type) && !for_me) maybeStore(frame, now_ms);
            maybeRelay(frame, now_ms);
            break;
        case FrameType::Ack:
            if (for_me) deliverDirect(frame, link, rssi, snr, now_ms);
            maybeRelay(frame, now_ms);
            break;
        case FrameType::Resource:
            if (isStorable(frame.type) && !for_me && !for_my_channel) maybeStore(frame, now_ms);
            if (for_my_channel) handlePageChunk(frame, channelIndex(frame.dst), now_ms);
            maybeRelay(frame, now_ms);
            break;
        case FrameType::StoreOffer:
            if (for_me) handleStoreOffer(frame, now_ms);
            maybeRelay(frame, now_ms);
            break;
        case FrameType::StoreWant:
            if (for_me) handleStoreWant(frame, now_ms);
            maybeRelay(frame, now_ms);
            break;
        case FrameType::Probe:
        case FrameType::ProbeResponse:
        case FrameType::RouteRequest:
        case FrameType::RouteResponse:
            maybeRelay(frame, now_ms);
            break;
        case FrameType::Admin:
            // Reserved for future signed admin frames; never relayed by v1.
            break;
        default:
            break;
    }
}

// --- Peer bookkeeping -----------------------------------------------------------------------
void Engine::learnPeer(const NodeId& id, const PublicIdentity* ident, const char* name,
                       size_t name_len, NodeClass cls, uint16_t caps, uint8_t hops,
                       int16_t rssi, int16_t snr, uint64_t now_ms) {
    PeerInfo* peer = nullptr;
    for (size_t i = 0; i < peer_count_; ++i) {
        if (peers_[i].used && peers_[i].ident.node_id == id) {
            peer = &peers_[i];
            break;
        }
    }
    if (peer == nullptr) {
        if (peer_count_ < OM_PEER_CAPACITY) {
            peer = &peers_[peer_count_++];
        } else {
            // Evict the least recently heard peer.
            size_t oldest = 0;
            for (size_t i = 1; i < OM_PEER_CAPACITY; ++i) {
                if (peers_[i].last_heard_ms < peers_[oldest].last_heard_ms) oldest = i;
            }
            peer = &peers_[oldest];
        }
        *peer = PeerInfo{};
        peer->used = true;
        peer->ident.node_id = id;
    }
    if (ident != nullptr) peer->ident = *ident;
    if (name != nullptr) {
        copyName(peer->name, sizeof(peer->name), name, name_len);
        peer->name_len = (uint8_t)std::strlen(peer->name);
        peer->cls = cls;
        peer->caps = caps;
    }
    peer->hops = hops;
    peer->last_heard_ms = now_ms;
    peer->rssi = rssi;
    peer->snr = snr;
}

size_t Engine::peerCount() const {
    size_t n = 0;
    for (size_t i = 0; i < peer_count_; ++i)
        if (peers_[i].used) ++n;
    return n;
}

const PeerInfo* Engine::peerAt(size_t index) const {
    size_t n = 0;
    for (size_t i = 0; i < peer_count_; ++i) {
        if (!peers_[i].used) continue;
        if (n == index) return &peers_[i];
        ++n;
    }
    return nullptr;
}

const PeerInfo* Engine::findPeer(const NodeId& id) const {
    for (size_t i = 0; i < peer_count_; ++i) {
        if (peers_[i].used && peers_[i].ident.node_id == id) return &peers_[i];
    }
    return nullptr;
}

// --- Announces ------------------------------------------------------------------------------
void Engine::handleAnnounce(const Frame& frame, Link link, int16_t rssi, int16_t snr,
                            uint64_t now_ms) {
    (void)link;
    Announce announce;
    if (!verifyAnnounce(frame, announce)) {
        // Bad signature / inconsistent identity: drop and do not relay (PROTOCOL.md §6).
        ++stats_.malformed;
        return;
    }
    ++stats_.announce_rx;
    const uint8_t hops = announceHops(frame.ttl);
    learnPeer(frame.src, &announce.ident, announce.name, announce.name_len, announce.cls,
              announce.caps, hops, rssi, snr, now_ms);
    EngineEvent e;
    e.type = EventType::Announce;
    e.peer = frame.src;
    e.announce = announce;
    events_.push(e);
    if (config_.store_role) maybeOfferTo(frame.src, true, now_ms);
    maybeRelay(frame, now_ms);
}

// --- Delivery -------------------------------------------------------------------------------
void Engine::deliverDirect(const Frame& frame, Link link, int16_t rssi, int16_t snr,
                           uint64_t now_ms) {
    if (!frame.hasFlag(kFlagEncrypted)) {
        // Clear bodies are only valid for announce/probe (PROTOCOL.md §4.1).
        ++stats_.malformed;
        return;
    }
    SealedBodyView body;
    if (!SealedBodyView::parse(frame.body, frame.body_len, body)) {
        ++stats_.malformed;
        return;
    }
    PublicIdentity peer_ident;
    bool have_peer = false;
    if (body.identity != nullptr) {
        if (!PublicIdentity::fromBytes(body.identity, kPublicIdentityLen, peer_ident)) {
            ++stats_.malformed;
            return;
        }
        if (!peer_ident.isSelfConsistent() || !(peer_ident.node_id == frame.src)) {
            ++stats_.malformed;
            return;
        }
        have_peer = true;
        learnPeer(frame.src, &peer_ident, nullptr, 0, NodeClass::Client, 0, 0, rssi, snr, now_ms);
    } else {
        const PeerInfo* info = findPeer(frame.src);
        if (info != nullptr && info->ident.isSelfConsistent()) {
            peer_ident = info->ident;
            have_peer = true;
        }
    }
    if (!have_peer) {
        // Unknown sender and no identity in the body: cannot decrypt (PROTOCOL.md §7.1).
        ++stats_.decrypt_errors;
        return;
    }
    uint8_t aad[kHeaderLen];
    frame.aad(aad);
    uint8_t plaintext[kMaxBody];
    size_t plaintext_len = 0;
    if (!identity_.openDirectBody(peer_ident, body, aad, plaintext, sizeof(plaintext),
                                  plaintext_len)) {
        ++stats_.decrypt_errors;
        return;
    }

    const bool is_ack = (body.payload_flags & kPayloadFlagIsAck) != 0;
    if (frame.type == FrameType::Ack || is_ack) {
        Ack ack;
        if (!decodeAck(plaintext, plaintext_len, ack)) {
            ++stats_.malformed;
            return;
        }
        ++stats_.acks_rx;
        handlePageServeAck(frame.src, ack, now_ms);
        maybeOfferTo(frame.src, false, now_ms);
        return;
    }

    if (body.payload_flags & kPayloadFlagIsManifest) {
        ResourceManifest manifest;
        if (!decodeResourceManifest(plaintext, plaintext_len, manifest)) {
            ++stats_.malformed;
            return;
        }
        // Resource payloads are reassembled by the app; the radio forwards the manifest as an
        // Rx event (the companion link always carries the raw frame too).
        maybeOfferTo(frame.src, false, now_ms);
        return;
    }

    AppMessage message;
    if (!decodeAppMessage(plaintext, plaintext_len, message)) {
        ++stats_.malformed;
        return;
    }
    // Flow-C page request (pages.md §6.3): answered from the public page cache only; never a proxy.
    if (message.kind == MessageKind::Control && message.has_text) {
        char text[193];
        const size_t text_len = message.text.len < sizeof(text) - 1 ? message.text.len
                                                                    : sizeof(text) - 1;
        std::memcpy(text, message.text.data, text_len);
        text[text_len] = '\0';
        PageCacheReply reply;
        if (pages_.handleRequest(text, frame.src, now_ms, reply)) {
            startPageServe(frame.src, reply, now_ms);
        }
    }
    // Application-layer replay suppression by (src, msg_ref) (PROTOCOL.md §7.1).
    bool first_delivery = true;
    for (size_t i = 0; i < OM_APP_DEDUP_CAPACITY; ++i) {
        if (app_dedup_[i].msg_ref == body.msg_ref && app_dedup_[i].src == frame.src) {
            first_delivery = false;
            break;
        }
    }
    app_dedup_[app_dedup_head_].src = frame.src;
    app_dedup_[app_dedup_head_].msg_ref = body.msg_ref;
    app_dedup_head_ = (app_dedup_head_ + 1) % OM_APP_DEDUP_CAPACITY;
    if (first_delivery) {
        EngineEvent e;
        e.type = EventType::AppMessage;
        e.link = link;
        e.rssi = rssi;
        e.snr = snr;
        e.peer = frame.src;
        e.message = message;
        events_.push(e);
    }
    if (frame.hasFlag(kFlagAckRequest)) {
        Ack ack;
        ack.kind = AckKind::Delivered;
        ack.msg_id = message.id;
        ack.timestamp_ms = wallNow(now_ms);
        Frame ack_frame;
        buildAck(frame.src, ack, now_ms, ack_frame);
    }
    maybeOfferTo(frame.src, false, now_ms);
}

void Engine::deliverChannel(const Frame& frame, Link link, int16_t rssi, int16_t snr,
                            uint64_t now_ms) {
    (void)link;
    (void)rssi;
    (void)snr;
    const int idx = channelIndex(frame.dst);
    if (idx < 0 || !channelIsValid(idx)) return;
    if (!frame.hasFlag(kFlagEncrypted)) {
        ++stats_.malformed;
        return;
    }
    SealedBodyView body;
    if (!SealedBodyView::parse(frame.body, frame.body_len, body)) {
        ++stats_.malformed;
        return;
    }
    ChannelKey channel;
    if (!ChannelKey::derive(channels_[idx].psk, channels_[idx].name, channels_[idx].name_len,
                            channel)) {
        return;
    }
    uint8_t aad[kHeaderLen];
    frame.aad(aad);
    uint8_t plaintext[kMaxBody];
    size_t plaintext_len = 0;
    if (!channel.openBody(body, aad, plaintext, sizeof(plaintext), plaintext_len)) {
        ++stats_.decrypt_errors;
        return;
    }
    if (body.payload_flags & kPayloadFlagIsAck) return;  // ACKs are direct-only
    if (body.payload_flags & kPayloadFlagIsManifest) {
        ResourceManifest manifest;
        if (!decodeResourceManifest(plaintext, plaintext_len, manifest)) {
            ++stats_.malformed;
            return;
        }
        maybeBeginPageAssembly(frame, manifest, idx, now_ms);
        return;
    }
    GroupMessageView group;
    if (!decodeGroupMessage(plaintext, plaintext_len, group)) {
        ++stats_.malformed;
        return;
    }
    // Resolve the sender's authentication key from the peer book or the body identity.
    const PeerInfo* peer = findPeer(group.sender);
    PublicIdentity sender_ident;
    bool have_sender = false;
    if (peer != nullptr && peer->ident.isSelfConsistent()) {
        sender_ident = peer->ident;
        have_sender = true;
    } else if (body.identity != nullptr &&
               PublicIdentity::fromBytes(body.identity, kPublicIdentityLen, sender_ident) &&
               sender_ident.isSelfConsistent() && (sender_ident.node_id == group.sender)) {
        have_sender = true;
        learnPeer(group.sender, &sender_ident, nullptr, 0, NodeClass::Client, 0, 0, 0, 0, now_ms);
    }
    if (!have_sender) {
        ++stats_.decrypt_errors;  // unauthenticated group message: drop (PROTOCOL.md §7.3)
        return;
    }
    if (!verifyGroupMessage(group.signature, group.sender, frame.dst, group.message_cbor,
                            group.message_cbor_len, sender_ident.sign_pk)) {
        ++stats_.malformed;
        return;
    }
    AppMessage message;
    if (!decodeAppMessage(group.message_cbor, group.message_cbor_len, message)) {
        ++stats_.malformed;
        return;
    }
    EngineEvent e;
    e.type = EventType::AppMessage;
    e.link = Link::Lora;
    e.peer = group.sender;
    e.message = message;
    events_.push(e);
    maybeOfferTo(group.sender, false, now_ms);
}

// --- Flooding / store -----------------------------------------------------------------------
void Engine::armRelayHold(const NodeId& src, uint32_t now_ms) {
    if (src == identity_.nodeId()) return;
    relay_hold_src_ = src;
    relay_hold_armed_ms_ = now_ms;
    relay_hold_until_ms_ = now_ms + kRelayHoldMs;
}

bool Engine::relayHoldActive(const NodeId& src, uint32_t now_ms, uint32_t* not_before_ms) {
    if (relay_hold_until_ms_ == 0 || !(relay_hold_src_ == src) ||
        static_cast<int32_t>(now_ms - relay_hold_until_ms_) >= 0) {
        return false;
    }
    // Every held frame extends the hold by kRelayHoldMs, but never past the bound since the
    // sender's manifest: a burst still arriving stays covered, a non-stop sender does not keep
    // its relays held for longer than kRelayHoldMaxMs.
    const uint32_t bound = relay_hold_armed_ms_ + kRelayHoldMaxMs;
    uint32_t extended = now_ms + kRelayHoldMs;
    if (static_cast<int32_t>(extended - bound) > 0) extended = bound;
    if (static_cast<int32_t>(extended - relay_hold_until_ms_) > 0) {
        relay_hold_until_ms_ = extended;
    }
    *not_before_ms = relay_hold_until_ms_;
    return true;
}

void Engine::maybeRelay(const Frame& frame, uint64_t now_ms) {
    if (!config_.relay_role) return;
    if (frame.ttl == 0) return;
    if (!isFloodable(frame.type)) return;
    uint32_t not_before_ms = 0;
    const bool held = (frame.flags & kFlagPriority) == 0 &&
                      relayHoldActive(frame.src, static_cast<uint32_t>(now_ms), &not_before_ms);
    // Companion-aware best-effort relaying: while the app is active, do not let relay copies
    // compete with the phone's window-ACK frames or with a media transfer in progress.
    if ((companion_link_active_ || companionActive(now_ms)) &&
        (resourceActive(now_ms) || outbox_.size() >= kRelayBackpressureDepth)) {
        ++stats_.relay_deferred;
        return;
    }
    Frame relay;
    if (!frame.relayCopy(relay)) return;
    if (queueTx(relay, true, NodeId::zero(), now_ms, /*is_relay=*/true, not_before_ms)) {
        ++stats_.relayed;
        if (held) ++stats_.relay_held;
    }
    // A held copy that did not fit is not re-queued: like every deferred relay copy it is
    // best-effort (the next node on the path relays the original).
}

void Engine::maybeStore(const Frame& frame, uint64_t now_ms) {
    if (!config_.store_role) return;
    if (!isStorable(frame.type)) return;
    if (!isUnicastAddress(frame.dst)) return;  // channel traffic is never stored (§10)
    if (frame.body_len < 1 + kMsgRefLen) return;
    const uint32_t msg_ref = readU32Be(frame.body + 1);
    if (store_.retain(frame, identity_.nodeId(), msg_ref, now_ms)) {
        ++stats_.store_retained;
    }
}

void Engine::maybeOfferTo(const NodeId& peer, bool fresh_announce, uint64_t now_ms) {
    if (!config_.store_role) return;
    if (!isUnicastAddress(peer)) return;
    uint32_t ids[16];
    const size_t count = store_.idsFor(peer, ids, 16);
    if (count == 0) return;
    OfferState* state = nullptr;
    for (size_t i = 0; i < offer_count_; ++i) {
        if (offers_[i].peer == peer) {
            state = &offers_[i];
            break;
        }
    }
    if (state == nullptr) {
        if (offer_count_ >= OM_PEER_CAPACITY) return;
        state = &offers_[offer_count_++];
        state->peer = peer;
        state->last_offer_ms = 0;
    }
    if (!fresh_announce && (now_ms - state->last_offer_ms) < kStoreOfferIntervalMs) return;
    Frame offer;
    if (buildStoreOffer(peer, now_ms, offer)) state->last_offer_ms = now_ms;
}

void Engine::handleStoreOffer(const Frame& frame, uint64_t now_ms) {
    StoreOffer offer;
    if (!decodeStoreOffer(frame.body, frame.body_len, offer)) {
        ++stats_.malformed;
        return;
    }
    StoreWant want;
    for (uint8_t i = 0; i < offer.count; ++i) {
        bool already = false;
        for (size_t k = 0; k < OM_APP_DEDUP_CAPACITY; ++k) {
            if (app_dedup_[k].msg_ref == offer.ids[i] && app_dedup_[k].src == frame.src) {
                already = true;
                break;
            }
        }
        if (!already && want.count < 16) want.ids[want.count++] = offer.ids[i];
    }
    if (want.count == 0) return;
    Frame want_frame;
    buildStoreWant(frame.src, want, now_ms, want_frame);
}

void Engine::handleStoreWant(const Frame& frame, uint64_t now_ms) {
    StoreWant want;
    if (!decodeStoreWant(frame.body, frame.body_len, want)) {
        ++stats_.malformed;
        return;
    }
    for (uint8_t i = 0; i < want.count; ++i) {
        StoredEnvelope env;
        if (!store_.take(frame.src, want.ids[i], env)) continue;
        Frame replay;
        if (decodeFrame(env.frame, env.frame_len, replay).ok()) {
            replay.ttl = config_.default_ttl;  // original bytes with a fresh TTL (AAD ignores TTL)
            if (queueTx(replay, true, NodeId::zero(), now_ms)) {
                ++stats_.store_delivered;
                EngineEvent e;
                e.type = EventType::StoreDelivered;
                e.peer = frame.src;
                events_.push(e);
            }
        }
    }
}

// --- Origination ----------------------------------------------------------------------------
bool Engine::buildAnnounce(uint64_t now_ms, Frame& out) {
    if (!started_) return false;
    Announce announce;
    announce.cls = config_.cls;
    announce.caps = config_.caps;
    announce.setName(config_.name, config_.name_len);
    announce.timestamp_ms = wallNow(now_ms);
    announce.interval_s = (uint16_t)(config_.announce_interval_ms / 1000u);
    announce.ident = identity_.publicIdentity();
    uint8_t unsigned_body[kAnnounceBodyLen];
    const size_t unsigned_len = encodeAnnounceUnsigned(announce, unsigned_body,
                                                        sizeof(unsigned_body));
    if (unsigned_len == 0) return false;
    out = Frame{};
    out.type = FrameType::Announce;
    out.flags = 0;
    out.ttl = kAnnounceTtl;
    out.src = identity_.nodeId();
    out.dst = NodeId::broadcast();
    if (!allocateSequence(out.seq)) return false;
    uint8_t payload[kAnnounceBodyLen + 64];
    const size_t payload_len = announceSignaturePayload(out.src, out.seq, unsigned_body,
                                                         unsigned_len, payload, sizeof(payload));
    if (payload_len == 0) return false;
    uint8_t signature[kSignatureLen];
    if (!identity_.sign(payload, payload_len, signature)) return false;
    const size_t body_len = encodeAnnounceBody(announce, signature, out.body, sizeof(out.body));
    if (body_len == 0) return false;
    out.body_len = (uint16_t)body_len;
    if (!queueTx(out, true, NodeId::zero(), now_ms)) return false;
    ++stats_.announce_tx;
    return true;
}

bool Engine::sealAndQueue(Frame& frame, const uint8_t* plaintext, size_t plaintext_len,
                          bool include_identity, const PublicIdentity* direct_peer,
                          int channel_index, uint8_t payload_flags, uint32_t msg_ref,
                          uint64_t now_ms) {
    uint8_t aad[kHeaderLen];
    frame.aad(aad);
    size_t body_len = 0;
    if (channel_index >= 0) {
        if (channel_index >= (int)OM_CHANNEL_CAPACITY || !channels_[channel_index].used)
            return false;
        ChannelKey channel;
        if (!ChannelKey::derive(channels_[channel_index].psk, channels_[channel_index].name,
                                channels_[channel_index].name_len, channel))
            return false;
        body_len = channel.sealBody(rngGateThunk, &rng_gate_, msg_ref, payload_flags, aad,
                                    plaintext, plaintext_len, frame.body, sizeof(frame.body));
    } else {
        if (direct_peer == nullptr) return false;
        body_len = identity_.sealDirectBody(rngGateThunk, &rng_gate_, *direct_peer, msg_ref,
                                            payload_flags, include_identity, aad, plaintext,
                                            plaintext_len, frame.body, sizeof(frame.body));
    }
    if (body_len == 0) {
        if (rng_gate_.failed) noteRngFault();
        return false;
    }
    frame.body_len = (uint16_t)body_len;
    return queueTx(frame, true, NodeId::zero(), now_ms);
}

bool Engine::buildChannelAppMessage(const AppMessage& message, int channel_index,
                                    uint64_t now_ms, Frame& out) {
    if (!started_) return false;
    if (channel_index < 0 || channel_index >= (int)OM_CHANNEL_CAPACITY) return false;
    if (!channels_[channel_index].used) return false;
    uint8_t message_cbor[kMaxBody];
    const size_t message_len = encodeAppMessage(message, message_cbor, sizeof(message_cbor));
    if (message_len == 0) return false;
    uint8_t payload[kMaxBody];
    const size_t payload_len = groupSignaturePayload(
        identity_.nodeId(), channels_[channel_index].id, message_cbor, message_len, payload,
        sizeof(payload));
    if (payload_len == 0) return false;
    uint8_t signature[kSignatureLen];
    if (!identity_.sign(payload, payload_len, signature)) return false;
    uint8_t plaintext[kMaxBody];
    const size_t plaintext_len = encodeGroupMessage(identity_.nodeId(), signature, message,
                                                     plaintext, sizeof(plaintext));
    if (plaintext_len == 0) return false;
    // GroupMessage overhead (signature = 64 bytes) means a position usually does not fit in a
    // single channel frame; the caller falls back to a direct message (see buildPosition).
    if (1 + kMsgRefLen + kSealOverhead + plaintext_len > kMaxBody) return false;
    out = Frame{};
    out.type = FrameType::Data;
    out.flags = kFlagEncrypted;
    out.ttl = config_.default_ttl;
    out.src = identity_.nodeId();
    out.dst = channels_[channel_index].id;
    if (!allocateSequence(out.seq)) return false;
    return sealAndQueue(out, plaintext, plaintext_len, false, nullptr, channel_index, 0,
                        message.id, now_ms);
}

bool Engine::sendAppDirect(const NodeId& peer_id, const AppMessage& message,
                           uint8_t payload_flags, uint64_t now_ms, Frame& out) {
    const PeerInfo* peer = findPeer(peer_id);
    if (peer == nullptr || !peer->ident.isSelfConsistent()) return false;
    uint8_t cbor[kMaxBody];
    const size_t cbor_len = encodeAppMessage(message, cbor, sizeof(cbor));
    if (cbor_len == 0) return false;
    out = Frame{};
    out.type = FrameType::Data;
    out.flags = kFlagEncrypted | kFlagAckRequest;
    out.ttl = config_.default_ttl;
    out.src = identity_.nodeId();
    out.dst = peer_id;
    if (!allocateSequence(out.seq)) return false;
    return sealAndQueue(out, cbor, cbor_len, false, &peer->ident, -1, payload_flags, message.id,
                        now_ms);
}

bool Engine::buildPosition(const Position& position, uint32_t msg_id, int8_t channel_index,
                           uint64_t now_ms, Frame& out) {
    AppMessage message;
    message.id = msg_id;
    message.kind = MessageKind::Position;
    message.sent_at_ms = position.timestamp_ms;
    message.has_position = true;
    message.position = position;
    if (channel_index >= 0) {
        if (buildChannelAppMessage(message, channel_index, now_ms, out)) return true;
    }
    // Fallback for trackers: a direct message to the best known infrastructure peer (a gateway
    // or repeater) fits easily, whereas a signed GroupMessage often exceeds the MTU.
    const NodeId* best = nullptr;
    NodeId best_id{};
    int best_rank = -1;
    for (size_t i = 0; i < peer_count_; ++i) {
        if (!peers_[i].used || !peers_[i].ident.isSelfConsistent()) continue;
        int rank = 0;
        if (peers_[i].cls == NodeClass::Gateway) rank = 3;
        else if (peers_[i].cls == NodeClass::Repeater) rank = 2;
        else if (peers_[i].cls == NodeClass::Client) rank = 1;
        if (rank > best_rank) {
            best_rank = rank;
            best_id = peers_[i].ident.node_id;
            best = &best_id;
        }
    }
    if (best == nullptr) return false;
    return sendAppDirect(*best, message, 0, now_ms, out);
}

bool Engine::buildTelemetry(const Telemetry& telemetry, uint64_t now_ms, Frame& out) {
    if (!started_) return false;
    AppMessage message;
    if (!randomId(message.id)) return false;
    message.kind = MessageKind::Telemetry;
    message.sent_at_ms = telemetry.timestamp_ms;
    message.has_telemetry = true;
    message.telemetry = telemetry;
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) {
        if (channels_[i].used && buildChannelAppMessage(message, (int)i, now_ms, out)) return true;
    }
    // Direct fallback to a known infrastructure peer.
    for (size_t i = 0; i < peer_count_; ++i) {
        if (!peers_[i].used || !peers_[i].ident.isSelfConsistent()) continue;
        if (peers_[i].cls != NodeClass::Gateway && peers_[i].cls != NodeClass::Repeater) continue;
        if (sendAppDirect(peers_[i].ident.node_id, message, 0, now_ms, out)) return true;
    }
    return false;
}

bool Engine::buildAck(const NodeId& to, const Ack& ack, uint64_t now_ms, Frame& out) {
    const PeerInfo* peer = findPeer(to);
    if (peer == nullptr || !peer->ident.isSelfConsistent()) return false;
    uint8_t plaintext[128];
    const size_t plaintext_len = encodeAck(ack, plaintext, sizeof(plaintext));
    if (plaintext_len == 0) return false;
    out = Frame{};
    out.type = FrameType::Ack;
    out.flags = kFlagEncrypted | kFlagPriority;  // ACKs never request ACKs
    out.ttl = config_.default_ttl;
    out.src = identity_.nodeId();
    out.dst = to;
    if (!allocateSequence(out.seq)) return false;
    uint8_t aad[kHeaderLen];
    out.aad(aad);
    const size_t body_len = identity_.sealDirectBody(
        rngGateThunk, &rng_gate_, peer->ident, ack.msg_id, kPayloadFlagIsAck, false, aad,
        plaintext, plaintext_len, out.body, sizeof(out.body));
    if (body_len == 0) {
        if (rng_gate_.failed) noteRngFault();
        return false;
    }
    out.body_len = (uint16_t)body_len;
    if (!queueTx(out, true, NodeId::zero(), now_ms)) return false;
    ++stats_.acks_sent;
    return true;
}

bool Engine::buildStoreOffer(const NodeId& to, uint64_t now_ms, Frame& out) {
    StoreOffer offer;
    offer.count = (uint8_t)store_.idsFor(to, offer.ids, 16);
    if (offer.count == 0) return false;
    uint8_t body[kMaxBody];
    const size_t body_len = encodeStoreOffer(offer, body, sizeof(body));
    if (body_len == 0) return false;
    out = Frame{};
    out.type = FrameType::StoreOffer;
    out.flags = kFlagPriority;
    out.ttl = config_.default_ttl;
    out.src = identity_.nodeId();
    out.dst = to;
    if (!allocateSequence(out.seq)) return false;
    std::memcpy(out.body, body, body_len);
    out.body_len = (uint16_t)body_len;
    return queueTx(out, true, NodeId::zero(), now_ms);
}

bool Engine::buildStoreWant(const NodeId& to, const StoreWant& want, uint64_t now_ms,
                            Frame& out) {
    uint8_t body[kMaxBody];
    const size_t body_len = encodeStoreWant(want, body, sizeof(body));
    if (body_len == 0) return false;
    out = Frame{};
    out.type = FrameType::StoreWant;
    out.flags = kFlagPriority;
    out.ttl = config_.default_ttl;
    out.src = identity_.nodeId();
    out.dst = to;
    if (!allocateSequence(out.seq)) return false;
    std::memcpy(out.body, body, body_len);
    out.body_len = (uint16_t)body_len;
    return queueTx(out, true, NodeId::zero(), now_ms);
}

bool Engine::originateFromApp(const uint8_t* frame_bytes, size_t len, uint64_t now_ms) {
    if (tx_blocked_) {
        ++stats_.dropped;
        return false;
    }
    Frame frame;
    if (!decodeFrame(frame_bytes, len, frame).ok()) return false;
    if (power_.critical && frame.type != FrameType::Announce) {
        // Match queueTx: critical battery permits announces only.
        ++stats_.dropped;
        return false;
    }
    // App-forwarded frames outrank relay copies: when the outbox is full, evict the oldest relay
    // copy to make room instead of dropping the app's frame (its window ACKs must keep flowing).
    if (outbox_.full()) {
        bool evicted = false;
        for (size_t i = 0; i < outbox_.size(); ++i) {
            if (outbox_.at(i).relay) {
                outbox_.removeAt(i);
                ++stats_.relay_evicted;
                evicted = true;
                break;
            }
        }
        if (!evicted) {
            ++stats_.dropped;
            return false;
        }
    }
    // This path intentionally does not call queueTx: consume the duty budget exactly once here.
    if (!transmitBudgetOk(len, now_ms)) return false;
    if (!outbox_.push(frame, true, NodeId::zero(), /*relay=*/false, /*app=*/true)) {
        ++stats_.dropped;
        return false;
    }
    ++stats_.app_tx_frames;
    if (isAckFrame(frame)) ++stats_.app_ack_tx_frames;
    stats_.app_tx_airtime_ms += loraAirtimeMs(*config_.profile, len);
    if (frame.type == FrameType::Resource) {
        resource_active_until_ms_ = now_ms + kResourceActiveWindowMs;
    }
    dedup_.checkAndInsert(frame.src, frame.seq, now_ms);
    ++stats_.tx_frames;
    return true;
}

void Engine::noteCompanionActivity(uint64_t now_ms) {
    companion_active_until_ms_ = now_ms + kCompanionActivityWindowMs;
}

void Engine::setCompanionLinkActive(bool active) { companion_link_active_ = active; }

// --- Periodic -------------------------------------------------------------------------------
void Engine::tick(uint64_t now_ms) {
    if (!started_) return;
    last_tick_ms_ = now_ms;
    const size_t before = store_.size();
    store_.prune(now_ms);
    if (store_.size() < before) stats_.store_expired += (uint32_t)(before - store_.size());
    if (now_ms >= next_announce_ms_) {
        Frame announce;
        buildAnnounce(now_ms, announce);
        scheduleNextAnnounce(now_ms, false);
    }
    if (now_ms >= next_telemetry_ms_) {
        Telemetry telemetry;
        telemetry.timestamp_ms = wallNow(now_ms);
        telemetry.has_uptime_s = true;
        telemetry.uptime_s = (uint32_t)((now_ms - boot_ms_) / 1000u);
        if (battery_.valid) {
            telemetry.has_battery_mv = true;
            telemetry.battery_mv = battery_.battery_mv;
            telemetry.has_battery_pct = true;
            telemetry.battery_pct = battery_.percent;
            if (battery_.solar_mv > 0) {
                telemetry.has_solar_mv = true;
                telemetry.solar_mv = battery_.solar_mv;
            }
        }
        telemetry.has_airtime_used_ms = true;
        telemetry.airtime_used_ms = stats_.airtime_ms;
        telemetry.has_rx_frames = true;
        telemetry.rx_frames = stats_.rx_frames;
        telemetry.has_tx_frames = true;
        telemetry.tx_frames = stats_.tx_frames;
        Frame frame;
        buildTelemetry(telemetry, now_ms, frame);
        next_telemetry_ms_ = now_ms + config_.telemetry_interval_ms;
    }
    pages_.prune(now_ms);
    tickPageServe(now_ms);
    if (now_ms - last_pages_save_ms_ >= 300000u) {
        last_pages_save_ms_ = now_ms;
        if (pages_.dirty()) pages_.save();
    }
    // Store offers: scan peers at most every 30 s to keep the loop cheap.
    if (config_.store_role && now_ms - last_offer_scan_ms_ >= 30000u) {
        last_offer_scan_ms_ = now_ms;
        for (size_t i = 0; i < peer_count_; ++i) {
            if (!peers_[i].used) continue;
            if (now_ms - peers_[i].last_heard_ms > kPeerExpiryMs) {
                peers_[i].used = false;
                continue;
            }
            maybeOfferTo(peers_[i].ident.node_id, false, now_ms);
        }
    }
}

void Engine::setWallTime(uint64_t unix_ms, uint64_t now_ms) {
    wall_base_unix_ms_ = unix_ms;
    wall_base_mono_ms_ = now_ms;
    wall_valid_ = true;
}

uint64_t Engine::wallNow(uint64_t now_ms) const {
    return wallOrBoot(wall_base_unix_ms_, wall_base_mono_ms_, wall_valid_, now_ms);
}

void Engine::setBattery(const BatteryReading& reading, uint64_t now_ms) {
    battery_ = reading;
    const bool has_solar = (config_.caps & kCapSolar) != 0;
    const bool is_repeater = config_.cls == NodeClass::Repeater ||
                             config_.cls == NodeClass::Gateway;
    const PowerPolicy previous = power_;
    power_ = evaluatePower(reading, has_solar, is_repeater);
    if (power_.critical && !previous.critical) {
        EngineEvent e;
        e.type = EventType::LowBattery;
        e.battery = reading;
        copyName(e.detail, sizeof(e.detail), "critical", 8);
        events_.push(e);
    } else if (power_.low_power && !previous.low_power) {
        EngineEvent e;
        e.type = EventType::LowBattery;
        e.battery = reading;
        copyName(e.detail, sizeof(e.detail), "low", 3);
        events_.push(e);
    }
    (void)now_ms;
}

void Engine::setGpsFix(const GpsFix& fix, uint64_t now_ms) {
    if (!fix.valid || !fix.has_position) return;
    if (!config_.position_sharing || !power_.position_sharing) return;
    const uint32_t interval = power_.low_power ? power_.tracker_sleep_ms : 300000u;
    if (last_gps_position_ms_ != 0 && now_ms - last_gps_position_ms_ < interval) return;
    // Find the first configured channel; positions are normally shared to a channel.
    int channel_index = -1;
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) {
        if (channels_[i].used) {
            channel_index = (int)i;
            break;
        }
    }
    if (channel_index < 0) return;
    Position position;
    position.lat_e7 = fix.lat_e7;
    position.lon_e7 = fix.lon_e7;
    position.has_alt = fix.has_alt;
    position.alt_m = fix.alt_m;
    position.has_accuracy = fix.has_accuracy;
    position.accuracy_m = fix.accuracy_m;
    position.has_speed = fix.has_speed;
    position.speed_cm_s = fix.speed_cm_s;
    position.has_heading = fix.has_heading;
    position.heading_deg = fix.heading_deg;
    position.timestamp_ms = wallNow(now_ms);
    uint32_t msg_id = 0;
    if (!randomId(msg_id)) return;
    Frame frame;
    if (buildPosition(position, msg_id, (int8_t)channel_index, now_ms, frame)) {
        last_gps_position_ms_ = now_ms;
    }
}

bool Engine::randomId(uint32_t& out) {
    uint8_t bytes[4];
    if (!secureRandom(rngGateThunk, &rng_gate_, bytes, sizeof(bytes))) {
        noteRngFault();
        return false;
    }
    const uint32_t v = readU32Be(bytes);
    out = v == 0 ? 1u : v;
    return true;
}

bool Engine::allocateSequence(uint32_t& out) {
    if (tx_blocked_) return false;
    if (storage_ == nullptr) {
        // RAM-only host configuration: no reserved slot exists to persist into.
        out = ++seq_;
        return true;
    }
    if (!sequence_available_ || !sequence_.allocate(out)) {
        if (storage_ != nullptr && sequence_.fault() == SequenceStore::Fault::Unavailable) {
            sequence_available_ = false;
            tx_blocked_ = true;
            pushError("sequence_unavailable");
        } else {
            pushError("sequence_write_failed");
        }
        return false;
    }
    seq_ = out;
    return true;
}

bool Engine::rngGateThunk(void* ctx, uint8_t* out, size_t len) {
    RngGate* gate = static_cast<RngGate*>(ctx);
    if (gate == nullptr) return false;
    if (gate->fn == nullptr) {
        gate->failed = true;
        return false;
    }
    if (!secureRandom(gate->fn, gate->ctx, out, len)) {
        gate->failed = true;
        return false;
    }
    return true;
}

void Engine::noteRngFault() {
    rng_gate_.failed = true;
    if (!rng_faulted_) {
        rng_faulted_ = true;
        tx_blocked_ = true;
        outbox_.clear();
        pushError("rng_failed");
    }
}

// --- Persistence ----------------------------------------------------------------------------
bool Engine::saveStore(uint64_t now_ms) {
    if (storage_ == nullptr) return false;
    if (store_epoch_ == 0xFFFFFFFFu) {
        // A wrapped epoch would let an old slot compare as newer; refuse rather than corrupt
        // the ordering invariant.
        pushError("store_epoch_exhausted");
        return false;
    }
    const uint32_t epoch = store_epoch_ + 1;
    const size_t len = store_.serializeSlot(save_scratch_, sizeof(save_scratch_), epoch);
    if (len == 0) {
        pushError("store_serialize_failed");
        return false;
    }
    const uint8_t slot = store_slot_valid_ ? (uint8_t)(store_slot_ ^ 1u) : 0u;
    if (!StoreQueue::slotNameValid(slot)) return false;
    if (!storage_->save(StoreQueue::kSlotName[slot], save_scratch_, len)) {
        pushError("store_write_failed");
        return false;
    }
    // Read-back verification: reload into the same scratch buffer and require a complete slot
    // with the epoch/count we intended to commit. The previously active slot is untouched, so a
    // failed verification simply leaves the old snapshot in force.
    size_t verify_len = 0;
    if (!storage_->load(StoreQueue::kSlotName[slot], save_scratch_, sizeof(save_scratch_),
                        verify_len) ||
        !StoreQueue::validateSlot(save_scratch_, verify_len, epoch,
                                  (uint32_t)store_.size())) {
        pushError("store_verify_failed");
        return false;
    }
    store_epoch_ = epoch;
    store_slot_ = slot;
    store_slot_valid_ = true;
    store_.clearDirty();
    last_store_save_ms_ = now_ms;
    // The legacy blob is read once for migration; retire it after a durable new snapshot.
    storage_->remove(StoreQueue::kLegacyName);
    return true;
}

void Engine::loadStore(uint64_t now_ms) {
    if (storage_ == nullptr) return;
    store_.clear();
    store_epoch_ = 0;
    store_slot_ = 0;
    store_slot_valid_ = false;

    uint8_t best_complete = 0;
    uint32_t best_complete_epoch = 0;
    bool have_complete = false;
    uint8_t best_partial = 0;
    uint32_t best_partial_epoch = 0;
    bool have_partial = false;

    for (uint8_t i = 0; i < StoreQueue::kSlotCount; ++i) {
        size_t len = 0;
        if (!storage_->load(StoreQueue::kSlotName[i], save_scratch_, sizeof(save_scratch_), len))
            continue;
        uint32_t epoch = 0;
        uint32_t count = 0;
        const StoreQueue::SlotState state =
            StoreQueue::inspectSlot(save_scratch_, len, epoch, count);
        if (state == StoreQueue::SlotState::Complete) {
            if (!have_complete || epoch > best_complete_epoch) {
                have_complete = true;
                best_complete = i;
                best_complete_epoch = epoch;
            }
        } else if (state == StoreQueue::SlotState::Partial) {
            if (!have_partial || epoch > best_partial_epoch) {
                have_partial = true;
                best_partial = i;
                best_partial_epoch = epoch;
            }
        }
    }

    // A committed snapshot always wins over a partial tail, regardless of epoch.
    if (have_complete) {
        size_t len = 0;
        if (storage_->load(StoreQueue::kSlotName[best_complete], save_scratch_,
                           sizeof(save_scratch_), len)) {
            const StoreQueue::SlotState state = store_.deserializeSlot(save_scratch_, len, now_ms);
            if (state != StoreQueue::SlotState::Invalid) {
                store_epoch_ = best_complete_epoch;
                store_slot_ = best_complete;
                store_slot_valid_ = true;
                return;
            }
        }
    }

    // Back-compat: a complete pre-ADR blob is preferable to a partial new-format snapshot. The
    // next successful save migrates it to a record slot and removes the legacy file.
    size_t legacy_len = 0;
    if (storage_->load(StoreQueue::kLegacyName, save_scratch_, sizeof(save_scratch_),
                       legacy_len) &&
        store_.deserialize(save_scratch_, legacy_len, now_ms)) {
        store_epoch_ = 0;
        store_slot_ = 0;
        store_slot_valid_ = false;
        return;
    }

    // Only an uncommitted prefix remains: retain what is complete and mark it dirty so the next
    // save republishes a full snapshot.
    if (have_partial) {
        size_t len = 0;
        if (storage_->load(StoreQueue::kSlotName[best_partial], save_scratch_,
                           sizeof(save_scratch_), len)) {
            const StoreQueue::SlotState state = store_.deserializeSlot(save_scratch_, len, now_ms);
            if (state != StoreQueue::SlotState::Invalid) {
                store_epoch_ = best_partial_epoch;
                store_slot_ = best_partial;
                store_slot_valid_ = true;
                return;
            }
        }
    }

    // Nothing recoverable: start empty.
    store_.clear();
    store_.clearDirty();
}

void Engine::loadStoreBuffer(const uint8_t* data, size_t len, uint64_t now_ms) {
    store_.deserialize(data, len, now_ms);
}

bool Engine::factoryReset(uint64_t now_ms) {
    bool seq_ok = true;
    if (storage_ == nullptr) {
        seq_ = 0;  // RAM-only: restart the in-memory counter
        sequence_available_ = true;
    } else {
        seq_ok = sequence_.factoryReset(1);
        sequence_available_ = seq_ok;
        seq_ = seq_ok ? sequence_.nextSeq() - 1u : 0u;
        if (!seq_ok) pushError("sequence_unavailable");
    }
    // Clear the store and remove every persisted snapshot, including the legacy blob. The next
    // successful save starts at epoch+1 in slot 0. Drop queued frames so no pre-reset sequence
    // can leak onto the air after the reset.
    outbox_.clear();
    clearPageCache(now_ms);
    dedup_.clear();
    std::memset(peers_, 0, sizeof(peers_));
    peer_count_ = 0;
    std::memset(offers_, 0, sizeof(offers_));
    offer_count_ = 0;
    std::memset(app_dedup_, 0, sizeof(app_dedup_));
    app_dedup_head_ = 0;
    store_.clear();
    store_.clearDirty();
    // Keep the prior epoch as the starting point for the next snapshot: even if a remove fails,
    // the next save gets epoch+1 and therefore still wins over any stale slot on boot.
    store_slot_ = 0;
    store_slot_valid_ = false;
    if (storage_ != nullptr) {
        for (uint8_t i = 0; i < StoreQueue::kSlotCount; ++i) storage_->remove(StoreQueue::kSlotName[i]);
        storage_->remove(StoreQueue::kLegacyName);
    }
    last_store_save_ms_ = now_ms;
    tx_blocked_ = rng_faulted_ || !sequence_available_;
    return seq_ok;
}

// --- Companion helpers ----------------------------------------------------------------------
void Engine::fillHelloAck(CompanionMsg& msg) const {
    msg.type = CompanionType::HelloAck;
    msg.proto = kProtoVersion;
    copyName(msg.fw_version, sizeof(msg.fw_version), OM_FW_VERSION, std::strlen(OM_FW_VERSION));
    msg.node_id = identity_.nodeId();
    msg.max_frame = (uint16_t)kMtu;
    msg.caps = config_.caps;
    copyName(msg.region, sizeof(msg.region), config_.region->name,
             std::strlen(config_.region->name));
    copyName(msg.profile, sizeof(msg.profile), config_.profile->name,
             std::strlen(config_.profile->name));
}

void Engine::fillConfig(CompanionMsg& msg) const {
    msg.type = CompanionType::Config;
    msg.entry_count = 0;
    auto add = [&](const char* k, const char* v) {
        if (msg.entry_count >= kCompanionMaxEntries) return;
        copyName(msg.entries[msg.entry_count].key, sizeof(msg.entries[0].key), k,
                 std::strlen(k));
        copyName(msg.entries[msg.entry_count].value, sizeof(msg.entries[0].value), v,
                 std::strlen(v));
        ++msg.entry_count;
    };
    add("node.name", config_.name);
    add("node.class", nodeClassName(config_.cls));
    add("radio.region", config_.region->name);
    add("radio.profile", config_.profile->name);
    char tmp[16];
    u64ToText((uint64_t)(int64_t)config_.tx_power_dbm, tmp, sizeof(tmp));
    add("radio.tx_power", tmp);
    u64ToText(config_.default_ttl, tmp, sizeof(tmp));
    add("mesh.ttl", tmp);
    add("mesh.store", config_.store_role ? "1" : "0");
    add("mesh.relay", config_.relay_role ? "1" : "0");
    add("ui.led", config_.ui_led ? "1" : "0");
    add("ui.sound", config_.ui_sound ? "1" : "0");
    add("ui.quiet", config_.ui_quiet ? "1" : "0");
    add("ui.heartbeat", config_.ui_heartbeat ? "1" : "0");
    u64ToText(config_.announce_interval_ms / 1000u, tmp, sizeof(tmp));
    add("mesh.announce_interval", tmp);
    char signed_tmp[16];
    u64ToText((uint64_t)(int64_t)config_.duty_override_pct, signed_tmp, sizeof(signed_tmp));
    add("radio.duty_override", signed_tmp);
    u64ToText(config_.frequency_override_khz, tmp, sizeof(tmp));
    add("radio.frequency", tmp);
    add("pages.cache", config_.pages_cache ? "1" : "0");
    u64ToText(config_.pages_max_bytes, tmp, sizeof(tmp));
    add("pages.max_bytes", tmp);
    u64ToText(config_.pages_ttl_seconds, tmp, sizeof(tmp));
    add("pages.ttl", tmp);
}

void Engine::fillStats(CompanionMsg& msg) const {
    msg.type = CompanionType::Stats;
    msg.entry_count = 0;
    auto add = [&](const char* k, uint64_t v) {
        if (msg.entry_count >= kCompanionMaxEntries) return;
        copyName(msg.entries[msg.entry_count].key, sizeof(msg.entries[0].key), k,
                 std::strlen(k));
        u64ToText(v, msg.entries[msg.entry_count].value, sizeof(msg.entries[0].value));
        ++msg.entry_count;
    };
    add("rx_frames", stats_.rx_frames);
    add("tx_frames", stats_.tx_frames);
    add("relayed", stats_.relayed);
    add("dedup_drops", stats_.duplicates);
    add("decrypt_errors", stats_.decrypt_errors);
    add("store_count", store_.size());
    add("airtime_ms", stats_.airtime_ms);
    add("uptime_s", (uint64_t)((last_tick_ms_ > boot_ms_) ? (last_tick_ms_ - boot_ms_) / 1000 : 0));
    add("override_active", override_active_ ? 1 : 0);
    add("duty_pct", (uint64_t)(int64_t)effectiveDutyPctValue());
    add("tx_power_dbm", (uint64_t)(int64_t)config_.tx_power_dbm);
    add("frequency_khz", (uint64_t)effectiveFrequencyKhzValue());
    add("pages_blocks", (uint64_t)pages_.entries());
    add("pages_bytes", (uint64_t)pages_.usedBytes());
    add("pages_served", (uint64_t)pages_.stats().requests_served);
    add("pages_evictions", (uint64_t)pages_.stats().evictions);
}

// --- Config ---------------------------------------------------------------------------------
bool Engine::applyConfig(const char* key, const char* value) {
    if (key == nullptr || value == nullptr) return false;
    auto eq = [](const char* a, const char* b) { return std::strcmp(a, b) == 0; };
    bool accepted = false;
    bool policy_changed = false;

    if (eq(key, "node.name")) {
        copyName(config_.name, sizeof(config_.name), value, std::strlen(value));
        config_.name_len = (uint8_t)std::strlen(config_.name);
        accepted = true;
    } else if (eq(key, "node.class")) {
        NodeClass cls;
        if (!parseNodeClass((const uint8_t*)value, std::strlen(value), cls)) return false;
        config_.cls = cls;
        accepted = true;
    } else if (eq(key, "radio.region")) {
        const Region* region = regionByName(value);
        if (region == nullptr) return false;
        config_.region = region;
        // A profile that is legal in the old region may exceed the new region's max bandwidth
        // (e.g. SHORT_TURBO 500 kHz -> EU868 250 kHz). Fall back to a safe preset with a visible
        // Config reply rather than silently running an illegal bandwidth.
        if (!profileFitsRegion(*config_.profile, *config_.region)) {
            config_.profile = (config_.region == &kRegionEu433) ? &kLongFast : &kMediumFast;
        }
        policy_changed = true;
        accepted = true;
    } else if (eq(key, "radio.profile")) {
        const LoraProfile* profile = profileByName(value);
        if (profile == nullptr) return false;
        // Reject instead of clamping: a 500 kHz preset must never run in a 250 kHz region.
        if (!profileFitsRegion(*profile, *config_.region)) return false;
        config_.profile = profile;
        accepted = true;
    } else if (eq(key, "radio.tx_power")) {
        const long v = std::strtol(value, nullptr, 10);
        // Store the request; effectivePowerDbm() applies the legal-region ceiling unless the
        // override is active, and always the board PA cap.
        config_.power_override_dbm = (int8_t)(v < -9 ? -9 : (v > 30 ? 30 : v));
        policy_changed = true;
        accepted = true;
    } else if (eq(key, "radio.duty_override")) {
        const long v = std::strtol(value, nullptr, 10);
        if (v < -1 || v > 100) return false;
        config_.duty_override_pct = (int16_t)v;
        policy_changed = true;
        accepted = true;
    } else if (eq(key, "radio.frequency")) {
        const long v = std::strtol(value, nullptr, 10);
        if (v < 0 || (uint32_t)v > 1000000000L) return false;
        if (v == 0) {
            config_.frequency_override_khz = 0;  // clear override, back to region centre
        } else {
            if (!validateFrequencyKhz((uint32_t)v)) return false;  // out of radio range
            config_.frequency_override_khz = (uint32_t)v;
        }
        policy_changed = true;
        accepted = true;
    } else if (eq(key, "mesh.ttl")) {
        const long v = std::strtol(value, nullptr, 10);
        if (v < 1 || v > 15) return false;
        config_.default_ttl = (uint8_t)v;
        accepted = true;
    } else if (eq(key, "mesh.store")) {
        const bool on = std::strcmp(value, "1") == 0;
        config_.store_role = on;
        if (on) config_.caps |= kCapStore;
        else config_.caps &= (uint16_t)~kCapStore;
        accepted = true;
    } else if (eq(key, "mesh.relay")) {
        // Managed flooding: turning relaying off removes the node from the relay set and clears
        // the announce caps bit. Companion-attached radios may do this to spend their airtime
        // budget on app traffic instead of relaying frames (see COMPANION-API.md).
        const bool on = std::strcmp(value, "1") == 0;
        config_.relay_role = on;
        if (on) config_.caps |= kCapRelay;
        else config_.caps &= (uint16_t)~kCapRelay;
        accepted = true;
    } else if (eq(key, "mesh.store_capacity")) {
        accepted = true;  // compile-time capacity (OM_STORE_CAPACITY); accepted but not resized
    } else if (eq(key, "mesh.announce_interval")) {
        const long v = std::strtol(value, nullptr, 10);
        if (v < 300) return false;  // 5 min floor
        config_.announce_interval_ms = (uint32_t)v * 1000u;
        accepted = true;
    } else if (eq(key, "mesh.position_sharing")) {
        config_.position_sharing = std::strcmp(value, "1") == 0;
        accepted = true;
    } else if (eq(key, "gps.enabled")) {
        const bool on = std::strcmp(value, "1") == 0;
        if (on) config_.caps |= kCapGps;
        else config_.caps &= (uint16_t)~kCapGps;
        accepted = true;
    } else if (eq(key, "ui.led")) {
        config_.ui_led = std::strcmp(value, "1") == 0;
        accepted = true;
    } else if (eq(key, "ui.sound")) {
        config_.ui_sound = std::strcmp(value, "1") == 0;
        accepted = true;
    } else if (eq(key, "ui.quiet")) {
        config_.ui_quiet = std::strcmp(value, "1") == 0;
        accepted = true;
    } else if (eq(key, "ui.heartbeat")) {
        config_.ui_heartbeat = std::strcmp(value, "1") == 0;
        accepted = true;
    } else if (eq(key, "pages.cache")) {
        const bool on = std::strcmp(value, "1") == 0;
        if (on && !kPageCacheCompiledIn) return false;  // this build/board has no page cache
        config_.pages_cache = on;
        // A zero quota cannot hold a page; enabling restores the compiled default rather than
        // reporting an enabled cache that would silently store nothing.
        if (on && config_.pages_max_bytes == 0) {
            config_.pages_max_bytes = (uint32_t)OM_PAGE_CACHE_BYTES;
        }
        accepted = true;
    } else if (eq(key, "pages.max_bytes")) {
        const long v = std::strtol(value, nullptr, 10);
        if (v < 0) return false;
        if ((uint32_t)OM_PAGE_CACHE_BYTES > 0 && v > (long)OM_PAGE_CACHE_BYTES) return false;
        uint32_t bytes = (uint32_t)v;
        if (bytes > 0 && bytes < (uint32_t)kPageSlotBytes) bytes = (uint32_t)kPageSlotBytes;
        config_.pages_max_bytes = bytes;
        if (bytes == 0) config_.pages_cache = false;  // a zero quota means no cache
        accepted = true;
    } else if (eq(key, "pages.ttl")) {
        const long v = std::strtol(value, nullptr, 10);
        // Seconds. 0 disables age-based expiry; the upper bound keeps the 32-bit ms conversion
        // sane (365 days). LRU still bounds the cache when TTL is 0.
        if (v < 0 || v > 31536000L) return false;
        config_.pages_ttl_seconds = (uint32_t)v;
        accepted = true;
    }
    if (!accepted) return false;
    if (policy_changed) recomputeRegulatoryPolicy();
    if (key[0] == 'p' && std::strncmp(key, "pages.", 6) == 0) {
        pages_.configure(config_.pages_cache, config_.pages_max_bytes,
                         config_.pages_ttl_seconds * 1000u, 0);
        if (!config_.pages_cache) {
            // Turning the cache off stops ingest and serving; it is not an erase. Abort any
            // in-flight page response/reassembly and persist dirty metadata so a reboot sees a
            // consistent quota.
            serve_ = PageServeState{};
            assembly_ = PageAssemblyState{};
            pages_.save();
        }
    }
    persistConfig();
    return true;
}

// --- Regulatory policy ----------------------------------------------------------------------
void Engine::recomputeRegulatoryPolicy() {
    const bool active = overrideExceedsLegal(*config_.region, config_.duty_override_pct,
                                             config_.frequency_override_khz);
    override_active_ = active;
    config_.tx_power_dbm = effectivePowerDbm(*config_.region, config_.hardware_max_power_dbm,
                                             config_.power_override_dbm, active);
    budget_.configure(*config_.region, config_.duty_override_pct, true);
    if (active && !override_warned_) {
        // Short machine-readable marker; the full warning text is exposed via overrideWarning()
        // and logged by the board HAL/serial console.
        override_warned_ = true;
        EngineEvent e;
        e.type = EventType::Error;
        copyName(e.detail, sizeof(e.detail), "regulatory_override_active", 26);
        events_.push(e);
    } else if (!active) {
        override_warned_ = false;
    }
}

bool Engine::persistConfig() {
    if (storage_ == nullptr) return false;
    uint8_t buf[112];
    std::memset(buf, 0, sizeof(buf));
    size_t off = 0;
    buf[off++] = 'O';
    buf[off++] = 'M';
    buf[off++] = 'C';
    // v5 adds the opt-in page-cache settings (pages.cache/max_bytes/ttl) after the v4 UI flags.
    // v2-v4 blobs still load and keep the board/bootstrap defaults for the missing keys.
    buf[off++] = 5;
    auto putName = [&](const char* name, size_t max_len) {
        const size_t n = name != nullptr ? std::strlen(name) : 0;
        const size_t take = n < max_len ? n : max_len - 1;
        std::memcpy(buf + off, name != nullptr ? name : "", take);
        off += max_len;
    };
    putName(config_.region->name, 16);
    putName(config_.profile->name, 16);
    putName(config_.name, 33);
    buf[off++] = config_.name_len;
    buf[off++] = (uint8_t)config_.cls;
    buf[off++] = config_.store_role ? 1 : 0;
    buf[off++] = config_.position_sharing ? 1 : 0;
    buf[off++] = (config_.caps & kCapGps) != 0 ? 1 : 0;
    buf[off++] = config_.default_ttl;
    writeU32Be(buf + off, config_.announce_interval_ms);
    off += 4;
    writeU16Be(buf + off, (uint16_t)(int16_t)config_.duty_override_pct);
    off += 2;
    buf[off++] = (uint8_t)(int8_t)config_.power_override_dbm;
    writeU32Be(buf + off, config_.frequency_override_khz);
    off += 4;
    buf[off++] = config_.relay_role ? 1 : 0;
    uint8_t ui_flags = 0;
    if (config_.ui_led) ui_flags |= 1u << 0;
    if (config_.ui_sound) ui_flags |= 1u << 1;
    if (config_.ui_quiet) ui_flags |= 1u << 2;
    if (config_.ui_heartbeat) ui_flags |= 1u << 3;
    buf[off++] = ui_flags;
    // v5: page cache (opt-in, default off).
    buf[off++] = config_.pages_cache ? 1 : 0;
    writeU32Be(buf + off, config_.pages_max_bytes);
    off += 4;
    writeU32Be(buf + off, config_.pages_ttl_seconds);
    off += 4;
    writeU32Be(buf + off, crc32(buf, off));
    off += 4;
    return storage_->save(configFileName(), buf, off);
}

void Engine::loadPersistedConfig() {
    if (storage_ == nullptr) return;
    uint8_t buf[112];
    size_t len = 0;
    if (!storage_->load(configFileName(), buf, sizeof(buf), len) || len < 80) return;
    if (buf[0] != 'O' || buf[1] != 'M' || buf[2] != 'C') return;
    const uint8_t version = buf[3];
    if (version < 2 || version > 5) return;
    const size_t min_len =
        version >= 5 ? 101 : (version == 4 ? 92 : (version == 3 ? 91 : 90));
    if (len < min_len) return;
    const uint32_t expected_crc = readU32Be(buf + len - 4);
    if (crc32(buf, len - 4) != expected_crc) return;
    size_t off = 4;
    const Region* region = regionByName((const char*)(buf + off));
    off += 16;
    const LoraProfile* profile = profileByName((const char*)(buf + off));
    off += 16;
    char name[33];
    std::memcpy(name, buf + off, 32);
    name[32] = '\0';
    off += 33;
    const uint8_t name_len = buf[off++];
    const NodeClass cls = (NodeClass)buf[off++];
    config_.store_role = buf[off++] != 0;
    config_.position_sharing = buf[off++] != 0;
    const bool gps = buf[off++] != 0;
    config_.default_ttl = buf[off++];
    config_.announce_interval_ms = readU32Be(buf + off);
    off += 4;
    config_.duty_override_pct = (int16_t)readU16Be(buf + off);
    off += 2;
    config_.power_override_dbm = (int8_t)buf[off++];
    config_.frequency_override_khz = readU32Be(buf + off);
    off += 4;
    if (version >= 3 && off < len - 4) {
        config_.relay_role = buf[off++] != 0;
        if (config_.relay_role) config_.caps |= kCapRelay;
        else config_.caps &= (uint16_t)~kCapRelay;
    }
    if (version >= 4 && off < len - 4) {
        const uint8_t ui_flags = buf[off++];
        config_.ui_led = (ui_flags & (1u << 0)) != 0;
        config_.ui_sound = (ui_flags & (1u << 1)) != 0;
        config_.ui_quiet = (ui_flags & (1u << 2)) != 0;
        config_.ui_heartbeat = (ui_flags & (1u << 3)) != 0;
    }
    if (version >= 5 && off + 9 <= len - 4) {
        config_.pages_cache = buf[off++] != 0;
        config_.pages_max_bytes = readU32Be(buf + off);
        off += 4;
        config_.pages_ttl_seconds = readU32Be(buf + off);
        off += 4;
    }
    // Validate/clamp persisted page-cache values; a corrupt or older file can never enlarge the
    // compiled cache or make a disabled cache serve.
    if (config_.pages_max_bytes > (uint32_t)OM_PAGE_CACHE_BYTES) {
        config_.pages_max_bytes = (uint32_t)OM_PAGE_CACHE_BYTES;
    }
    if (config_.pages_max_bytes > 0 && config_.pages_max_bytes < (uint32_t)kPageSlotBytes) {
        config_.pages_max_bytes = (uint32_t)kPageSlotBytes;
    }
    if (!kPageCacheCompiledIn) {
        config_.pages_cache = false;
        config_.pages_max_bytes = 0;
    }
    if (config_.pages_ttl_seconds > 31536000u) config_.pages_ttl_seconds = 31536000u;
    if (region != nullptr) config_.region = region;
    if (profile != nullptr && profileFitsRegion(*profile, *config_.region)) {
        config_.profile = profile;
    } else if (!profileFitsRegion(*config_.profile, *config_.region)) {
        config_.profile = (config_.region == &kRegionEu433) ? &kLongFast : &kMediumFast;
    }
    if (name_len < sizeof(config_.name)) {
        std::memcpy(config_.name, name, name_len);
        config_.name[name_len] = '\0';
        config_.name_len = name_len;
    }
    if ((uint8_t)cls <= (uint8_t)NodeClass::Tracker) config_.cls = cls;
    if (gps) config_.caps |= kCapGps;
    else config_.caps &= (uint16_t)~kCapGps;
    if (config_.store_role) config_.caps |= kCapStore;
    else config_.caps &= (uint16_t)~kCapStore;
    recomputeRegulatoryPolicy();
    pages_.configure(config_.pages_cache, config_.pages_max_bytes,
                     config_.pages_ttl_seconds * 1000u, 0);
}

void Engine::setChannel(const char* name, const uint8_t psk[32], bool public_channel) {
    if (name == nullptr) return;
    const size_t name_len = std::strlen(name);
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) {
        if (channels_[i].used && std::strncmp(channels_[i].name, name, sizeof(channels_[i].name)) == 0) {
            // Update the PSK in place. A local public marking is sticky: a later re-key does not
            // silently turn a private channel public, and an unmarked update does not demote one.
            std::memcpy(channels_[i].psk, psk, 32);
            channels_[i].public_channel = channels_[i].public_channel || public_channel;
            ChannelKey key;
            ChannelKey::derive(channels_[i].psk, channels_[i].name, channels_[i].name_len, key);
            channels_[i].id = key.id;
            return;
        }
    }
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) {
        if (!channels_[i].used) {
            channels_[i].used = true;
            channels_[i].public_channel = public_channel;
            copyName(channels_[i].name, sizeof(channels_[i].name), name, name_len);
            channels_[i].name_len = (uint8_t)std::strlen(channels_[i].name);
            std::memcpy(channels_[i].psk, psk, 32);
            ChannelKey key;
            ChannelKey::derive(channels_[i].psk, channels_[i].name, channels_[i].name_len, key);
            channels_[i].id = key.id;
            config_.accept_channels = true;
            return;
        }
    }
}

void Engine::clearChannels() {
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) channels_[i] = ChannelConfig{};
}

int Engine::channelIndex(const NodeId& id) const {
    for (size_t i = 0; i < OM_CHANNEL_CAPACITY; ++i) {
        if (channels_[i].used && channels_[i].id == id) return (int)i;
    }
    return -1;
}

bool Engine::channelIsValid(int index) const {
    return index >= 0 && index < (int)OM_CHANNEL_CAPACITY && channels_[index].used;
}

bool Engine::channelIsPublic(int index) const {
    return channelIsValid(index) && channels_[index].public_channel;
}

// --- v0.9 page cache and flow C -------------------------------------------------------------
bool Engine::savePages(uint64_t now_ms) {
    (void)now_ms;
    last_pages_save_ms_ = now_ms;
    return !pages_.dirty() || pages_.save();
}

bool Engine::clearPageCache(uint64_t now_ms) {
    last_pages_save_ms_ = now_ms;
    serve_ = PageServeState{};
    assembly_ = PageAssemblyState{};
    return pages_.clear();
}

void Engine::maybeBeginPageAssembly(const Frame& frame, const ResourceManifest& manifest,
                                    int channel_index, uint64_t now_ms) {
    if (!pages_.enabled() || !channelIsPublic(channel_index)) return;
    if (manifest.kind != ResourceKind::Attachment) return;
    char mime[49];
    const size_t mime_len = manifest.mime_len < sizeof(mime) - 1 ? manifest.mime_len
                                                                  : sizeof(mime) - 1;
    std::memcpy(mime, manifest.mime, mime_len);
    mime[mime_len] = '\0';
    const bool is_manifest = std::strcmp(mime, kPageMimeManifest) == 0;
    if (!is_manifest && std::strcmp(mime, kPageMimePage) != 0) return;
    if (manifest.total_len == 0 || manifest.total_len > kPageBlobBytes) return;
    if (manifest.chunk_bytes == 0 || manifest.chunk_bytes > kMaxBody - 11) return;
    if (manifest.chunk_count == 0 || manifest.chunk_count > kPageServeMaxChunks) return;
    const size_t expected = (manifest.total_len + manifest.chunk_bytes - 1) /
                            manifest.chunk_bytes;
    if (expected != manifest.chunk_count) return;
    if (assembly_.active && assembly_.src == frame.src && assembly_.res_id == manifest.res_id &&
        assembly_.channel_index == channel_index) {
        return;  // duplicate manifest for the transfer already being assembled
    }
    assembly_ = PageAssemblyState{};
    assembly_.active = true;
    assembly_.src = frame.src;
    assembly_.channel_index = channel_index;
    assembly_.res_id = manifest.res_id;
    assembly_.msg_id = manifest.msg_id;
    assembly_.total_len = (uint16_t)manifest.total_len;
    assembly_.chunk_bytes = manifest.chunk_bytes;
    assembly_.chunk_count = manifest.chunk_count;
    std::memcpy(assembly_.sha256, manifest.sha256, 32);
    assembly_.is_manifest = is_manifest;
    assembly_.started_ms = now_ms;
}

void Engine::sendPageWindowAck(AckKind kind, bool complete, uint64_t now_ms) {
    if (!assembly_.active) return;
    Ack ack;
    ack.kind = kind;
    ack.msg_id = assembly_.msg_id;
    ack.has_res_id = true;
    ack.res_id = assembly_.res_id;
    ack.timestamp_ms = wallNow(now_ms);
    if (!complete) {
        uint16_t next = assembly_.chunk_count;
        for (uint16_t i = 0; i < assembly_.chunk_count; ++i) {
            if ((assembly_.received_mask & (1u << i)) == 0) {
                next = i;
                break;
            }
        }
        uint32_t bitmap = 0;
        for (uint16_t bit = 0; bit < 32; ++bit) {
            const uint32_t idx = (uint32_t)next + 1u + bit;
            if (idx < assembly_.chunk_count &&
                (assembly_.received_mask & (1u << idx)) != 0) {
                bitmap |= 1u << bit;
            }
        }
        ack.has_next_expected = true;
        ack.next_expected = next;
        ack.has_bitmap = true;
        ack.bitmap = bitmap;
    }
    Frame frame;
    buildAck(assembly_.src, ack, now_ms, frame);
}

void Engine::handlePageChunk(const Frame& frame, int channel_index, uint64_t now_ms) {
    if (!assembly_.active || assembly_.channel_index != channel_index) return;
    if (!(assembly_.src == frame.src)) return;
    if (frame.body_len < 11) return;
    if (frame.body[0] != 0) return;  // payload_flags MUST be zero for resource chunks
    const uint32_t res_id = readU32Be(frame.body + 5);
    if (res_id != assembly_.res_id) return;
    const uint16_t index = readU16Be(frame.body + 9);
    if (index >= assembly_.chunk_count) return;
    const size_t offset = (size_t)index * assembly_.chunk_bytes;
    if (offset >= assembly_.total_len) return;
    size_t slice_len = assembly_.total_len - offset;
    if (slice_len > assembly_.chunk_bytes) slice_len = assembly_.chunk_bytes;
    if (frame.body_len != 11 + slice_len) return;
    const uint32_t bit = 1u << index;
    if ((assembly_.received_mask & bit) != 0) return;  // duplicate chunk
    std::memcpy(assembly_.blob + offset, frame.body + 11, slice_len);
    assembly_.received_mask |= bit;
    ++assembly_.received_count;
    ++assembly_.since_ack;
    if (assembly_.received_count == assembly_.chunk_count) {
        completePageAssembly(now_ms);
    } else if (assembly_.since_ack >= 8) {
        assembly_.since_ack = 0;
        sendPageWindowAck(AckKind::ResourceWindow, false, now_ms);
    }
}

void Engine::completePageAssembly(uint64_t now_ms) {
    if (!assembly_.active) return;
    uint8_t digest[32];
    om_sha256(assembly_.blob, assembly_.total_len, digest);
    if (std::memcmp(digest, assembly_.sha256, 32) != 0) {
        ++stats_.malformed;
        assembly_ = PageAssemblyState{};
        return;
    }
    ChannelKey channel;
    if (!channelIsValid(assembly_.channel_index) ||
        !ChannelKey::derive(channels_[assembly_.channel_index].psk,
                            channels_[assembly_.channel_index].name,
                            channels_[assembly_.channel_index].name_len, channel)) {
        assembly_ = PageAssemblyState{};
        return;
    }
    uint8_t* plaintext = page_plain_;
    size_t plaintext_len = 0;
    if (!openResourceBlob(channel.key, assembly_.res_id, assembly_.msg_id, assembly_.total_len,
                          assembly_.chunk_bytes, assembly_.blob, assembly_.total_len, plaintext,
                          kPageSlotBytes, plaintext_len)) {
        ++stats_.decrypt_errors;
        assembly_ = PageAssemblyState{};
        return;
    }
    bool stored = false;
    if (assembly_.is_manifest) {
        PageManifestInfo info;
        if (verifyPageManifest(identity_, plaintext, plaintext_len, info)) {
            stored = pages_.putManifest(info.site, plaintext, plaintext_len,
                                        /*public_content=*/true, info.version, now_ms);
        }
    } else {
        PageBlockId id;
        om_sha256(plaintext, plaintext_len, id.b);
        stored = pages_.putBlock(id, plaintext, plaintext_len, /*public_content=*/true, now_ms);
    }
    if (stored) sendPageWindowAck(AckKind::ResourceComplete, true, now_ms);
    assembly_ = PageAssemblyState{};
}

void Engine::startPageServe(const NodeId& peer, const PageCacheReply& reply, uint64_t now_ms) {
    (void)now_ms;
    if (!pages_.enabled() || serve_.active || !reply.hit || reply.data == nullptr ||
        reply.len == 0 || reply.len > kPageSlotBytes) {
        return;
    }
    const PeerInfo* info = findPeer(peer);
    if (info == nullptr || !info->ident.isSelfConsistent()) return;
    uint8_t dm_key[32];
    if (!identity_.dmKey(info->ident, dm_key)) return;
    const uint16_t chunk_bytes = 180;
    const size_t total_len = 1 + kSealOverhead + reply.len;
    const uint16_t chunk_count = (uint16_t)((total_len + chunk_bytes - 1) / chunk_bytes);
    if (chunk_count == 0 || chunk_count > kPageServeMaxChunks) return;
    serve_ = PageServeState{};
    serve_.peer = peer;
    serve_.peer_ident = info->ident;
    if (!randomId(serve_.msg_id) || !randomId(serve_.res_id)) {
        serve_ = PageServeState{};
        return;
    }
    serve_.total_len = (uint16_t)total_len;
    serve_.chunk_bytes = chunk_bytes;
    serve_.chunk_count = chunk_count;
    serve_.is_manifest = reply.mime == PageMime::ManifestCbor;
    const size_t sealed = sealResourceBlob(rngGateThunk, &rng_gate_, dm_key, serve_.res_id,
                                           serve_.msg_id, serve_.total_len, serve_.chunk_bytes,
                                           reply.data, reply.len, serve_.blob,
                                           sizeof(serve_.blob));
    secureWipe(dm_key, sizeof(dm_key));
    if (rng_gate_.failed) noteRngFault();
    if (sealed != serve_.total_len) {
        serve_ = PageServeState{};
        return;
    }
    ResourceManifest manifest;
    manifest.res_id = serve_.res_id;
    manifest.msg_id = serve_.msg_id;
    manifest.kind = ResourceKind::Attachment;
    const char* mime = serve_.is_manifest ? kPageMimeManifest : kPageMimePage;
    const size_t mime_len = std::strlen(mime);
    std::memcpy(manifest.mime, mime, mime_len);
    manifest.mime_len = (uint8_t)mime_len;
    manifest.total_len = serve_.total_len;
    manifest.chunk_bytes = serve_.chunk_bytes;
    manifest.chunk_count = serve_.chunk_count;
    om_sha256(serve_.blob, serve_.total_len, manifest.sha256);
    const size_t manifest_len = encodeResourceManifest(manifest, serve_.manifest,
                                                        sizeof(serve_.manifest));
    if (manifest_len == 0) {
        serve_ = PageServeState{};
        return;
    }
    serve_.manifest_len = (uint16_t)manifest_len;
    serve_.active = true;
    serve_.started_ms = now_ms;
    serve_.last_progress_ms = now_ms;
}

void Engine::handlePageServeAck(const NodeId& from, const Ack& ack, uint64_t now_ms) {
    if (!serve_.active) return;
    if (!(serve_.peer == from)) return;
    const bool has_res = ack.has_res_id && ack.res_id == serve_.res_id;
    if (!has_res || ack.msg_id != serve_.msg_id) return;
    if (ack.kind == AckKind::ResourceComplete) {
        serve_ = PageServeState{};
        return;
    }
    if (ack.kind != AckKind::ResourceWindow || !ack.has_next_expected || !ack.has_bitmap) return;
    const uint32_t before = serve_.acked_mask;
    uint32_t acked = 0;
    for (uint16_t i = 0; i < serve_.chunk_count; ++i) {
        if (i < ack.next_expected) acked |= 1u << i;
    }
    for (uint16_t bit = 0; bit < 32; ++bit) {
        const uint32_t idx = (uint32_t)ack.next_expected + 1u + bit;
        if (idx < serve_.chunk_count && (ack.bitmap & (1u << bit)) != 0) acked |= 1u << idx;
    }
    serve_.acked_mask |= acked;
    if (serve_.acked_mask != before) {
        serve_.last_progress_ms = now_ms;
        serve_.retries = 0;
    }
    const uint32_t all = (1u << serve_.chunk_count) - 1u;
    if ((serve_.acked_mask & all) == all) serve_ = PageServeState{};
}

void Engine::tickPageServe(uint64_t now_ms) {
    if (!serve_.active) return;
    if (now_ms - serve_.started_ms > 180000u) {
        serve_ = PageServeState{};  // bounded best-effort transfer
        return;
    }
    // Phone-first policy: never spend airtime on a background page response while a companion
    // link is attached or has just been active. It resumes when the app is quiet.
    if (companion_link_active_ || companionActive(now_ms)) return;
    if (!serve_.manifest_sent) {
        Frame frame;
        frame.type = FrameType::Data;
        frame.flags = kFlagEncrypted;
        frame.ttl = config_.default_ttl;
        frame.src = identity_.nodeId();
        frame.dst = serve_.peer;
        if (!allocateSequence(frame.seq)) {
            serve_ = PageServeState{};
            return;
        }
        uint8_t aad[kHeaderLen];
        frame.aad(aad);
        const size_t body_len = identity_.sealDirectBody(
            rngGateThunk, &rng_gate_, serve_.peer_ident, serve_.msg_id,
            kPayloadFlagIsManifest, false, aad, serve_.manifest, serve_.manifest_len, frame.body,
            sizeof(frame.body));
        if (body_len == 0) {
            if (rng_gate_.failed) noteRngFault();
            serve_ = PageServeState{};
            return;
        }
        frame.body_len = (uint16_t)body_len;
        if (queueTx(frame, true, NodeId::zero(), now_ms)) {
            serve_.manifest_sent = true;
            serve_.last_batch_ms = now_ms;
            serve_.last_progress_ms = now_ms;
        }
        return;
    }
    if (now_ms - serve_.last_batch_ms < 1000u) return;

    const uint32_t all = (1u << serve_.chunk_count) - 1u;
    uint16_t release[kPageServeMaxChunks];
    size_t release_count = 0;
    for (uint16_t i = 0; i < serve_.chunk_count && release_count < 2; ++i) {
        if ((serve_.sent_mask & (1u << i)) == 0) release[release_count++] = i;
    }
    if (release_count == 0) {
        if (now_ms - serve_.last_progress_ms < 3000u) return;
        for (uint16_t i = 0; i < serve_.chunk_count && release_count < 2; ++i) {
            if ((serve_.sent_mask & (1u << i)) != 0 && (serve_.acked_mask & (1u << i)) == 0) {
                release[release_count++] = i;
            }
        }
        if (release_count == 0) return;
        if (++serve_.retries > 6) {
            serve_ = PageServeState{};  // no acknowledged progress after repeated repair attempts
            return;
        }
    }
    bool queued_any = false;
    for (size_t r = 0; r < release_count; ++r) {
        const uint16_t index = release[r];
        const size_t offset = (size_t)index * serve_.chunk_bytes;
        size_t slice_len = serve_.total_len - offset;
        if (slice_len > serve_.chunk_bytes) slice_len = serve_.chunk_bytes;
        Frame frame;
        frame.type = FrameType::Resource;
        frame.flags = kFlagEncrypted;
        frame.ttl = config_.default_ttl;
        frame.src = identity_.nodeId();
        frame.dst = serve_.peer;
        const uint32_t bit = 1u << index;
        if ((serve_.sent_mask & bit) == 0) {
            if (!allocateSequence(frame.seq)) {
                serve_ = PageServeState{};
                return;
            }
            serve_.seqs[index] = frame.seq;
        } else {
            frame.seq = serve_.seqs[index];  // byte-identical retransmission
        }
        frame.body[0] = 0;
        writeU32Be(frame.body + 1, serve_.msg_id);
        writeU32Be(frame.body + 5, serve_.res_id);
        writeU16Be(frame.body + 9, index);
        std::memcpy(frame.body + 11, serve_.blob + offset, slice_len);
        frame.body_len = (uint16_t)(11 + slice_len);
        if (!queueTx(frame, true, NodeId::zero(), now_ms)) break;
        serve_.sent_mask |= bit;
        queued_any = true;
    }
    if (queued_any) serve_.last_batch_ms = now_ms;
    if ((serve_.acked_mask & all) == all) serve_ = PageServeState{};
}

}  // namespace om
