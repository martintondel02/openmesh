// SPDX-License-Identifier: AGPL-3.0-or-later
// OMP/1 firmware unit + integration tests (no radio, no Arduino, no filesystem).
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

#ifdef OM_USE_UNITY
#include <unity.h>
#else
#include "test_shim.h"
#endif

#include "board.h"
#include "openmesh/om_companion.h"
#include "openmesh/om_cbor.h"
#include "openmesh/om_dedup.h"
#include "openmesh/om_engine.h"
#include "openmesh/om_gps.h"
#include "openmesh/om_identity.h"
#include "openmesh/om_indicators.h"
#include "openmesh/om_messages.h"
#include "openmesh/om_pages.h"
#include "openmesh/om_power.h"
#include "openmesh/om_radio_health.h"
#include "openmesh/om_region.h"
#include "openmesh/om_sha256.h"
#include "openmesh/om_store.h"
#include "openmesh/om_types.h"
#include "tests.h"

// Raw Monocypher primitive used by the RFC 7748 known-answer test (linked from the vendored
// monocyper.c build; declared here to keep the test independent of include paths).
extern "C" void crypto_x25519(uint8_t raw_shared_secret[32], const uint8_t your_secret_key[32],
                              const uint8_t their_public_key[32]);

namespace {

using namespace om;

int hexNib(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

bool hexToBytes(const char* hex, uint8_t* out, size_t cap, size_t& len) {
    if (hex == nullptr) return false;
    size_t n = std::strlen(hex);
    if (n % 2 != 0 || n / 2 > cap) return false;
    for (size_t i = 0; i < n / 2; ++i) {
        const int hi = hexNib(hex[i * 2]);
        const int lo = hexNib(hex[i * 2 + 1]);
        if (hi < 0 || lo < 0) return false;
        out[i] = (uint8_t)((hi << 4) | lo);
    }
    len = n / 2;
    return true;
}

std::string bytesToHex(const uint8_t* data, size_t len) {
    static const char digits[] = "0123456789abcdef";
    std::string out;
    out.reserve(len * 2);
    for (size_t i = 0; i < len; ++i) {
        out.push_back(digits[data[i] >> 4]);
        out.push_back(digits[data[i] & 0x0F]);
    }
    return out;
}

struct RngState {
    uint64_t state = 0x9E3779B97F4A7C15ull;
};

bool testRng(void* ctx, uint8_t* out, size_t len) {
    RngState* rng = static_cast<RngState*>(ctx);
    for (size_t i = 0; i < len; ++i) {
        rng->state ^= rng->state << 13;
        rng->state ^= rng->state >> 7;
        rng->state ^= rng->state << 17;
        out[i] = (uint8_t)(rng->state >> 24);
    }
    return true;
}

// Host-only RNG fault injection (ADR-0017 §2 "Firmware", item 2). The production HAL has no
// fallback; these modes let the suite prove every security-critical path fails closed.
enum class RngFaultMode { Good, Fail, AllZero, AllOnes, Ramp };

struct FaultRngState {
    RngFaultMode mode = RngFaultMode::Good;
    uint64_t state = 0xC0FFEE123456789ull;
};

bool faultRng(void* ctx, uint8_t* out, size_t len) {
    FaultRngState* rng = static_cast<FaultRngState*>(ctx);
    switch (rng->mode) {
        case RngFaultMode::Fail: return false;
        case RngFaultMode::AllZero:
            std::memset(out, 0, len);
            return true;
        case RngFaultMode::AllOnes:
            std::memset(out, 0xFF, len);
            return true;
        case RngFaultMode::Ramp:
            for (size_t i = 0; i < len; ++i) out[i] = (uint8_t)i;
            return true;
        case RngFaultMode::Good:
        default: break;
    }
    for (size_t i = 0; i < len; ++i) {
        rng->state ^= rng->state << 13;
        rng->state ^= rng->state >> 7;
        rng->state ^= rng->state << 17;
        out[i] = (uint8_t)(rng->state >> 24);
    }
    return true;
}

struct Node {
    Identity id;
    Engine* engine = nullptr;
    ~Node() {
        delete engine;
    }
};

Identity makeIdentity(uint8_t seed_byte) {
    uint8_t seed[32];
    std::memset(seed, seed_byte, sizeof(seed));
    Identity id;
    Identity::fromSeed(seed, id);
    return id;
}

// RAM-only storage backend for config/persistence tests. It supports fault injection so the
// host suite can simulate an interrupted write (save returns false or stores a truncated
// prefix) and corrupt-tail recovery without touching real flash.
class InMemoryStorage : public StorageBackend {
public:
    bool load(const char* name, uint8_t* out, size_t capacity, size_t& len) override {
        for (const auto& file : files_) {
            if (std::strcmp(file.name, name) != 0) continue;
            if (fail_next_load_) {
                fail_next_load_ = false;
                len = 0;
                return false;
            }
            if (file.len > capacity) return false;
            if (!file.data.empty()) std::memcpy(out, file.data.data(), file.len);
            len = file.len;
            return true;
        }
        len = 0;
        return false;
    }
    bool save(const char* name, const uint8_t* data, size_t len) override {
        if (fail_next_save_) {
            fail_next_save_ = false;
            return false;
        }
        if (truncate_next_save_ != SIZE_MAX) {
            if (len > truncate_next_save_) len = truncate_next_save_;
            truncate_next_save_ = SIZE_MAX;
        }
        auto after_write = [&](File& file) {
            file.data.assign(data, data + len);
            file.len = len;
            if (corrupt_after_save_ && !file.data.empty()) {
                corrupt_after_save_ = false;
                file.data[0] ^= 0xFF;
            }
        };
        for (auto& file : files_) {
            if (std::strcmp(file.name, name) == 0) {
                after_write(file);
                return true;
            }
        }
        File file;
        std::snprintf(file.name, sizeof(file.name), "%s", name);
        after_write(file);
        files_.push_back(file);
        return true;
    }
    bool exists(const char* name) override {
        for (const auto& file : files_) {
            if (std::strcmp(file.name, name) == 0) return true;
        }
        return false;
    }
    bool remove(const char* name) override {
        for (size_t i = 0; i < files_.size(); ++i) {
            if (std::strcmp(files_[i].name, name) == 0) {
                files_.erase(files_.begin() + (long)i);
                return true;
            }
        }
        return false;
    }

    void failNextSave() { fail_next_save_ = true; }
    void failNextLoad() { fail_next_load_ = true; }
    // Saves "successfully" but the next read-back sees a corrupted first byte, exercising the
    // commit-verification path rather than a plain save failure.
    void corruptAfterNextSave() { corrupt_after_save_ = true; }
    void truncateNextSave(size_t bytes) { truncate_next_save_ = bytes; }
    bool exists(const char* name) const {
        for (const auto& file : files_) {
            if (std::strcmp(file.name, name) == 0) return true;
        }
        return false;
    }
    size_t fileSize(const char* name) const {
        for (const auto& file : files_) {
            if (std::strcmp(file.name, name) == 0) return file.len;
        }
        return 0;
    }
    bool readFile(const char* name, std::vector<uint8_t>& out) const {
        for (const auto& file : files_) {
            if (std::strcmp(file.name, name) == 0) {
                out = file.data;
                return true;
            }
        }
        return false;
    }
    bool corrupt(const char* name, size_t offset, uint8_t value) {
        for (auto& file : files_) {
            if (std::strcmp(file.name, name) != 0) continue;
            if (offset >= file.data.size()) return false;
            file.data[offset] = value;
            return true;
        }
        return false;
    }

private:
    struct File {
        char name[64];
        std::vector<uint8_t> data;
        size_t len = 0;
    };
    std::vector<File> files_;
    bool fail_next_save_ = false;
    bool fail_next_load_ = false;
    bool corrupt_after_save_ = false;
    size_t truncate_next_save_ = SIZE_MAX;
};

EngineConfig defaultEngineConfig(uint8_t seed_byte, bool relay, bool store, bool channels) {
    EngineConfig config;
    config.cls = store ? NodeClass::Repeater : (relay ? NodeClass::Repeater : NodeClass::Client);
    config.name_len = (uint8_t)std::snprintf(config.name, sizeof(config.name), "node-%u",
                                             (unsigned)seed_byte);
    config.caps = 0;
    config.default_ttl = kDefaultTtl;
    config.profile = &kMediumFast;
    config.region = &kRegionEu868;
    config.relay_role = relay;
    config.store_role = store;
    config.accept_channels = channels;
    config.position_sharing = true;
    config.announce_interval_ms = (uint32_t)kAnnounceIntervalClientMs;
    config.telemetry_interval_ms = 3600000;
    config.hardware_max_power_dbm = board::kMaxTxPowerSx1262Dbm;
    config.tx_power_dbm = effectivePowerDbm(*config.region, config.hardware_max_power_dbm,
                                            kNoTxPowerOverrideDbm, false);
    return config;
}

std::unique_ptr<Node> makeNodeWithConfig(uint8_t seed_byte, const EngineConfig& config,
                                         StorageBackend* storage = nullptr) {
    auto node = std::unique_ptr<Node>(new Node());
    node->id = makeIdentity(seed_byte);
    static RngState rng_state;
    node->engine = new Engine();
    TEST_ASSERT_TRUE(node->engine->begin(node->id, config, testRng, &rng_state, storage));
    node->engine->start(1000);
    return node;
}

std::unique_ptr<Node> makeNode(uint8_t seed_byte, bool relay, bool store, bool channels = false) {
    return makeNodeWithConfig(seed_byte, defaultEngineConfig(seed_byte, relay, store, channels));
}

std::unique_ptr<Node> makeNodeWithRng(uint8_t seed_byte, const EngineConfig& config,
                                      RngFn rng, void* rng_ctx,
                                      StorageBackend* storage = nullptr) {
    auto node = std::unique_ptr<Node>(new Node());
    node->id = makeIdentity(seed_byte);
    node->engine = new Engine();
    TEST_ASSERT_TRUE(node->engine->begin(node->id, config, rng, rng_ctx, storage));
    node->engine->start(1000);
    return node;
}

Frame makeSealedDirectFrame(const Identity& from, const PublicIdentity& to, const NodeId& dst,
                            const uint8_t* plaintext, size_t plaintext_len, uint32_t msg_ref,
                            uint32_t seq, uint8_t flags, bool include_identity) {
    Frame frame;
    frame.type = FrameType::Data;
    frame.flags = flags;
    frame.ttl = kDefaultTtl;
    frame.src = from.nodeId();
    frame.dst = dst;
    frame.seq = seq;
    uint8_t aad[kHeaderLen];
    frame.aad(aad);
    static RngState rng_state;
    const size_t body_len = from.sealDirectBody(testRng, &rng_state, to, msg_ref,
                                                include_identity ? kPayloadFlagIdentityIncluded
                                                                 : 0,
                                                include_identity, aad, plaintext,
                                                plaintext_len, frame.body, sizeof(frame.body));
    frame.body_len = (uint16_t)body_len;
    return frame;
}

size_t makeAppMessageText(uint32_t id, const char* text, uint8_t* out, size_t cap) {
    AppMessage msg;
    msg.id = id;
    msg.kind = MessageKind::Text;
    msg.sent_at_ms = 1700000000000ull;
    msg.has_text = true;
    msg.text.len = std::strlen(text);
    std::memcpy(msg.text.data, text, msg.text.len);
    return encodeAppMessage(msg, out, cap);
}

void encodeU64CborLength(uint8_t major, uint64_t value, uint8_t out[9]) {
    out[0] = (uint8_t)((major << 5) | 27);
    writeU64Be(out + 1, value);
}

void appendU64CborLength(CborWriter& writer, uint8_t major, uint64_t value) {
    uint8_t encoded[9];
    encodeU64CborLength(major, value, encoded);
    writer.rawItem(encoded, sizeof(encoded));
}

bool readerRejectsU64Length(uint8_t major, uint64_t value) {
    uint8_t encoded[9];
    encodeU64CborLength(major, value, encoded);
    CborReader reader(encoded, sizeof(encoded));
    const uint8_t* data = nullptr;
    size_t len = 0;
    const bool ok = major == 2 ? reader.readBytes(data, len) : reader.readText(data, len);
    return !ok && !reader.ok();
}

bool decodeRawCompanionMessage(CompanionType type, const uint8_t* payload, size_t payload_len) {
    std::vector<uint8_t> chunk(kCompanionHeaderLen + payload_len + 2);
    chunk[0] = 'O';
    chunk[1] = 'M';
    chunk[2] = (uint8_t)type;
    chunk[3] = (uint8_t)(payload_len & 0xFF);
    chunk[4] = (uint8_t)(payload_len >> 8);
    std::memcpy(chunk.data() + kCompanionHeaderLen, payload, payload_len);
    const uint16_t crc = crc16CcittFalse(chunk.data() + 2, 3 + payload_len);
    chunk[kCompanionHeaderLen + payload_len] = (uint8_t)crc;
    chunk[kCompanionHeaderLen + payload_len + 1] = (uint8_t)(crc >> 8);
    CompanionMsg decoded;
    return decodeCompanionChunk(chunk.data(), chunk.size(), decoded);
}

// Companion Tx payload helper: a signed announce frame owned by `node` (used to exercise the app
// priority path without touching the radio).
size_t encodeAppAnnounceFrame(const Node& node, uint32_t seq, uint8_t* out, size_t cap) {
    Frame frame;
    frame.type = FrameType::Announce;
    frame.ttl = kAnnounceTtl;
    frame.src = node.id.nodeId();
    frame.dst = NodeId::broadcast();
    frame.seq = seq;
    Announce announce;
    announce.ident = node.id.publicIdentity();
    uint8_t unsigned_body[kAnnounceBodyLen];
    const size_t unsigned_len =
        encodeAnnounceUnsigned(announce, unsigned_body, sizeof(unsigned_body));
    uint8_t payload[kMtu];
    const size_t payload_len = announceSignaturePayload(frame.src, frame.seq, unsigned_body,
                                                         unsigned_len, payload, sizeof(payload));
    uint8_t signature[kSignatureLen];
    if (!node.id.sign(payload, payload_len, signature)) return 0;
    frame.body_len =
        (uint16_t)encodeAnnounceBody(announce, signature, frame.body, sizeof(frame.body));
    return frame.encode(out, cap);
}

Frame makeStoredCandidate(const Identity& from, const NodeId& dst, uint32_t msg_ref,
                          uint32_t seq) {
    Frame frame;
    frame.type = FrameType::Data;
    frame.flags = kFlagEncrypted;
    frame.ttl = kDefaultTtl;
    frame.src = from.nodeId();
    frame.dst = dst;
    frame.seq = seq;
    frame.body[0] = 0;  // payload_flags: no identity
    writeU32Be(frame.body + 1, msg_ref);
    for (size_t i = 5; i < 5 + kSealOverhead; ++i) frame.body[i] = (uint8_t)(i * 7);
    frame.body_len = (uint16_t)(5 + kSealOverhead);
    return frame;
}

std::string nmeaWithChecksum(const std::string& body) {
    uint8_t checksum = 0;
    for (char c : body) checksum ^= (uint8_t)c;
    char tail[8];
    std::snprintf(tail, sizeof(tail), "*%02X\r\n", checksum);
    return "$" + body + tail;
}

}  // namespace

// --- Crypto ---------------------------------------------------------------------------------
void test_sha256_vectors() {
    uint8_t out[32];
    om_sha256("abc", 3, out);
    TEST_ASSERT_EQUAL_STRING(
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        bytesToHex(out, 32).c_str());
    om_sha256("", 0, out);
    TEST_ASSERT_EQUAL_STRING(
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        bytesToHex(out, 32).c_str());
    // Multi-block input exercises the length padding path (1,000,000 x 'a').
    static uint8_t million[1000];
    std::memset(million, 'a', sizeof(million));
    om_sha256_ctx ctx;
    om_sha256_init(&ctx);
    for (int i = 0; i < 1000; ++i) om_sha256_update(&ctx, million, sizeof(million));
    om_sha256_final(&ctx, out);
    TEST_ASSERT_EQUAL_STRING(
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        bytesToHex(out, 32).c_str());
}

void test_hmac_sha256_vectors() {
    // RFC 4231 test case 2.
    uint8_t mac[32];
    om_hmac_sha256("Jefe", 4, "what do ya want for nothing?", 28, mac);
    TEST_ASSERT_EQUAL_STRING(
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
        bytesToHex(mac, 32).c_str());
}

void test_hkdf_sha256_vectors() {
    // RFC 5869 test case 1.
    uint8_t ikm[22];
    std::memset(ikm, 0x0b, sizeof(ikm));
    const uint8_t salt[] = {0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06,
                             0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c};
    const uint8_t info[] = {0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9};
    uint8_t okm[42];
    om_hkdf_sha256(salt, sizeof(salt), ikm, sizeof(ikm), info, sizeof(info), okm, sizeof(okm));
    TEST_ASSERT_EQUAL_STRING(
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf"
        "34007208d5b887185865",
        bytesToHex(okm, sizeof(okm)).c_str());
}

void test_ed25519_rfc8032() {
    // RFC 8032 §7.1 TEST 1.
    uint8_t seed[32];
    size_t seed_len = 0;
    TEST_ASSERT_TRUE(hexToBytes("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
                                 seed, sizeof(seed), seed_len));
    Identity id;
    TEST_ASSERT_TRUE(Identity::fromSeed(seed, id));
    TEST_ASSERT_EQUAL_STRING(
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        bytesToHex(id.publicIdentity().sign_pk, 32).c_str());
    uint8_t signature[64];
    TEST_ASSERT_TRUE(id.sign(nullptr, 0, signature));
    TEST_ASSERT_EQUAL_STRING(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        bytesToHex(signature, 64).c_str());
    TEST_ASSERT_TRUE(id.verifyPeer(id.publicIdentity(), nullptr, 0, signature));
    signature[0] ^= 0x01;
    TEST_ASSERT_FALSE(id.verifyPeer(id.publicIdentity(), nullptr, 0, signature));
}

void test_x25519_rfc7748() {
    uint8_t scalar[32];
    uint8_t u[32];
    uint8_t expected[32];
    size_t n = 0;
    TEST_ASSERT_TRUE(hexToBytes(
        "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4", scalar,
        sizeof(scalar), n));
    TEST_ASSERT_TRUE(hexToBytes(
        "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c", u, sizeof(u), n));
    TEST_ASSERT_TRUE(hexToBytes(
        "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552", expected,
        sizeof(expected), n));
    uint8_t shared[32];
    crypto_x25519(shared, scalar, u);
    TEST_ASSERT_EQUAL_MEMORY(expected, shared, 32);
}

void test_identity_node_id_address_class() {
    const Identity a = makeIdentity(0x11);
    const Identity b = makeIdentity(0x11);
    const Identity c = makeIdentity(0x22);
    TEST_ASSERT_TRUE(a.publicIdentity().isSelfConsistent());
    TEST_ASSERT_EQUAL_MEMORY(a.publicIdentity().sign_pk, b.publicIdentity().sign_pk, 32);
    TEST_ASSERT_TRUE(a.nodeId() == b.nodeId());
    TEST_ASSERT_FALSE(a.nodeId() == c.nodeId());
    // Address-class rule: unicast node ids never have the high bit set.
    TEST_ASSERT_EQUAL_UINT8(0, a.nodeId().b[0] & 0x80);
    // Public identity serialises to exactly 72 bytes and round-trips.
    uint8_t bytes[kPublicIdentityLen];
    a.publicIdentity().toBytes(bytes);
    PublicIdentity parsed;
    TEST_ASSERT_TRUE(PublicIdentity::fromBytes(bytes, sizeof(bytes), parsed));
    TEST_ASSERT_TRUE(parsed == a.publicIdentity());
    // Direct-message keys agree in both directions and differ per peer pair.
    uint8_t k1[32];
    uint8_t k2[32];
    uint8_t k3[32];
    TEST_ASSERT_TRUE(a.dmKey(b.publicIdentity(), k1));
    TEST_ASSERT_TRUE(b.dmKey(a.publicIdentity(), k2));
    TEST_ASSERT_EQUAL_MEMORY(k1, k2, 32);
    TEST_ASSERT_TRUE(a.dmKey(c.publicIdentity(), k3));
    TEST_ASSERT_FALSE(std::memcmp(k1, k3, 32) == 0);
}

void test_channel_key_and_id() {
    uint8_t psk[32];
    std::memset(psk, 0x42, sizeof(psk));
    ChannelKey one;
    ChannelKey two;
    ChannelKey other;
    TEST_ASSERT_TRUE(ChannelKey::derive(psk, "family", 6, one));
    TEST_ASSERT_TRUE(ChannelKey::derive(psk, "family", 6, two));
    TEST_ASSERT_TRUE(ChannelKey::derive(psk, "friends", 7, other));
    TEST_ASSERT_EQUAL_MEMORY(one.key, two.key, 32);
    TEST_ASSERT_TRUE(one.id == two.id);
    TEST_ASSERT_FALSE(one.id == other.id);
    // Address-class rule: channel ids always have the high bit set.
    TEST_ASSERT_TRUE((one.id.b[0] & 0x80) != 0);
    TEST_ASSERT_TRUE(isChannelAddress(one.id));
}

void test_seed_at_rest_roundtrip() {
    RngState rng;
    uint8_t seed[32];
    uint8_t device[32];
    std::memset(seed, 0x5A, sizeof(seed));
    std::memset(device, 0xAB, sizeof(device));
    uint8_t sealed[kSealedSeedLen];
    TEST_ASSERT_TRUE(sealSeedAtRest(seed, device, testRng, &rng, sealed));
    uint8_t opened[32];
    TEST_ASSERT_TRUE(openSeedAtRest(sealed, sizeof(sealed), device, opened));
    TEST_ASSERT_EQUAL_MEMORY(seed, opened, 32);
    sealed[30] ^= 0xFF;
    TEST_ASSERT_FALSE(openSeedAtRest(sealed, sizeof(sealed), device, opened));
}

// --- Frame codec -----------------------------------------------------------------------------
void test_frame_known_bytes() {
    Frame frame;
    frame.type = FrameType::Data;
    frame.flags = kFlagEncrypted | kFlagAckRequest;
    frame.ttl = 5;
    TEST_ASSERT_TRUE(NodeId::fromHex("0102030405060708", frame.src));
    TEST_ASSERT_TRUE(NodeId::fromHex("1112131415161718", frame.dst));
    frame.seq = 0xDEADBEEF;
    const uint8_t body[] = {1, 2, 3, 4, 5};
    std::memcpy(frame.body, body, sizeof(body));
    frame.body_len = sizeof(body);
    uint8_t out[kMtu];
    const size_t len = frame.encode(out, sizeof(out));
    TEST_ASSERT_EQUAL_UINT32(27, (unsigned)len);
    TEST_ASSERT_EQUAL_STRING("215301020304050607081112131415161718deadbeef0102030405",
                             bytesToHex(out, len).c_str());
    Frame decoded;
    TEST_ASSERT_TRUE(decodeFrame(out, len, decoded).ok());
    TEST_ASSERT_TRUE(decoded.type == FrameType::Data);
    TEST_ASSERT_EQUAL_UINT8(5, decoded.ttl);
    TEST_ASSERT_EQUAL_UINT8(frame.flags, decoded.flags);
    TEST_ASSERT_TRUE(decoded.src == frame.src);
    TEST_ASSERT_TRUE(decoded.dst == frame.dst);
    TEST_ASSERT_EQUAL_UINT32(frame.seq, decoded.seq);
    TEST_ASSERT_EQUAL_MEMORY(frame.body, decoded.body, frame.body_len);
}

void test_frame_aad_ignores_ttl() {
    Frame frame;
    frame.type = FrameType::Announce;
    frame.flags = 0;
    frame.ttl = 5;
    TEST_ASSERT_TRUE(NodeId::fromHex("0102030405060708", frame.src));
    frame.dst = NodeId::broadcast();
    frame.seq = 0x01020304;
    uint8_t aad1[kHeaderLen];
    frame.aad(aad1);
    const std::string aad1_hex = bytesToHex(aad1, sizeof(aad1));
    frame.ttl = 9;
    uint8_t aad2[kHeaderLen];
    frame.aad(aad2);
    TEST_ASSERT_EQUAL_STRING(aad1_hex.c_str(), bytesToHex(aad2, sizeof(aad2)).c_str());
    // Byte 1 contains flags only (TTL nibble zeroed).
    TEST_ASSERT_EQUAL_UINT8(0, aad1[1] >> 4);
    // Changing any other authenticated field changes the AAD.
    frame.flags = kFlagPriority;
    frame.aad(aad2);
    TEST_ASSERT_FALSE(aad1_hex == bytesToHex(aad2, sizeof(aad2)));
}

void test_frame_decode_rejects() {
    Frame out;
    uint8_t buf[kMtu + 1];
    std::memset(buf, 0, sizeof(buf));
    TEST_ASSERT_TRUE(decodeFrame(buf, 4, out).error == DecodeError::TooShort);
    buf[0] = (uint8_t)(2 << 5);  // version 2
    TEST_ASSERT_TRUE(decodeFrame(buf, kHeaderLen, out).error == DecodeError::BadVersion);
    buf[0] = (uint8_t)((kProtoVersion << 5) | 11);  // reserved frame type
    TEST_ASSERT_TRUE(decodeFrame(buf, kHeaderLen, out).shouldIgnore());
    buf[0] = (uint8_t)((kProtoVersion << 5) | (uint8_t)FrameType::Data);
    buf[1] = 0x08;  // reserved header flag bit
    TEST_ASSERT_TRUE(decodeFrame(buf, kHeaderLen, out).error == DecodeError::Invalid);
    buf[1] = 0;
    TEST_ASSERT_TRUE(decodeFrame(buf, kMtu + 1, out).error == DecodeError::TooLong);
}

void test_frame_relay_ttl() {
    Frame frame;
    frame.type = FrameType::Data;
    frame.ttl = 3;
    frame.seq = 7;
    Frame relay;
    TEST_ASSERT_TRUE(frame.relayCopy(relay));
    TEST_ASSERT_EQUAL_UINT8(2, relay.ttl);
    TEST_ASSERT_EQUAL_UINT32(frame.seq, relay.seq);
    frame.ttl = 0;
    TEST_ASSERT_FALSE(frame.relayCopy(relay));
}

void test_sealed_body_layout() {
    uint8_t body[220];
    std::memset(body, 0, sizeof(body));
    // flags=0, msg_ref, sealed = 12+16 bytes.
    body[0] = 0;
    writeU32Be(body + 1, 0xAABBCCDD);
    SealedBodyView view;
    TEST_ASSERT_TRUE(SealedBodyView::parse(body, 1 + 4 + kSealOverhead, view));
    TEST_ASSERT_EQUAL_UINT8(0, view.payload_flags);
    TEST_ASSERT_EQUAL_UINT32(0xAABBCCDD, view.msg_ref);
    TEST_ASSERT_TRUE(view.identity == nullptr);
    TEST_ASSERT_EQUAL_UINT32(kSealOverhead, (unsigned)view.sealed_len);
    // IDENTITY_INCLUDED shifts the sealed payload by 72 bytes.
    body[0] = kPayloadFlagIdentityIncluded;
    SealedBodyView with_identity;
    TEST_ASSERT_TRUE(
        SealedBodyView::parse(body, 1 + 4 + kPublicIdentityLen + kSealOverhead, with_identity));
    TEST_ASSERT_TRUE(with_identity.identity != nullptr);
    TEST_ASSERT_EQUAL_UINT32(kSealOverhead, (unsigned)with_identity.sealed_len);
    // Reserved payload flag bits are rejected.
    body[0] = 0x08;
    TEST_ASSERT_FALSE(SealedBodyView::parse(body, 1 + 4 + kSealOverhead, view));
    // Too short.
    TEST_ASSERT_FALSE(SealedBodyView::parse(body, 10, view));
}

// --- Announce -------------------------------------------------------------------------------
void test_announce_roundtrip_and_verify() {
    const Identity id = makeIdentity(0x33);
    Announce announce;
    announce.cls = NodeClass::Tracker;
    announce.caps = kCapGps | kCapUsb | kCapBle;
    announce.setName("ridge-tracker", 13);
    announce.interval_s = 1800;
    announce.timestamp_ms = 1700000000123ull;
    announce.ident = id.publicIdentity();
    uint8_t unsigned_body[kAnnounceBodyLen];
    const size_t unsigned_len = encodeAnnounceUnsigned(announce, unsigned_body,
                                                       sizeof(unsigned_body));
    TEST_ASSERT_EQUAL_UINT32(88 + 13, (unsigned)unsigned_len);
    // Byte layout pinned by PROTOCOL.md §6.
    TEST_ASSERT_EQUAL_UINT8(1, unsigned_body[0]);
    TEST_ASSERT_EQUAL_UINT8((uint8_t)NodeClass::Tracker, unsigned_body[1]);
    TEST_ASSERT_EQUAL_UINT8(0, unsigned_body[4]);  // reserved
    TEST_ASSERT_EQUAL_UINT8(13, unsigned_body[5]);
    const uint32_t seq = 0x11223344;
    uint8_t payload[kMtu];
    const size_t payload_len = announceSignaturePayload(id.nodeId(), seq, unsigned_body,
                                                         unsigned_len, payload, sizeof(payload));
    TEST_ASSERT_TRUE(payload_len > 0);
    uint8_t signature[kSignatureLen];
    TEST_ASSERT_TRUE(id.sign(payload, payload_len, signature));
    Frame frame;
    frame.type = FrameType::Announce;
    frame.ttl = kAnnounceTtl;
    frame.flags = 0;
    frame.src = id.nodeId();
    frame.dst = NodeId::broadcast();
    frame.seq = seq;
    frame.body_len = (uint16_t)encodeAnnounceBody(announce, signature, frame.body,
                                                  sizeof(frame.body));
    TEST_ASSERT_EQUAL_UINT32(152 + 13, (unsigned)frame.body_len);

    Announce parsed;
    TEST_ASSERT_TRUE(verifyAnnounce(frame, parsed));
    TEST_ASSERT_TRUE(parsed.cls == NodeClass::Tracker);
    TEST_ASSERT_EQUAL_UINT16(announce.caps, parsed.caps);
    TEST_ASSERT_EQUAL_STRING("ridge-tracker", parsed.name);
    TEST_ASSERT_EQUAL_UINT64(announce.timestamp_ms, parsed.timestamp_ms);
    TEST_ASSERT_TRUE(parsed.ident == id.publicIdentity());
}

void test_announce_rejects_tampering() {
    const Identity id = makeIdentity(0x44);
    Announce announce;
    announce.cls = NodeClass::Repeater;
    announce.setName("relay", 5);
    announce.interval_s = 3600;
    announce.ident = id.publicIdentity();
    uint8_t unsigned_body[kAnnounceBodyLen];
    const size_t unsigned_len = encodeAnnounceUnsigned(announce, unsigned_body,
                                                       sizeof(unsigned_body));
    uint8_t payload[kMtu];
    const size_t payload_len = announceSignaturePayload(id.nodeId(), 5, unsigned_body,
                                                         unsigned_len, payload, sizeof(payload));
    uint8_t signature[kSignatureLen];
    TEST_ASSERT_TRUE(id.sign(payload, payload_len, signature));
    Frame frame;
    frame.type = FrameType::Announce;
    frame.ttl = kAnnounceTtl;
    frame.src = id.nodeId();
    frame.dst = NodeId::broadcast();
    frame.seq = 5;
    frame.body_len = (uint16_t)encodeAnnounceBody(announce, signature, frame.body,
                                                  sizeof(frame.body));

    Announce parsed;
    TEST_ASSERT_TRUE(verifyAnnounce(frame, parsed));
    // Tampered signed byte.
    Frame tampered = frame;
    tampered.body[kAnnounceFixedLen] ^= 0x01;
    TEST_ASSERT_FALSE(verifyAnnounce(tampered, parsed));
    // Tampered signature.
    tampered = frame;
    tampered.body[frame.body_len - 1] ^= 0x01;
    TEST_ASSERT_FALSE(verifyAnnounce(tampered, parsed));
    // Frame source does not match the announced identity.
    tampered = frame;
    tampered.src.b[3] ^= 0x01;
    TEST_ASSERT_FALSE(verifyAnnounce(tampered, parsed));
    // TTL above the announce origin value is impossible.
    tampered = frame;
    tampered.ttl = 9;
    TEST_ASSERT_FALSE(verifyAnnounce(tampered, parsed));
    // Reserved byte must be zero.
    tampered = frame;
    tampered.body[4] = 1;
    TEST_ASSERT_FALSE(verifyAnnounce(tampered, parsed));
}

void test_announce_hops_from_ttl() {
    TEST_ASSERT_EQUAL_UINT8(0, announceHops(8));
    TEST_ASSERT_EQUAL_UINT8(3, announceHops(5));
    TEST_ASSERT_EQUAL_UINT8(8, announceHops(0));
    TEST_ASSERT_EQUAL_UINT8(0, announceHops(9));  // clamped
}

// --- Messages -------------------------------------------------------------------------------
void test_app_message_cbor_roundtrip() {
    AppMessage message;
    message.id = 0xDEADBEEF;
    message.kind = MessageKind::Text;
    message.sent_at_ms = 1700000000000ull;
    message.has_text = true;
    message.text.len = std::strlen("hello mesh");
    std::memcpy(message.text.data, "hello mesh", message.text.len);
    message.has_reply_to = true;
    message.reply_to = 42;
    uint8_t cbor[kMaxBody];
    const size_t len = encodeAppMessage(message, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len > 0);
    // Deterministic minimal-integer CBOR: map(6) starts with 0xa6.
    TEST_ASSERT_EQUAL_HEX8(0xA5, cbor[0]);  // 5 fields, no optionals
    AppMessage decoded;
    TEST_ASSERT_TRUE(decodeAppMessage(cbor, len, decoded));
    TEST_ASSERT_EQUAL_UINT32(message.id, decoded.id);
    TEST_ASSERT_TRUE(decoded.kind == MessageKind::Text);
    TEST_ASSERT_EQUAL_UINT64(message.sent_at_ms, decoded.sent_at_ms);
    TEST_ASSERT_EQUAL_STRING("hello mesh", decoded.text.data);
    TEST_ASSERT_EQUAL_UINT32(42, decoded.reply_to);

    // Position variant.
    message = AppMessage{};
    message.id = 7;
    message.kind = MessageKind::Position;
    message.has_position = true;
    message.position.lat_e7 = 599137000;
    message.position.lon_e7 = 107522000;
    message.position.has_alt = true;
    message.position.alt_m = 45;
    message.position.timestamp_ms = 123;
    const size_t len2 = encodeAppMessage(message, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len2 > 0);
    AppMessage decoded2;
    TEST_ASSERT_TRUE(decodeAppMessage(cbor, len2, decoded2));
    TEST_ASSERT_TRUE(decoded2.has_position);
    TEST_ASSERT_EQUAL_INT(599137000, decoded2.position.lat_e7);
    TEST_ASSERT_EQUAL_INT(45, decoded2.position.alt_m);

    // Hostile lengths must be rejected before u64 -> size_t narrowing or position addition.
    // UINT64_MAX wrapped the old pos_+len check; 2^32 additionally truncates on 32-bit targets.
    TEST_ASSERT_TRUE(readerRejectsU64Length(3, UINT64_MAX));
    TEST_ASSERT_TRUE(readerRejectsU64Length(2, UINT64_MAX));
    TEST_ASSERT_TRUE(readerRejectsU64Length(3, 1ull << 32));
    TEST_ASSERT_TRUE(readerRejectsU64Length(2, 1ull << 32));
    uint8_t oversized_map[9];
    encodeU64CborLength(5, UINT64_MAX, oversized_map);
    CborReader map_reader(oversized_map, sizeof(oversized_map));
    size_t map_pairs = 0;
    const bool map_count_fits = (uint64_t)SIZE_MAX >= UINT64_MAX;
    TEST_ASSERT_EQUAL_INT(map_count_fits, map_reader.mapHeader(map_pairs));
    if (map_count_fits) {
        TEST_ASSERT_EQUAL_UINT64(UINT64_MAX, map_pairs);
    } else {
        TEST_ASSERT_FALSE(map_reader.ok());
    }

    const uint8_t short_text[] = {0x64, 'a', 'b'};  // declares 4 bytes, provides 2
    const uint8_t short_bytes[] = {0x44, 0x01, 0x02};
    const uint8_t partial_head[] = {0x7b, 0x00};    // u64 length missing 7 bytes
    const uint8_t* span = nullptr;
    size_t span_len = 0;
    CborReader text_reader(short_text, sizeof(short_text));
    TEST_ASSERT_FALSE(text_reader.readText(span, span_len));
    CborReader bytes_reader(short_bytes, sizeof(short_bytes));
    TEST_ASSERT_FALSE(bytes_reader.readBytes(span, span_len));
    CborReader head_reader(partial_head, sizeof(partial_head));
    TEST_ASSERT_FALSE(head_reader.readText(span, span_len));

    // The identical addition overflow in CborWriter::raw must fail without copying anything.
    uint8_t tiny[16];
    CborWriter raw_writer(tiny, sizeof(tiny));
    TEST_ASSERT_FALSE(raw_writer.bytes(nullptr, SIZE_MAX));
    TEST_ASSERT_FALSE(raw_writer.ok());

    auto appAcceptsTextLength = [&](uint64_t text_len) {
        CborWriter writer(cbor, sizeof(cbor));
        writer.mapHeader(4);
        writer.key("id");
        writer.uint(1);
        writer.key("kind");
        writer.text("text");
        writer.key("sent_at_ms");
        writer.uint(1);
        writer.key("text");
        appendU64CborLength(writer, 3, text_len);
        AppMessage malformed;
        return decodeAppMessage(cbor, writer.size(), malformed);
    };
    // OMP AppMessage text reaches the same reader after decryption in production.
    TEST_ASSERT_FALSE(appAcceptsTextLength(UINT64_MAX));
    TEST_ASSERT_FALSE(appAcceptsTextLength(1ull << 32));
}

void test_ack_cbor_roundtrip() {
    Ack ack;
    ack.kind = AckKind::Delivered;
    ack.msg_id = 0xCAFEBABE;
    ack.timestamp_ms = 1700000000000ull;
    uint8_t cbor[128];
    const size_t len = encodeAck(ack, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len > 0);
    Ack decoded;
    TEST_ASSERT_TRUE(decodeAck(cbor, len, decoded));
    TEST_ASSERT_TRUE(decoded.kind == AckKind::Delivered);
    TEST_ASSERT_EQUAL_UINT32(ack.msg_id, decoded.msg_id);
    TEST_ASSERT_FALSE(decoded.has_res_id);

    ack.kind = AckKind::ResourceWindow;
    ack.has_res_id = true;
    ack.res_id = 5;
    ack.has_next_expected = true;
    ack.next_expected = 16;
    ack.has_bitmap = true;
    ack.bitmap = 0x00FF00FF;
    const size_t len2 = encodeAck(ack, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(decodeAck(cbor, len2, decoded));
    TEST_ASSERT_TRUE(decoded.kind == AckKind::ResourceWindow);
    TEST_ASSERT_EQUAL_UINT32(5, decoded.res_id);
    TEST_ASSERT_EQUAL_UINT16(16, decoded.next_expected);
    TEST_ASSERT_EQUAL_UINT32(0x00FF00FF, decoded.bitmap);
}

void test_manifest_cbor_roundtrip() {
    ResourceManifest manifest;
    manifest.res_id = 7;
    manifest.msg_id = 9;
    manifest.kind = ResourceKind::LongText;
    manifest.mime_len = 10;
    std::memcpy(manifest.mime, "text/plain", 10);
    manifest.total_len = 5000;
    manifest.chunk_bytes = 180;
    manifest.chunk_count = 28;
    for (size_t i = 0; i < sizeof(manifest.sha256); ++i) manifest.sha256[i] = (uint8_t)i;
    uint8_t cbor[256];
    const size_t len = encodeResourceManifest(manifest, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len > 0);
    ResourceManifest decoded;
    TEST_ASSERT_TRUE(decodeResourceManifest(cbor, len, decoded));
    TEST_ASSERT_EQUAL_UINT32(7, decoded.res_id);
    TEST_ASSERT_TRUE(decoded.kind == ResourceKind::LongText);
    TEST_ASSERT_EQUAL_STRING("text/plain", decoded.mime);
    TEST_ASSERT_EQUAL_UINT32(5000, decoded.total_len);
    TEST_ASSERT_EQUAL_UINT16(28, decoded.chunk_count);
    TEST_ASSERT_EQUAL_MEMORY(manifest.sha256, decoded.sha256, 32);
}

void test_store_offer_want_cbor() {
    StoreOffer offer;
    offer.count = 3;
    offer.ids[0] = 1;
    offer.ids[1] = 0xDEADBEEF;
    offer.ids[2] = 42;
    uint8_t cbor[128];
    const size_t len = encodeStoreOffer(offer, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len > 0);
    StoreOffer decoded_offer;
    TEST_ASSERT_TRUE(decodeStoreOffer(cbor, len, decoded_offer));
    TEST_ASSERT_EQUAL_UINT8(3, decoded_offer.count);
    TEST_ASSERT_EQUAL_UINT32(0xDEADBEEF, decoded_offer.ids[1]);

    StoreWant want;
    want.count = 2;
    want.ids[0] = 7;
    want.ids[1] = 8;
    const size_t len2 = encodeStoreWant(want, cbor, sizeof(cbor));
    TEST_ASSERT_TRUE(len2 > 0);
    StoreWant decoded_want;
    TEST_ASSERT_TRUE(decodeStoreWant(cbor, len2, decoded_want));
    TEST_ASSERT_EQUAL_UINT8(2, decoded_want.count);
    TEST_ASSERT_EQUAL_UINT32(8, decoded_want.ids[1]);

    auto appendIds = [](CborWriter& writer, size_t count, uint32_t base) {
        writer.key("ids");
        writer.arrayHeader(count);
        for (size_t i = 0; i < count; ++i) writer.uint(base + (uint32_t)i);
    };
    constexpr uint32_t guard_value = 0xA5A5A5A5u;

    // Regression for duplicate-key remote memory corruption: each array used to be capped
    // independently while count kept increasing beyond the fixed ids[16] destination.
    uint8_t duplicate_cbor[kMaxBody];
    CborWriter duplicate_writer(duplicate_cbor, sizeof(duplicate_cbor));
    duplicate_writer.mapHeader(2);
    appendIds(duplicate_writer, 16, 0);
    appendIds(duplicate_writer, 16, 32);
    TEST_ASSERT_TRUE(duplicate_writer.ok());
    const size_t duplicate_len = duplicate_writer.size();
    struct GuardedOffer {
        StoreOffer value;
        uint32_t guard[4];
    } guarded_offer{};
    struct GuardedWant {
        StoreWant value;
        uint32_t guard[4];
    } guarded_want{};
    for (size_t i = 0; i < 4; ++i) {
        guarded_offer.guard[i] = guard_value;
        guarded_want.guard[i] = guard_value;
    }
    TEST_ASSERT_FALSE(decodeStoreOffer(duplicate_cbor, duplicate_len, guarded_offer.value));
    TEST_ASSERT_FALSE(decodeStoreWant(duplicate_cbor, duplicate_len, guarded_want.value));
    for (size_t i = 0; i < 4; ++i) {
        TEST_ASSERT_EQUAL_UINT32(guard_value, guarded_offer.guard[i]);
        TEST_ASSERT_EQUAL_UINT32(guard_value, guarded_want.guard[i]);
    }

    // Reject a single oversized array instead of truncating its read loop; exactly 16 remains valid.
    uint8_t oversized_cbor[kMaxBody];
    CborWriter oversized_writer(oversized_cbor, sizeof(oversized_cbor));
    oversized_writer.mapHeader(1);
    appendIds(oversized_writer, 17, 100);
    TEST_ASSERT_TRUE(oversized_writer.ok());
    TEST_ASSERT_FALSE(decodeStoreWant(oversized_cbor, oversized_writer.size(), guarded_want.value));
    for (size_t i = 0; i < 4; ++i) TEST_ASSERT_EQUAL_UINT32(guard_value, guarded_want.guard[i]);
    CborWriter boundary_writer(oversized_cbor, sizeof(oversized_cbor));
    boundary_writer.mapHeader(1);
    appendIds(boundary_writer, 16, 100);
    TEST_ASSERT_TRUE(boundary_writer.ok());
    StoreWant boundary_want;
    TEST_ASSERT_TRUE(decodeStoreWant(oversized_cbor, boundary_writer.size(), boundary_want));
    TEST_ASSERT_EQUAL_UINT8(16, boundary_want.count);
    TEST_ASSERT_EQUAL_UINT32(115, boundary_want.ids[15]);

    // The same clear-text payload must be rejected at the engine boundary without emitting a Want.
    auto node = makeNode(0x25, false, false);
    Frame malicious;
    malicious.type = FrameType::StoreOffer;
    malicious.flags = kFlagPriority;
    malicious.ttl = kDefaultTtl;
    malicious.src = NodeId(1, 2, 3, 4, 5, 6, 7, 8);
    malicious.dst = node->id.nodeId();
    malicious.seq = 900;
    std::memcpy(malicious.body, duplicate_cbor, duplicate_len);
    malicious.body_len = (uint16_t)duplicate_len;
    node->engine->onFrame(malicious, Link::Lora, -60, 5, 2000);
    TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().malformed);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)node->engine->outbox().size());
}

void test_group_message_roundtrip() {
    const Identity sender = makeIdentity(0x55);
    uint8_t psk[32];
    std::memset(psk, 0x42, sizeof(psk));
    ChannelKey channel;
    TEST_ASSERT_TRUE(ChannelKey::derive(psk, "family", 6, channel));
    AppMessage message;
    message.id = 77;
    message.kind = MessageKind::Text;
    message.has_text = true;
    message.text.len = 2;
    std::memcpy(message.text.data, "hi", 2);
    uint8_t message_cbor[256];
    const size_t message_len = encodeAppMessage(message, message_cbor, sizeof(message_cbor));
    uint8_t payload[256];
    const size_t payload_len = groupSignaturePayload(sender.nodeId(), channel.id, message_cbor,
                                                     message_len, payload, sizeof(payload));
    uint8_t signature[kSignatureLen];
    TEST_ASSERT_TRUE(sender.sign(payload, payload_len, signature));
    uint8_t cbor[512];
    const size_t cbor_len = encodeGroupMessage(sender.nodeId(), signature, message, cbor,
                                               sizeof(cbor));
    TEST_ASSERT_TRUE(cbor_len > 0);
    GroupMessageView view;
    TEST_ASSERT_TRUE(decodeGroupMessage(cbor, cbor_len, view));
    TEST_ASSERT_TRUE(view.sender == sender.nodeId());
    TEST_ASSERT_EQUAL_UINT32(kSignatureLen, (unsigned)view.signature_len);
    TEST_ASSERT_TRUE(verifyGroupMessage(view.signature, view.sender, channel.id,
                                        view.message_cbor, view.message_cbor_len,
                                        sender.publicIdentity().sign_pk));
    // Wrong channel id breaks verification.
    NodeId other_channel = channel.id;
    other_channel.b[7] ^= 0x01;
    TEST_ASSERT_FALSE(verifyGroupMessage(view.signature, view.sender, other_channel,
                                         view.message_cbor, view.message_cbor_len,
                                         sender.publicIdentity().sign_pk));
    AppMessage decoded;
    TEST_ASSERT_TRUE(decodeAppMessage(view.message_cbor, view.message_cbor_len, decoded));
    TEST_ASSERT_EQUAL_STRING("hi", decoded.text.data);
}

// --- Services -------------------------------------------------------------------------------
void test_dedup_cache() {
    DedupCache cache(60000);
    const NodeId src = makeIdentity(0x66).nodeId();
    TEST_ASSERT_TRUE(cache.checkAndInsert(src, 1, 0));
    TEST_ASSERT_FALSE(cache.checkAndInsert(src, 1, 100));
    TEST_ASSERT_TRUE(cache.checkAndInsert(src, 2, 200));
    // Expiry after the TTL.
    TEST_ASSERT_TRUE(cache.checkAndInsert(src, 1, 61000));
    // Ring capacity: fill 2048 unique entries, the first one is then evicted.
    cache.clear();
    for (uint32_t i = 0; i < (uint32_t)DedupCache::kCapacity; ++i) {
        TEST_ASSERT_TRUE(cache.checkAndInsert(src, 1000 + i, 100000));
    }
    TEST_ASSERT_FALSE(cache.checkAndInsert(src, 1000, 100000));
    TEST_ASSERT_TRUE(cache.checkAndInsert(src, 999999, 100000));  // wraps the ring
    TEST_ASSERT_TRUE(cache.checkAndInsert(src, 1000, 100000));    // evicted earlier
}

void test_store_queue() {
    StoreQueue store;
    const Identity sender = makeIdentity(0x77);
    NodeId dst;
    TEST_ASSERT_TRUE(NodeId::fromHex("0001020304050607", dst));
    dst.b[0] &= 0x7F;
    const NodeId me = makeIdentity(0x78).nodeId();
    Frame frame = makeStoredCandidate(sender, dst, 0x11111111, 1);
    TEST_ASSERT_TRUE(store.retain(frame, me, 0x11111111, 1000));
    TEST_ASSERT_TRUE(store.contains(dst, 0x11111111));
    TEST_ASSERT_FALSE(store.retain(frame, me, 0x11111111, 1000));  // duplicate
    uint32_t ids[4];
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)store.idsFor(dst, ids, 4));
    TEST_ASSERT_EQUAL_UINT32(0x11111111, ids[0]);
    // Channel-addressed, broadcast and non-storable frames are never retained.
    Frame channel_frame = frame;
    channel_frame.dst.b[0] |= 0x80;
    TEST_ASSERT_FALSE(store.retain(channel_frame, me, 0x22222222, 1000));
    Frame broadcast = frame;
    broadcast.dst = NodeId::broadcast();
    TEST_ASSERT_FALSE(store.retain(broadcast, me, 0x33333333, 1000));
    Frame announce;
    announce.type = FrameType::Announce;
    announce.dst = dst;
    TEST_ASSERT_FALSE(store.retain(announce, me, 0x44444444, 1000));
    // Taking removes it.
    StoredEnvelope env;
    TEST_ASSERT_TRUE(store.take(dst, 0x11111111, env));
    TEST_ASSERT_FALSE(store.take(dst, 0x11111111, env));
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)store.size());
    // TTL expiry.
    TEST_ASSERT_TRUE(store.retain(frame, me, 0x55555555, 1000));
    store.prune(1000 + kStoreTtlMs + 1);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)store.size());
}

void test_store_serialization() {
    StoreQueue store;
    const Identity sender = makeIdentity(0x79);
    NodeId dst;
    TEST_ASSERT_TRUE(NodeId::fromHex("1011121314151617", dst));
    dst.b[0] &= 0x7F;
    const NodeId me = makeIdentity(0x7A).nodeId();
    Frame frame = makeStoredCandidate(sender, dst, 0xCAFEBABE, 9);
    TEST_ASSERT_TRUE(store.retain(frame, me, 0xCAFEBABE, 1000));
    static std::vector<uint8_t> serialized(StoreQueue::kSerializedSize);
    const size_t len = store.serialize(serialized.data(), serialized.size());
    TEST_ASSERT_EQUAL_UINT32(StoreQueue::kSerializedSize, (unsigned)len);
    StoreQueue restored;
    TEST_ASSERT_TRUE(restored.deserialize(serialized.data(), len, 2000));
    TEST_ASSERT_EQUAL_UINT32(store.size(), (unsigned)restored.size());
    TEST_ASSERT_TRUE(restored.contains(dst, 0xCAFEBABE));
    // Corrupt one record: it is skipped instead of crashing.
    serialized[20] ^= 0xFF;
    StoreQueue corrupted;
    TEST_ASSERT_TRUE(corrupted.deserialize(serialized.data(), len, 2000));
}

void test_sequence_slot_persistence() {
    InMemoryStorage storage;
    SequenceStore seq;
    seq.begin(&storage);
    TEST_ASSERT_TRUE(seq.available());
    TEST_ASSERT_EQUAL_UINT32(SequenceStore::kInitialEpoch, seq.epoch());
    TEST_ASSERT_EQUAL_UINT32(1, seq.nextSeq());
    TEST_ASSERT_TRUE(storage.exists(SequenceStore::kSlotName[0]));

    uint32_t value = 0;
    TEST_ASSERT_TRUE(seq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(1, value);
    TEST_ASSERT_EQUAL_UINT32(2, seq.nextSeq());
    TEST_ASSERT_EQUAL_UINT32(1, seq.activeSlot());  // older (empty) slot was written
    TEST_ASSERT_TRUE(seq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(2, value);
    TEST_ASSERT_EQUAL_UINT32(3, seq.nextSeq());
    TEST_ASSERT_EQUAL_UINT32(0, seq.activeSlot());  // alternates

    // Both records decode with a valid CRC; the active slot is one ahead.
    std::vector<uint8_t> slot0;
    std::vector<uint8_t> slot1;
    TEST_ASSERT_TRUE(storage.readFile(SequenceStore::kSlotName[0], slot0));
    TEST_ASSERT_TRUE(storage.readFile(SequenceStore::kSlotName[1], slot1));
    uint32_t epoch0 = 0;
    uint32_t next0 = 0;
    uint32_t epoch1 = 0;
    uint32_t next1 = 0;
    TEST_ASSERT_TRUE(SequenceStore::decodeSlot(slot0.data(), slot0.size(), epoch0, next0));
    TEST_ASSERT_TRUE(SequenceStore::decodeSlot(slot1.data(), slot1.size(), epoch1, next1));
    TEST_ASSERT_EQUAL_UINT32(1, epoch0);
    TEST_ASSERT_EQUAL_UINT32(1, epoch1);
    TEST_ASSERT_EQUAL_UINT32(3, next0);
    TEST_ASSERT_EQUAL_UINT32(2, next1);

    // Corrupt the older slot: boot takes the maximum valid slot and never reuses a transmitted
    // sequence (3 was the last committed value).
    storage.corrupt(SequenceStore::kSlotName[1], 8, 0xEE);
    SequenceStore recovered;
    recovered.begin(&storage);
    TEST_ASSERT_TRUE(recovered.available());
    TEST_ASSERT_EQUAL_UINT32(1, recovered.epoch());
    TEST_ASSERT_EQUAL_UINT32(3, recovered.nextSeq());
    TEST_ASSERT_EQUAL_UINT32(0, recovered.activeSlot());

    // A failed write/read-back is not allowed to consume the sequence; the next successful
    // allocation resumes at the same value.
    InMemoryStorage failing;
    SequenceStore fseq;
    fseq.begin(&failing);
    failing.failNextSave();
    TEST_ASSERT_FALSE(fseq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(1, fseq.nextSeq());
    TEST_ASSERT_EQUAL_INT((int)SequenceStore::Fault::WriteFailed, (int)fseq.fault());
    TEST_ASSERT_TRUE(fseq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(1, value);

    // A save that writes but fails read-back verification is not committed either.
    InMemoryStorage verify_fail;
    SequenceStore vseq;
    vseq.begin(&verify_fail);
    verify_fail.corruptAfterNextSave();
    TEST_ASSERT_FALSE(vseq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(1, vseq.nextSeq());
    TEST_ASSERT_EQUAL_INT((int)SequenceStore::Fault::WriteFailed, (int)vseq.fault());
    TEST_ASSERT_TRUE(vseq.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(1, value);

    // Interrupted write: the older slot is truncated mid-record; allocation fails, and a reboot
    // uses the still-valid newer slot without reusing the last transmitted value.
    InMemoryStorage power_loss;
    SequenceStore plseq;
    plseq.begin(&power_loss);
    TEST_ASSERT_TRUE(plseq.allocate(value));  // 1, committed in slot 1
    power_loss.truncateNextSave(5);
    TEST_ASSERT_FALSE(plseq.allocate(value));  // writes slot 0, read-back fails
    TEST_ASSERT_EQUAL_UINT32(2, plseq.nextSeq());
    SequenceStore plboot;
    plboot.begin(&power_loss);
    TEST_ASSERT_TRUE(plboot.available());
    TEST_ASSERT_EQUAL_UINT32(2, plboot.nextSeq());
    TEST_ASSERT_TRUE(plboot.allocate(value));
    TEST_ASSERT_EQUAL_UINT32(2, value);

    // Factory reset bumps the epoch, commits the new record to the older slot and retires the
    // other one. Old records can never win the boot comparison.
    TEST_ASSERT_TRUE(recovered.factoryReset());
    TEST_ASSERT_EQUAL_UINT32(2, recovered.epoch());
    TEST_ASSERT_EQUAL_UINT32(1, recovered.nextSeq());
    const uint8_t reset_slot_index = recovered.activeSlot();
    TEST_ASSERT_FALSE(storage.exists(SequenceStore::kSlotName[reset_slot_index ^ 1u]));
    std::vector<uint8_t> reset_slot;
    TEST_ASSERT_TRUE(storage.readFile(SequenceStore::kSlotName[reset_slot_index], reset_slot));
    uint32_t reset_epoch = 0;
    uint32_t reset_next = 0;
    TEST_ASSERT_TRUE(SequenceStore::decodeSlot(reset_slot.data(), reset_slot.size(), reset_epoch,
                                               reset_next));
    TEST_ASSERT_EQUAL_UINT32(2, reset_epoch);
    TEST_ASSERT_EQUAL_UINT32(1, reset_next);

    // Both present but invalid: fail closed (unavailable), not "initialise over the corruption".
    InMemoryStorage corrupt;
    uint8_t junk[SequenceStore::kSlotBytes];
    std::memset(junk, 0xA5, sizeof(junk));
    TEST_ASSERT_TRUE(corrupt.save(SequenceStore::kSlotName[0], junk, sizeof(junk)));
    TEST_ASSERT_TRUE(corrupt.save(SequenceStore::kSlotName[1], junk, sizeof(junk)));
    SequenceStore dead;
    dead.begin(&corrupt);
    TEST_ASSERT_FALSE(dead.available());
    TEST_ASSERT_EQUAL_INT((int)SequenceStore::Fault::Unavailable, (int)dead.fault());

    // A slot file that exists but cannot be read is invalid, not "fresh storage": fail closed
    // instead of initialising a new counter over it.
    InMemoryStorage unreadable;
    SequenceStore readable;
    readable.begin(&unreadable);
    TEST_ASSERT_TRUE(readable.available());
    unreadable.failNextLoad();
    SequenceStore unreadable_boot;
    unreadable_boot.begin(&unreadable);
    TEST_ASSERT_FALSE(unreadable_boot.available());

    // Legacy om_seq.bin migration: the old blob stores the last used value.
    InMemoryStorage legacy;
    uint8_t old_blob[8] = {'O', 'M', 'Q', 1, 0, 0, 0, 41};
    TEST_ASSERT_TRUE(legacy.save(SequenceStore::kLegacyName, old_blob, sizeof(old_blob)));
    SequenceStore migrated;
    migrated.begin(&legacy);
    TEST_ASSERT_TRUE(migrated.available());
    TEST_ASSERT_EQUAL_UINT32(1, migrated.epoch());
    TEST_ASSERT_EQUAL_UINT32(42, migrated.nextSeq());
    TEST_ASSERT_FALSE(legacy.exists(SequenceStore::kLegacyName));
}

void test_engine_sequence_persistence() {
    InMemoryStorage storage;
    EngineConfig config = defaultEngineConfig(0x90, true, false, false);
    auto first = makeNodeWithConfig(0x90, config, &storage);
    TEST_ASSERT_TRUE(first->engine->sequenceAvailable());
    TEST_ASSERT_FALSE(first->engine->txBlocked());
    TEST_ASSERT_EQUAL_UINT32(1, first->engine->nextSequence());
    Frame announce1;
    Frame announce2;
    TEST_ASSERT_TRUE(first->engine->buildAnnounce(2000, announce1));
    TEST_ASSERT_TRUE(first->engine->buildAnnounce(3000, announce2));
    TEST_ASSERT_EQUAL_UINT32(1, announce1.seq);
    TEST_ASSERT_EQUAL_UINT32(2, announce2.seq);
    TEST_ASSERT_EQUAL_UINT32(3, first->engine->nextSequence());

    // Reboot: the engine continues above the maximum committed sequence.
    auto second = makeNodeWithConfig(0x90, config, &storage);
    TEST_ASSERT_TRUE(second->engine->sequenceAvailable());
    TEST_ASSERT_EQUAL_UINT32(3, second->engine->nextSequence());
    Frame announce3;
    TEST_ASSERT_TRUE(second->engine->buildAnnounce(4000, announce3));
    TEST_ASSERT_EQUAL_UINT32(3, announce3.seq);

    // Explicit factory reset invalidates the old epoch and restarts the counter.
    const uint32_t old_epoch = second->engine->sequenceEpoch();
    TEST_ASSERT_TRUE(second->engine->factoryReset(5000));
    TEST_ASSERT_EQUAL_UINT32(old_epoch + 1, second->engine->sequenceEpoch());
    TEST_ASSERT_EQUAL_UINT32(1, second->engine->nextSequence());
    Frame after_reset;
    TEST_ASSERT_TRUE(second->engine->buildAnnounce(6000, after_reset));
    TEST_ASSERT_EQUAL_UINT32(1, after_reset.seq);

    // Both slots corrupt: refuse to transmit and surface the error instead of reusing a counter.
    InMemoryStorage broken;
    uint8_t junk[SequenceStore::kSlotBytes];
    std::memset(junk, 0x5A, sizeof(junk));
    TEST_ASSERT_TRUE(broken.save(SequenceStore::kSlotName[0], junk, sizeof(junk)));
    TEST_ASSERT_TRUE(broken.save(SequenceStore::kSlotName[1], junk, sizeof(junk)));
    auto dead = makeNodeWithConfig(0x91, defaultEngineConfig(0x91, true, false, false), &broken);
    TEST_ASSERT_FALSE(dead->engine->sequenceAvailable());
    TEST_ASSERT_TRUE(dead->engine->txBlocked());
    Frame refused;
    TEST_ASSERT_FALSE(dead->engine->buildAnnounce(2000, refused));
    bool saw_sequence_error = false;
    for (size_t i = 0; i < dead->engine->events().size(); ++i) {
        const EngineEvent& event = dead->engine->events().at(i);
        if (event.type == EventType::Error &&
            std::strcmp(event.detail, "sequence_unavailable") == 0) {
            saw_sequence_error = true;
        }
    }
    TEST_ASSERT_TRUE(saw_sequence_error);
}

void test_rng_fail_closed() {
    const RngFaultMode bad_modes[] = {RngFaultMode::Fail, RngFaultMode::AllZero,
                                       RngFaultMode::AllOnes, RngFaultMode::Ramp};
    for (RngFaultMode mode : bad_modes) {
        FaultRngState rng;
        rng.mode = mode;
        Identity id;
        TEST_ASSERT_FALSE(Identity::generate(faultRng, &rng, id));
        TEST_ASSERT_FALSE(id.valid);

        uint8_t buf[32];
        TEST_ASSERT_FALSE(secureRandom(faultRng, &rng, buf, sizeof(buf)));
        TEST_ASSERT_FALSE(secureRandom(nullptr, nullptr, buf, sizeof(buf)));

        uint8_t seed[32];
        uint8_t device_key[32];
        std::memset(seed, 0x11, sizeof(seed));
        std::memset(device_key, 0x22, sizeof(device_key));
        uint8_t sealed[kSealedSeedLen];
        TEST_ASSERT_FALSE(sealSeedAtRest(seed, device_key, faultRng, &rng, sealed));
    }

    // Direct-message sealing must fail when the nonce source faults, never fall back.
    FaultRngState rng;
    rng.mode = RngFaultMode::AllZero;
    const Identity sender = makeIdentity(0xA1);
    const Identity peer = makeIdentity(0xA2);
    Frame frame;
    frame.type = FrameType::Data;
    frame.src = sender.nodeId();
    frame.dst = peer.nodeId();
    frame.seq = 7;
    uint8_t aad[kHeaderLen];
    frame.aad(aad);
    uint8_t plaintext[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)sender.sealDirectBody(
                                      faultRng, &rng, peer.publicIdentity(), 1, 0, false, aad,
                                      plaintext, sizeof(plaintext), frame.body,
                                      sizeof(frame.body)));

    // Engine: a post-boot RNG fault latches fail-closed; locally originated frames are refused
    // even though announce signing itself does not need a nonce.
    FaultRngState engine_rng;
    auto node = makeNodeWithRng(0xA3, defaultEngineConfig(0xA3, true, false, false), faultRng,
                                &engine_rng);
    TEST_ASSERT_FALSE(node->engine->txBlocked());
    engine_rng.mode = RngFaultMode::Fail;
    Telemetry telemetry;
    telemetry.timestamp_ms = 1000;
    Frame out;
    TEST_ASSERT_FALSE(node->engine->buildTelemetry(telemetry, 2000, out));
    TEST_ASSERT_TRUE(node->engine->rngFaulted());
    TEST_ASSERT_TRUE(node->engine->txBlocked());
    Frame announce;
    TEST_ASSERT_FALSE(node->engine->buildAnnounce(3000, announce));
    bool saw_rng_error = false;
    for (size_t i = 0; i < node->engine->events().size(); ++i) {
        const EngineEvent& event = node->engine->events().at(i);
        if (event.type == EventType::Error && std::strcmp(event.detail, "rng_failed") == 0) {
            saw_rng_error = true;
        }
    }
    TEST_ASSERT_TRUE(saw_rng_error);

    // Frame sealing itself must abort, not just the random message id. Set up a channel, then
    // fault the nonce source: the channel frame is never queued.
    FaultRngState seal_rng;
    auto seal_node = makeNodeWithRng(0xA5, defaultEngineConfig(0xA5, true, false, true), faultRng,
                                     &seal_rng);
    uint8_t channel_psk[32];
    std::memset(channel_psk, 0x33, sizeof(channel_psk));
    seal_node->engine->setChannel("rng-test", channel_psk, false);
    seal_rng.mode = RngFaultMode::AllZero;
    AppMessage app;
    app.id = 1;
    app.kind = MessageKind::Text;
    app.sent_at_ms = 1000;
    app.has_text = true;
    app.text.len = 4;
    std::memcpy(app.text.data, "test", 4);
    Frame channel_frame;
    TEST_ASSERT_FALSE(
        seal_node->engine->buildChannelAppMessage(app, 0, 2000, channel_frame));
    TEST_ASSERT_TRUE(seal_node->engine->rngFaulted());
    TEST_ASSERT_TRUE(seal_node->engine->txBlocked());

    // A null callback is a fault, not an invitation to use a weaker source.
    auto null_rng = makeNodeWithRng(0xA4, defaultEngineConfig(0xA4, true, false, false), nullptr,
                                    nullptr);
    TEST_ASSERT_FALSE(null_rng->engine->buildTelemetry(telemetry, 2000, out));
    TEST_ASSERT_TRUE(null_rng->engine->rngFaulted());
    TEST_ASSERT_TRUE(null_rng->engine->txBlocked());
}

void test_atomic_store_records() {
    StoreQueue queue;
    const Identity sender = makeIdentity(0xB1);
    const NodeId me = makeIdentity(0xB2).nodeId();
    NodeId dst;
    TEST_ASSERT_TRUE(NodeId::fromHex("2021222324252627", dst));
    dst.b[0] &= 0x7F;
    TEST_ASSERT_TRUE(queue.retain(makeStoredCandidate(sender, dst, 0x11112222, 1), me, 0x11112222,
                                  1000));
    TEST_ASSERT_TRUE(queue.retain(makeStoredCandidate(sender, dst, 0x33334444, 2), me, 0x33334444,
                                  1000));

    std::vector<uint8_t> slot(StoreQueue::kSlotMaxSize);
    const size_t slot_len = queue.serializeSlot(slot.data(), slot.size(), 42);
    TEST_ASSERT_TRUE(slot_len > StoreQueue::kSlotTrailerSize);
    uint32_t slot_epoch = 0;
    uint32_t slot_count = 0;
    TEST_ASSERT_EQUAL_INT((int)StoreQueue::SlotState::Complete,
                          (int)StoreQueue::inspectSlot(slot.data(), slot_len, slot_epoch,
                                                       slot_count));
    TEST_ASSERT_EQUAL_UINT32(42, slot_epoch);
    TEST_ASSERT_EQUAL_UINT32(2, slot_count);

    StoreQueue restored;
    TEST_ASSERT_EQUAL_INT((int)StoreQueue::SlotState::Complete,
                          (int)restored.deserializeSlot(slot.data(), slot_len, 2000));
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)restored.size());
    TEST_ASSERT_TRUE(restored.contains(dst, 0x11112222));
    TEST_ASSERT_TRUE(restored.contains(dst, 0x33334444));
    TEST_ASSERT_FALSE(restored.dirty());

    // Corrupt the commit trailer: the complete record prefix is still readable, but the slot is
    // Partial (and marked dirty so a full snapshot is republished).
    std::vector<uint8_t> corrupt = slot;
    corrupt[slot_len - 1] ^= 0xFF;
    StoreQueue partial;
    TEST_ASSERT_EQUAL_INT((int)StoreQueue::SlotState::Partial,
                          (int)partial.deserializeSlot(corrupt.data(), corrupt.size(), 2000));
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)partial.size());
    TEST_ASSERT_TRUE(partial.dirty());

    // Interrupted write: a truncated second record is ignored, the first record survives.
    const size_t first_record = StoreQueue::kSlotRecordHeaderSize + StoreQueue::kEnvelopePayloadSize;
    std::vector<uint8_t> truncated(slot.begin(), slot.begin() + first_record + 100);
    StoreQueue interrupted;
    TEST_ASSERT_EQUAL_INT((int)StoreQueue::SlotState::Partial,
                          (int)interrupted.deserializeSlot(truncated.data(), truncated.size(),
                                                           2000));
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)interrupted.size());
    TEST_ASSERT_TRUE(interrupted.contains(dst, 0x11112222));
    TEST_ASSERT_FALSE(interrupted.contains(dst, 0x33334444));

    // Engine integration: save/read-back, alternating slots, interrupted save, corrupt-tail
    // fallback, legacy migration and factory reset.
    InMemoryStorage storage;
    EngineConfig config = defaultEngineConfig(0xB3, true, true, false);
    auto node = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_TRUE(node->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0xAAAABBBB, 3), node->engine->identity().nodeId(),
        0xAAAABBBB, 1000));
    TEST_ASSERT_TRUE(node->engine->saveStore(1000));
    TEST_ASSERT_TRUE(storage.exists(StoreQueue::kSlotName[0]));
    TEST_ASSERT_FALSE(storage.exists(StoreQueue::kSlotName[1]));

    auto reboot = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)reboot->engine->store().size());
    TEST_ASSERT_TRUE(reboot->engine->store().contains(dst, 0xAAAABBBB));

    // Second snapshot goes to the inactive slot.
    TEST_ASSERT_TRUE(reboot->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0xCCCCDDDD, 4), reboot->engine->identity().nodeId(),
        0xCCCCDDDD, 2000));
    TEST_ASSERT_TRUE(reboot->engine->saveStore(2000));
    TEST_ASSERT_TRUE(storage.exists(StoreQueue::kSlotName[1]));
    auto third = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)third->engine->store().size());

    // A failed write leaves the old slot in force.
    TEST_ASSERT_TRUE(third->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0xEEEEFFFF, 5), third->engine->identity().nodeId(),
        0xEEEEFFFF, 3000));
    storage.failNextSave();
    TEST_ASSERT_FALSE(third->engine->saveStore(3000));
    auto after_failure = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)after_failure->engine->store().size());

    // A save that writes but fails validation on read-back is rejected; the previous committed
    // slot remains active.
    TEST_ASSERT_TRUE(after_failure->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0xEEEEFFFF, 5), after_failure->engine->identity().nodeId(),
        0xEEEEFFFF, 3000));
    storage.corruptAfterNextSave();
    TEST_ASSERT_FALSE(after_failure->engine->saveStore(3400));
    auto after_verify_failure = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)after_verify_failure->engine->store().size());

    // Retry with the same new record succeeds and writes the inactive slot; then truncate that
    // newest slot and prove the loader falls back to the previous complete snapshot instead of
    // trusting a partial tail.
    TEST_ASSERT_TRUE(after_verify_failure->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0xEEEEFFFF, 5),
        after_verify_failure->engine->identity().nodeId(), 0xEEEEFFFF, 3000));
    TEST_ASSERT_TRUE(after_verify_failure->engine->saveStore(3500));
    TEST_ASSERT_EQUAL_UINT32(3, (unsigned)after_verify_failure->engine->store().size());
    std::vector<uint8_t> newest_slot;
    // The second successful save after slot 1 was loaded goes to slot 0 (epoch 3).
    TEST_ASSERT_TRUE(storage.readFile(StoreQueue::kSlotName[0], newest_slot));
    TEST_ASSERT_TRUE(newest_slot.size() > 100);
    newest_slot.resize(100);
    TEST_ASSERT_TRUE(storage.save(StoreQueue::kSlotName[0], newest_slot.data(),
                                  newest_slot.size()));
    auto fallback = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)fallback->engine->store().size());

    // Interrupted snapshot write: the inactive slot is truncated, saveStore rejects it, and a
    // reboot still loads the previously committed complete slot.
    TEST_ASSERT_TRUE(fallback->engine->mutableStore().retain(
        makeStoredCandidate(sender, dst, 0x55556666, 7), fallback->engine->identity().nodeId(),
        0x55556666, 3600));
    storage.truncateNextSave(100);
    TEST_ASSERT_FALSE(fallback->engine->saveStore(3600));
    auto after_truncation = makeNodeWithConfig(0xB3, config, &storage);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)after_truncation->engine->store().size());

    // Factory reset removes both slots; a subsequent save starts a fresh epoch in slot 0.
    TEST_ASSERT_TRUE(after_truncation->engine->factoryReset(4000));
    TEST_ASSERT_FALSE(storage.exists(StoreQueue::kSlotName[0]));
    TEST_ASSERT_FALSE(storage.exists(StoreQueue::kSlotName[1]));
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)after_truncation->engine->store().size());
    TEST_ASSERT_TRUE(after_truncation->engine->saveStore(4100));
    TEST_ASSERT_TRUE(storage.exists(StoreQueue::kSlotName[0]));

    // Back-compat: the pre-ADR "OMSQ" blob still loads; the next save migrates it to slot 0 and
    // retires the legacy file.
    InMemoryStorage legacy_storage;
    StoreQueue legacy_queue;
    TEST_ASSERT_TRUE(legacy_queue.retain(makeStoredCandidate(sender, dst, 0x12344321, 6), me,
                                         0x12344321, 1000));
    std::vector<uint8_t> legacy_blob(StoreQueue::kSerializedSize);
    const size_t legacy_len = legacy_queue.serialize(legacy_blob.data(), legacy_blob.size());
    TEST_ASSERT_TRUE(legacy_storage.save(StoreQueue::kLegacyName, legacy_blob.data(), legacy_len));
    auto migrated = makeNodeWithConfig(0xB4, defaultEngineConfig(0xB4, true, true, false),
                                        &legacy_storage);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)migrated->engine->store().size());
    TEST_ASSERT_TRUE(migrated->engine->store().contains(dst, 0x12344321));
    TEST_ASSERT_TRUE(migrated->engine->saveStore(1500));
    TEST_ASSERT_TRUE(legacy_storage.exists(StoreQueue::kSlotName[0]));
    TEST_ASSERT_FALSE(legacy_storage.exists(StoreQueue::kLegacyName));
}

void test_airtime_and_budget() {
    const uint32_t airtime = loraAirtimeMs(kMediumFast, 240);
    TEST_ASSERT_TRUE(airtime >= 450 && airtime <= 900);
    TEST_ASSERT_TRUE(loraAirtimeMs(kLongSlow, 240) > loraAirtimeMs(kShortFast, 240));
    TEST_ASSERT_TRUE(loraAirtimeMs(kMediumFast, 40) < loraAirtimeMs(kMediumFast, 240));
    AirtimeBudget budget;
    budget.configure(kRegionEu868);
    TEST_ASSERT_TRUE(budget.enabled());
    TEST_ASSERT_EQUAL_INT(10, (int)budget.dutyPct());
    budget.reset(0);
    // v2 legal EU868 duty is 10 %: 360 s of airtime per hour.
    TEST_ASSERT_EQUAL_UINT32(360000, budget.capacityMs());
    TEST_ASSERT_TRUE(budget.tryConsume(360000, 0));
    TEST_ASSERT_FALSE(budget.tryConsume(1, 0));
    // Refill: 100 ms of airtime budget per second of wall clock at 10 %.
    TEST_ASSERT_TRUE(budget.tryConsume(10000, 100000));
    TEST_ASSERT_FALSE(budget.tryConsume(1, 100000));
    AirtimeBudget unlimited;
    unlimited.configure(kRegionUs915);
    TEST_ASSERT_FALSE(unlimited.enabled());
    TEST_ASSERT_TRUE(unlimited.tryConsume(1000000, 0));
    // Origination rate limit (ACKs bypass it).
    OriginateLimiter limiter;
    limiter.reset(0);
    for (uint32_t i = 0; i < kMaxOriginatePerMin; ++i) {
        TEST_ASSERT_TRUE(limiter.allow(10, false));
    }
    TEST_ASSERT_FALSE(limiter.allow(20, false));
    TEST_ASSERT_TRUE(limiter.allow(30, true));
    TEST_ASSERT_TRUE(limiter.allow(61000, false));
}

void test_gps_nmea() {
    NmeaParser parser;
    const std::string gga = nmeaWithChecksum(
        "GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,");
    uint64_t now = 5000;
    bool parsed = false;
    for (char c : gga) parsed = parser.feed(c, now) || parsed;
    TEST_ASSERT_TRUE(parsed);
    TEST_ASSERT_TRUE(parser.fix().valid);
    TEST_ASSERT_TRUE(parser.fix().has_position);
    TEST_ASSERT_EQUAL_INT(481173000, parser.fix().lat_e7);
    TEST_ASSERT_EQUAL_INT(115166667, parser.fix().lon_e7);
    TEST_ASSERT_EQUAL_UINT8(8, parser.fix().satellites);
    TEST_ASSERT_TRUE(parser.fix().has_alt);
    TEST_ASSERT_EQUAL_INT(545, parser.fix().alt_m);
    TEST_ASSERT_TRUE(parser.fix().has_accuracy);

    // RMC sets speed/heading and position.
    const std::string rmc = nmeaWithChecksum(
        "GPRMC,123520,A,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W");
    for (char c : rmc) parsed = parser.feed(c, ++now) || parsed;
    TEST_ASSERT_TRUE(parser.fix().has_speed);
    TEST_ASSERT_TRUE(parser.fix().has_heading);
    TEST_ASSERT_EQUAL_UINT16(84, parser.fix().heading_deg);

    // Bad checksum is counted and ignored.
    const uint32_t before = parser.fix().checksum_errors;
    const std::string bad = "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*00\r\n";
    for (char c : bad) parser.feed(c, now);
    TEST_ASSERT_EQUAL_UINT32(before + 1, parser.fix().checksum_errors);

    // Void RMC (status V) must not declare a fix.
    NmeaParser void_parser;
    const std::string rmc_void = nmeaWithChecksum(
        "GPRMC,123520,V,4807.038,N,01131.000,E,022.4,084.4,230394,003.1,W");
    for (char c : rmc_void) void_parser.feed(c, now);
    TEST_ASSERT_FALSE(void_parser.fix().valid);
}

void test_battery_ocv() {
    TEST_ASSERT_EQUAL_UINT8(100, batteryPercentFromMv(4200, kOcvT1000E, kOcvT1000ECount));
    TEST_ASSERT_EQUAL_UINT8(0, batteryPercentFromMv(3000, kOcvT1000E, kOcvT1000ECount));
    const uint8_t a = batteryPercentFromMv(3820, kOcvT1000E, kOcvT1000ECount);
    const uint8_t b = batteryPercentFromMv(3776, kOcvT1000E, kOcvT1000ECount);
    TEST_ASSERT_TRUE(a > b);
    TEST_ASSERT_TRUE(b < 100);
    BatteryReading reading;
    reading.valid = true;
    reading.battery_mv = 3300;
    const PowerPolicy policy = evaluatePower(reading, true, true);
    TEST_ASSERT_TRUE(policy.low_power);
    TEST_ASSERT_FALSE(policy.position_sharing);
}

void test_companion_chunk_roundtrip() {
    CompanionMsg hello;
    hello.type = CompanionType::Hello;
    hello.proto = 1;
    std::snprintf(hello.app_version, sizeof(hello.app_version), "openmesh-android/0.1.0");
    hello.wants_events = true;
    uint8_t chunk[2048];
    const size_t len = encodeCompanionChunk(hello, chunk, sizeof(chunk));
    TEST_ASSERT_TRUE(len > 0);
    CompanionMsg decoded;
    TEST_ASSERT_TRUE(decodeCompanionChunk(chunk, len, decoded));
    TEST_ASSERT_TRUE(decoded.type == CompanionType::Hello);
    TEST_ASSERT_EQUAL_UINT8(1, decoded.proto);
    TEST_ASSERT_EQUAL_STRING("openmesh-android/0.1.0", decoded.app_version);
    TEST_ASSERT_TRUE(decoded.wants_events);

    // Rx message carries a frame, rssi/snr, link and timestamp.
    CompanionMsg rx;
    rx.type = CompanionType::Rx;
    rx.frame_len = 27;
    for (uint16_t i = 0; i < rx.frame_len; ++i) rx.frame[i] = (uint8_t)(i * 3);
    rx.rssi = -87;
    rx.snr = 9;
    std::snprintf(rx.link, sizeof(rx.link), "lora");
    rx.at_ms = 1700000000000ull;
    const size_t len2 = encodeCompanionChunk(rx, chunk, sizeof(chunk));
    CompanionMsg decoded_rx;
    TEST_ASSERT_TRUE(decodeCompanionChunk(chunk, len2, decoded_rx));
    TEST_ASSERT_EQUAL_UINT16(27, decoded_rx.frame_len);
    TEST_ASSERT_EQUAL_MEMORY(rx.frame, decoded_rx.frame, 27);
    TEST_ASSERT_EQUAL_INT(-87, decoded_rx.rssi);
    TEST_ASSERT_EQUAL_INT(9, decoded_rx.snr);
    TEST_ASSERT_EQUAL_STRING("lora", decoded_rx.link);
    TEST_ASSERT_EQUAL_UINT64(1700000000000ull, decoded_rx.at_ms);

    // Stats entries use numeric values.
    CompanionMsg stats;
    stats.type = CompanionType::Stats;
    stats.entry_count = 1;
    std::snprintf(stats.entries[0].key, sizeof(stats.entries[0].key), "rx_frames");
    std::snprintf(stats.entries[0].value, sizeof(stats.entries[0].value), "123456789");
    const size_t len3 = encodeCompanionChunk(stats, chunk, sizeof(chunk));
    CompanionMsg decoded_stats;
    TEST_ASSERT_TRUE(decodeCompanionChunk(chunk, len3, decoded_stats));
    TEST_ASSERT_EQUAL_UINT8(1, decoded_stats.entry_count);
    TEST_ASSERT_EQUAL_STRING("123456789", decoded_stats.entries[0].value);

    // Build CRC-valid companion chunks around malformed CBOR so these exercise the real parser,
    // not a checksum rejection. Hello text used to accept UINT64_MAX and read past the slice.
    uint8_t malformed_payload[64];
    auto acceptsHelloTextLength = [&](uint64_t text_len) {
        CborWriter writer(malformed_payload, sizeof(malformed_payload));
        writer.mapHeader(1);
        writer.key("app_version");
        appendU64CborLength(writer, 3, text_len);
        return decodeRawCompanionMessage(CompanionType::Hello, malformed_payload, writer.size());
    };
    TEST_ASSERT_FALSE(acceptsHelloTextLength(UINT64_MAX));
    TEST_ASSERT_FALSE(acceptsHelloTextLength(1ull << 32));

    // Tx byte strings use the sibling readBytes path.
    CborWriter bytes_writer(malformed_payload, sizeof(malformed_payload));
    bytes_writer.mapHeader(1);
    bytes_writer.key("frame");
    appendU64CborLength(bytes_writer, 2, UINT64_MAX);
    TEST_ASSERT_FALSE(decodeRawCompanionMessage(CompanionType::Tx, malformed_payload,
                                                bytes_writer.size()));

    const uint8_t truncated_text[] = {0x62, 'x'};  // declares 2 bytes, provides 1
    CborWriter truncated_writer(malformed_payload, sizeof(malformed_payload));
    truncated_writer.mapHeader(1);
    truncated_writer.key("app_version");
    truncated_writer.rawItem(truncated_text, sizeof(truncated_text));
    TEST_ASSERT_FALSE(decodeRawCompanionMessage(CompanionType::Hello, malformed_payload,
                                                truncated_writer.size()));
}

void test_companion_slip_escaping() {
    CompanionMsg tx;
    tx.type = CompanionType::Tx;
    tx.frame_len = 8;
    const uint8_t tricky[] = {0xC0, 0xDB, 0x00, 0xC0, 0xDB, 0xDC, 0xDD, 0x7F};
    std::memcpy(tx.frame, tricky, sizeof(tricky));
    uint8_t chunk[2048];
    const size_t chunk_len = encodeCompanionChunk(tx, chunk, sizeof(chunk));
    TEST_ASSERT_TRUE(chunk_len > 0);
    uint8_t slip[4096];
    const size_t slip_len = slipEncode(chunk, chunk_len, slip, sizeof(slip));
    TEST_ASSERT_TRUE(slip_len > 0);
    TEST_ASSERT_EQUAL_HEX8(kSlipEnd, slip[0]);
    TEST_ASSERT_EQUAL_HEX8(kSlipEnd, slip[slip_len - 1]);
    // No unescaped 0xC0 inside the frame.
    for (size_t i = 1; i + 1 < slip_len; ++i) {
        TEST_ASSERT_TRUE(slip[i] != kSlipEnd);
    }
    SlipDecoder decoder;
    bool got = false;
    for (size_t i = 0; i < slip_len; ++i) got = decoder.feed(slip[i]) || got;
    TEST_ASSERT_TRUE(got);
    TEST_ASSERT_EQUAL_UINT32(1, decoder.framesDecoded());
    TEST_ASSERT_TRUE(decoder.frameValid());
    TEST_ASSERT_EQUAL_UINT32(chunk_len, (unsigned)decoder.chunkLen());
    TEST_ASSERT_EQUAL_MEMORY(chunk, decoder.chunk(), chunk_len);
    CompanionMsg decoded;
    TEST_ASSERT_TRUE(decodeCompanionChunk(decoder.chunk(), decoder.chunkLen(), decoded));
    TEST_ASSERT_EQUAL_MEMORY(tricky, decoded.frame, sizeof(tricky));
}

void test_companion_crc_rejects_corruption() {
    CompanionMsg ping;
    ping.type = CompanionType::Ping;
    ping.nonce = 0x12345678;
    uint8_t chunk[2048];
    const size_t len = encodeCompanionChunk(ping, chunk, sizeof(chunk));
    TEST_ASSERT_TRUE(len > 6);
    CompanionMsg decoded;
    TEST_ASSERT_TRUE(decodeCompanionChunk(chunk, len, decoded));
    chunk[3] ^= 0x01;  // corrupt the length field -> CRC and length checks fail
    TEST_ASSERT_FALSE(decodeCompanionChunk(chunk, len, decoded));
    chunk[3] ^= 0x01;
    chunk[len - 1] ^= 0xFF;  // corrupt CRC
    TEST_ASSERT_FALSE(decodeCompanionChunk(chunk, len, decoded));
}

void test_resource_blob_roundtrip() {
    RngState rng;
    uint8_t key[32];
    std::memset(key, 0x99, sizeof(key));
    const char* plaintext = "resource payload bytes";
    const size_t plaintext_len = std::strlen(plaintext);
    // total_len covers the whole sealed blob: flags(1) + nonce(12) + ciphertext + tag(16).
    const uint32_t total_len = (uint32_t)(1 + kNoncePrefixLen + plaintext_len + kAeadTagLen);
    uint8_t blob[512];
    const size_t blob_len = sealResourceBlob(testRng, &rng, key, 7, 9, total_len, 180,
                                             (const uint8_t*)plaintext, plaintext_len, blob,
                                             sizeof(blob));
    TEST_ASSERT_EQUAL_UINT32(total_len, (unsigned)blob_len);
    TEST_ASSERT_EQUAL_UINT8(0, blob[0]);
    // AAD binding: 20-byte domain + 14 bytes of manifest parameters; no sha256 (circular).
    uint8_t aad[kResourceAadLen];
    resourceAad(7, 9, total_len, 180, aad);
    TEST_ASSERT_EQUAL_UINT32(34, (unsigned)kResourceAadLen);
    TEST_ASSERT_EQUAL_MEMORY("openmesh/v1/resource", aad, 20);
    uint8_t out[512];
    size_t out_len = 0;
    TEST_ASSERT_TRUE(openResourceBlob(key, 7, 9, total_len, 180, blob, blob_len, out,
                                      sizeof(out), out_len));
    TEST_ASSERT_EQUAL_UINT32(plaintext_len, (unsigned)out_len);
    TEST_ASSERT_EQUAL_MEMORY(plaintext, out, plaintext_len);
    // Different manifest parameters break decryption (AAD mismatch).
    TEST_ASSERT_FALSE(openResourceBlob(key, 8, 9, total_len, 180, blob, blob_len, out,
                                       sizeof(out), out_len));
    blob[20] ^= 0xFF;
    TEST_ASSERT_FALSE(openResourceBlob(key, 7, 9, total_len, 180, blob, blob_len, out,
                                       sizeof(out), out_len));
}

// --- Engine integration ---------------------------------------------------------------------
void test_engine_announce_and_peer_book() {
    auto a = makeNode(0x11, true, false);
    auto b = makeNode(0x22, true, false);
    Frame announce;
    TEST_ASSERT_TRUE(a->engine->buildAnnounce(2000, announce));
    TEST_ASSERT_TRUE(announce.type == FrameType::Announce);
    TEST_ASSERT_EQUAL_UINT8(kAnnounceTtl, announce.ttl);
    TEST_ASSERT_TRUE(announce.isBroadcast());
    b->engine->onFrame(announce, Link::Lora, -50, 8, 2100);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)b->engine->peerCount());
    const PeerInfo* peer = b->engine->findPeer(a->id.nodeId());
    TEST_ASSERT_NOT_NULL(peer);
    TEST_ASSERT_EQUAL_STRING("node-17", peer->name);
    TEST_ASSERT_TRUE(peer->ident == a->id.publicIdentity());
    TEST_ASSERT_EQUAL_UINT8(0, peer->hops);
    // The peer book entry is learned from the announce only after signature verification.
    Frame tampered = announce;
    tampered.body[kAnnounceFixedLen] ^= 0x01;
    const size_t before = b->engine->peerCount();
    b->engine->onFrame(tampered, Link::Lora, -50, 8, 2200);
    TEST_ASSERT_EQUAL_UINT32((unsigned)before, (unsigned)b->engine->peerCount());
}

void test_engine_direct_message_and_ack() {
    auto a = makeNode(0x31, true, false);
    auto b = makeNode(0x32, true, false);
    Frame a_announce;
    Frame b_announce;
    TEST_ASSERT_TRUE(a->engine->buildAnnounce(2000, a_announce));
    TEST_ASSERT_TRUE(b->engine->buildAnnounce(2000, b_announce));
    b->engine->onFrame(a_announce, Link::Lora, -50, 8, 2100);
    a->engine->onFrame(b_announce, Link::Lora, -51, 7, 2100);
    a->engine->outbox().clear();
    b->engine->outbox().clear();
    b->engine->events().clear();

    uint8_t plaintext[256];
    const size_t plaintext_len = makeAppMessageText(0xABCD1234, "hello b", plaintext,
                                                     sizeof(plaintext));
    TEST_ASSERT_TRUE(plaintext_len > 0);
    Frame frame = makeSealedDirectFrame(a->id, b->id.publicIdentity(), b->id.nodeId(), plaintext,
                                        plaintext_len, 0xABCD1234, 500,
                                        kFlagEncrypted | kFlagAckRequest, true);
    TEST_ASSERT_TRUE(frame.body_len > 0);
    b->engine->onFrame(frame, Link::Lora, -60, 6, 3000);
    const EngineEvent* event = nullptr;
    for (size_t i = 0; i < b->engine->events().size(); ++i) {
        if (b->engine->events().at(i).type == EventType::AppMessage)
            event = &b->engine->events().at(i);
    }
    TEST_ASSERT_NOT_NULL(event);
    if (event == nullptr) return;
    TEST_ASSERT_EQUAL_UINT32(0xABCD1234, event->message.id);
    TEST_ASSERT_EQUAL_STRING("hello b", event->message.text.data);
    // ACK_REQ produced a delivery ACK addressed back to A (B may also relay the frame).
    const Frame* ack = nullptr;
    for (size_t i = 0; i < b->engine->outbox().size(); ++i) {
        if (b->engine->outbox().at(i).frame.type == FrameType::Ack)
            ack = &b->engine->outbox().at(i).frame;
    }
    TEST_ASSERT_NOT_NULL(ack);
    if (ack == nullptr) return;
    TEST_ASSERT_TRUE(ack->dst == a->id.nodeId());
    TEST_ASSERT_TRUE(ack->hasFlag(kFlagPriority));
    TEST_ASSERT_FALSE(ack->hasFlag(kFlagAckRequest));
    a->engine->onFrame(*ack, Link::Lora, -61, 5, 3100);
    TEST_ASSERT_EQUAL_UINT32(1, a->engine->stats().acks_rx);
    TEST_ASSERT_EQUAL_UINT32(0, a->engine->stats().decrypt_errors);
}

void test_engine_relay_decrements_ttl() {
    auto a = makeNode(0x41, false, false);
    auto relay = makeNode(0x42, true, false);
    Frame announce;
    TEST_ASSERT_TRUE(a->engine->buildAnnounce(2000, announce));
    relay->engine->onFrame(announce, Link::Lora, -70, 4, 2100);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->outbox().size());
    const Frame& forwarded = relay->engine->outbox().at(0).frame;
    TEST_ASSERT_EQUAL_UINT8(kAnnounceTtl - 1, forwarded.ttl);
    TEST_ASSERT_TRUE(forwarded.src == announce.src);
    TEST_ASSERT_EQUAL_MEMORY(announce.body, forwarded.body, announce.body_len);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relayed);
    // Duplicates are not relayed twice.
    relay->engine->onFrame(announce, Link::Lora, -70, 4, 2150);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().duplicates);
}

// A sealed channel manifest as a relay that is not in the channel sees it: only the header flags
// and the first sealed-body byte (payload flags) are readable, the rest is opaque.
static Frame sealedManifestFrom(const Node& sender, uint32_t seq, FrameType type = FrameType::Data,
                                 uint8_t payload_flags = kPayloadFlagIsManifest) {
    Frame f;
    f.type = type;
    f.flags = kFlagEncrypted;
    f.ttl = kDefaultTtl;
    f.src = sender.id.nodeId();
    f.dst = NodeId::broadcast();
    f.seq = seq;
    f.body_len = 8;
    f.body[0] = payload_flags;
    for (size_t i = 1; i < f.body_len; ++i) f.body[i] = 0xA5;
    return f;
}

// F15/F20 relay hold: a sender's manifest and first chunk batch are on air back-to-back; the
// relay's copy of the manifest must wait for the burst instead of transmitting over the chunks.
void test_engine_relay_hold_queues_burst_copies() {
    auto sender = makeNode(0x71, false, false);
    // Several frames arrive within a few seconds: lift the duty budget so the queue, not the
    // airtime budget, decides what is transmitted.
    EngineConfig config = defaultEngineConfig(0x72, true, false, false);
    config.duty_override_pct = 100;
    auto relay = makeNodeWithConfig(0x72, config);
    const Frame manifest = sealedManifestFrom(*sender, 100);
    relay->engine->onFrame(manifest, Link::Lora, -70, 4, 2100);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->outbox().size());
    const OutFrame& held = relay->engine->outbox().at(0);
    TEST_ASSERT_TRUE(held.relay);
    TEST_ASSERT_EQUAL_UINT8(kDefaultTtl - 1, held.frame.ttl);
    TEST_ASSERT_EQUAL_UINT32(2100 + Engine::kRelayHoldMs, held.not_before_ms);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relay_held);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relayed);
    // Not transmittable before the release time, transmittable from it on.
    TEST_ASSERT_FALSE(Engine::relayCopyDue(held, 2100 + Engine::kRelayHoldMs - 1));
    TEST_ASSERT_TRUE(Engine::relayCopyDue(held, 2100 + Engine::kRelayHoldMs));
    TEST_ASSERT_TRUE(Engine::relayCopyDue(OutFrame{}, 0));

    // The next frames of the burst are held too, and each extends the hold.
    Frame chunk = sealedManifestFrom(*sender, 101, FrameType::Resource, 0);
    relay->engine->onFrame(chunk, Link::Lora, -70, 4, 2600);
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_EQUAL_UINT32(2600 + Engine::kRelayHoldMs,
                             relay->engine->outbox().at(1).not_before_ms);
    TEST_ASSERT_EQUAL_UINT32(2, relay->engine->stats().relay_held);

    // Priority frames and other senders' traffic relay at once.
    Frame priority = sealedManifestFrom(*sender, 102, FrameType::Resource, 0);
    priority.flags |= kFlagPriority;
    relay->engine->onFrame(priority, Link::Lora, -70, 4, 2700);
    TEST_ASSERT_EQUAL_UINT32(2, relay->engine->stats().relay_held);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->outbox().at(2).not_before_ms);
    auto other = makeNode(0x73, false, false);
    Frame announce;
    TEST_ASSERT_TRUE(other->engine->buildAnnounce(2750, announce));
    relay->engine->onFrame(announce, Link::Lora, -70, 4, 2800);
    TEST_ASSERT_EQUAL_UINT32(2, relay->engine->stats().relay_held);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->outbox().at(3).not_before_ms);

    // The hold never grows past its bound since the manifest: a frame arriving inside the
    // bound is held to the bound, one arriving after it relays at once.
    // The hold never grows past its bound since the manifest: a burst still arriving at the
    // bound is held to the bound, and a frame arriving after it relays at once.
    relay->engine->outbox().clear();
    const uint32_t bound = 2100 + Engine::kRelayHoldMaxMs;
    uint32_t seq = 103;
    for (uint32_t at = 3900; at < bound - 100; at += 1900, ++seq) {
        relay->engine->onFrame(sealedManifestFrom(*sender, seq, FrameType::Resource, 0), Link::Lora,
                               -70, 4, at);
    }
    relay->engine->onFrame(sealedManifestFrom(*sender, seq, FrameType::Resource, 0), Link::Lora,
                           -70, 4, bound - 100);
    // Each copy carries the release time that applied when it arrived; the last one is held to
    // the bound, and the earlier ones would have been released before it.
    TEST_ASSERT_EQUAL_UINT32(3900 + Engine::kRelayHoldMs, relay->engine->outbox().at(0).not_before_ms);
    TEST_ASSERT_EQUAL_UINT32(bound,
                             relay->engine->outbox().at(relay->engine->outbox().size() - 1)
                                 .not_before_ms);
    relay->engine->outbox().clear();
    relay->engine->onFrame(sealedManifestFrom(*sender, seq + 1, FrameType::Resource, 0), Link::Lora,
                           -70, 4, bound + 1);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->outbox().at(0).not_before_ms);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->stats().budget_drops);
    // manifest + chunk + three loop frames + the frame held to the bound.
    TEST_ASSERT_EQUAL_UINT32(7, relay->engine->stats().relay_held);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->outbox().at(0).not_before_ms);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->stats().relay_deferred);
}

// With a companion core attached, the manifest copy is deferred like chunk copies (the
// companion relays), instead of being the one frame the radio transmits over the burst.
void test_engine_manifest_counts_as_resource_for_companion_relay_deferral() {
    auto sender = makeNode(0x74, false, false);
    auto relay = makeNode(0x75, true, false);
    relay->engine->setCompanionLinkActive(true);
    relay->engine->onFrame(sealedManifestFrom(*sender, 200), Link::Lora, -70, 4, 2100);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relay_deferred);
    TEST_ASSERT_EQUAL_UINT32(0, relay->engine->stats().relayed);
}

void test_relay_priority_for_companion_traffic() {
    auto relay = makeNode(0x61, true, false);
    auto other = makeNode(0x62, false, false);

    // Idle: managed-flooding relays still happen normally.
    Frame announce;
    TEST_ASSERT_TRUE(other->engine->buildAnnounce(2000, announce));
    relay->engine->onFrame(announce, Link::Lora, -70, 4, 2100);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relayed);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_TRUE(relay->engine->outbox().at(0).relay);
    relay->engine->outbox().clear();

    // Companion active + a resource (media) frame in flight: relay copies are deferred, so the
    // phone's ACK TX and reception keep the airtime.
    relay->engine->noteCompanionActivity(3000);
    Frame resource;
    resource.type = FrameType::Resource;
    resource.ttl = kDefaultTtl;
    resource.src = other->id.nodeId();
    resource.dst = NodeId::broadcast();
    resource.seq = 7;
    resource.body_len = 0;
    relay->engine->onFrame(resource, Link::Lora, -70, 4, 3000);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relayed);  // unchanged
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relay_deferred);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)relay->engine->outbox().size());

    // Any other floodable frame is also deferred while the resource window is active.
    auto other2 = makeNode(0x63, false, false);
    Frame announce2;
    TEST_ASSERT_TRUE(other2->engine->buildAnnounce(3500, announce2));
    relay->engine->onFrame(announce2, Link::Lora, -70, 4, 3500);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relayed);
    TEST_ASSERT_EQUAL_UINT32(2, relay->engine->stats().relay_deferred);

    // Once the companion/resource windows expire (the resource window now spans the bridge's
    // paced-batch gaps), normal relaying resumes.
    auto other3 = makeNode(0x64, false, false);
    Frame announce3;
    TEST_ASSERT_TRUE(other3->engine->buildAnnounce(50000, announce3));
    relay->engine->onFrame(announce3, Link::Lora, -70, 4, 50000);
    TEST_ASSERT_EQUAL_UINT32(2, relay->engine->stats().relayed);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->outbox().size());
    relay->engine->outbox().clear();

    // A full outbox of relay copies must make room for an app-forwarded frame (which jumps the
    // queue and is never dropped behind relay work).
    for (uint32_t i = 0; i < Outbox::kCapacity + 2; ++i) {
        Frame ack;
        ack.type = FrameType::Ack;
        ack.ttl = kDefaultTtl;
        ack.src = other->id.nodeId();
        ack.dst = NodeId::broadcast();
        ack.seq = 100 + i;
        ack.body_len = 0;
        relay->engine->onFrame(ack, Link::Lora, -70, 4, 52000 + i * 100);
    }
    TEST_ASSERT_EQUAL_UINT32((unsigned)Outbox::kCapacity,
                              (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_TRUE(relay->engine->stats().relay_deferred >= 2);
    uint8_t encoded[kMtu];
    const size_t encoded_len = encodeAppAnnounceFrame(*relay, 4321, encoded, sizeof(encoded));
    TEST_ASSERT_TRUE(encoded_len > 0);
    TEST_ASSERT_TRUE(relay->engine->originateFromApp(encoded, encoded_len, 55000));
    TEST_ASSERT_EQUAL_UINT32((unsigned)Outbox::kCapacity,
                              (unsigned)relay->engine->outbox().size());
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().relay_evicted);
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().app_tx_frames);
    TEST_ASSERT_TRUE(relay->engine->stats().app_tx_airtime_ms > 0);
    bool app_present = false;
    for (size_t i = 0; i < relay->engine->outbox().size(); ++i) {
        if (!relay->engine->outbox().at(i).relay) app_present = true;
    }
    TEST_ASSERT_TRUE(app_present);

    // Sticky companion link: while an app is attached, relay copies are best-effort even between
    // paced resource batches. With the activity window lapsed but the link active, a queued frame
    // makes the next relay copy defer; relaying resumes once the link detaches.
    relay->engine->outbox().clear();
    relay->engine->setCompanionLinkActive(true);
    Frame link_ack1;
    link_ack1.type = FrameType::Ack;
    link_ack1.ttl = kDefaultTtl;
    link_ack1.src = other->id.nodeId();
    link_ack1.dst = NodeId::broadcast();
    link_ack1.seq = 200;
    link_ack1.body_len = 0;
    const uint32_t relayed_before_link = relay->engine->stats().relayed;
    relay->engine->onFrame(link_ack1, Link::Lora, -70, 4, 60000);
    // Outbox was empty at the relay decision: relayed normally even though the link is attached.
    TEST_ASSERT_EQUAL_UINT32(relayed_before_link + 1, relay->engine->stats().relayed);
    Frame link_ack2 = link_ack1;
    link_ack2.seq = 201;
    const uint32_t def_before = relay->engine->stats().relay_deferred;
    relay->engine->onFrame(link_ack2, Link::Lora, -70, 4, 60010);
    // Queue now holds a frame: with the companion link attached the next relay copy is deferred.
    TEST_ASSERT_EQUAL_UINT32(relayed_before_link + 1, relay->engine->stats().relayed);
    TEST_ASSERT_EQUAL_UINT32(def_before + 1, relay->engine->stats().relay_deferred);
    relay->engine->outbox().clear();
    relay->engine->setCompanionLinkActive(false);
    Frame link_ack3 = link_ack1;
    link_ack3.seq = 202;
    relay->engine->onFrame(link_ack3, Link::Lora, -70, 4, 70000);
    // Link detached: normal relaying resumes.
    TEST_ASSERT_EQUAL_UINT32(relayed_before_link + 2, relay->engine->stats().relayed);
}

void test_engine_channel_position() {
    auto a = makeNode(0x51, false, false, true);
    auto b = makeNode(0x52, true, false, true);
    uint8_t psk[32];
    std::memset(psk, 0x42, sizeof(psk));
    a->engine->setChannel("family", psk);
    b->engine->setChannel("family", psk);
    Frame a_announce;
    Frame b_announce;
    TEST_ASSERT_TRUE(a->engine->buildAnnounce(2000, a_announce));
    TEST_ASSERT_TRUE(b->engine->buildAnnounce(2000, b_announce));
    b->engine->onFrame(a_announce, Link::Lora, -50, 8, 2100);
    a->engine->onFrame(b_announce, Link::Lora, -51, 7, 2100);
    b->engine->outbox().clear();
    b->engine->events().clear();

    // A short channel message fits in one signed GroupMessage frame and is addressed to the
    // channel id (address-class bit set).
    AppMessage text;
    text.id = 0x1234;
    text.kind = MessageKind::Text;
    text.sent_at_ms = 1700000000000ull;
    text.has_text = true;
    text.text.len = 2;
    std::memcpy(text.text.data, "hi", 2);
    Frame channel_frame;
    TEST_ASSERT_TRUE(a->engine->buildChannelAppMessage(text, 0, 4000, channel_frame));
    TEST_ASSERT_TRUE(isChannelAddress(channel_frame.dst));
    TEST_ASSERT_TRUE(channel_frame.hasFlag(kFlagEncrypted));
    b->engine->onFrame(channel_frame, Link::Lora, -55, 7, 4100);
    const EngineEvent* channel_event = nullptr;
    for (size_t i = 0; i < b->engine->events().size(); ++i) {
        if (b->engine->events().at(i).type == EventType::AppMessage)
            channel_event = &b->engine->events().at(i);
    }
    TEST_ASSERT_NOT_NULL(channel_event);
    if (channel_event == nullptr) return;
    TEST_ASSERT_EQUAL_STRING("hi", channel_event->message.text.data);
    TEST_ASSERT_EQUAL_UINT32(0, b->engine->stats().decrypt_errors);

    // A position GroupMessage is larger than the MTU (64-byte signature); the engine must
    // fall back to a direct message rather than emitting an invalid frame.
    b->engine->events().clear();
    Position position;
    position.lat_e7 = 599137000;
    position.lon_e7 = 107522000;
    position.has_alt = true;
    position.alt_m = 45;
    position.timestamp_ms = 1700000000000ull;
    Frame frame;
    TEST_ASSERT_TRUE(a->engine->buildPosition(position, 0x77777777, 0, 5000, frame));
    TEST_ASSERT_TRUE(isUnicastAddress(frame.dst));
    b->engine->onFrame(frame, Link::Lora, -55, 7, 5100);
    const EngineEvent* position_event = nullptr;
    for (size_t i = 0; i < b->engine->events().size(); ++i) {
        if (b->engine->events().at(i).type == EventType::AppMessage)
            position_event = &b->engine->events().at(i);
    }
    TEST_ASSERT_NOT_NULL(position_event);
    if (position_event == nullptr) return;
    TEST_ASSERT_TRUE(position_event->message.kind == MessageKind::Position);
    TEST_ASSERT_EQUAL_INT(599137000, position_event->message.position.lat_e7);
}

void test_engine_store_forward_handshake() {
    auto relay = makeNode(0x61, true, true, true);
    auto d = makeNode(0x62, false, false, true);
    auto sender = makeNode(0x63, false, false);
    uint32_t stored_msg_ref = 0;
    {
        Frame frame = makeStoredCandidate(sender->id, d->id.nodeId(), 0xFEEDFACE, 77);
        stored_msg_ref = readU32Be(frame.body + 1);
        relay->engine->onFrame(frame, Link::Lora, -80, 3, 2000);
    }
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)relay->engine->store().size());
    // The addressee's announce triggers a StoreOffer.
    Frame d_announce;
    TEST_ASSERT_TRUE(d->engine->buildAnnounce(3000, d_announce));
    relay->engine->onFrame(d_announce, Link::Lora, -70, 4, 3100);
    const Frame* offer = nullptr;
    for (size_t i = 0; i < relay->engine->outbox().size(); ++i) {
        if (relay->engine->outbox().at(i).frame.type == FrameType::StoreOffer) {
            offer = &relay->engine->outbox().at(i).frame;
        }
    }
    TEST_ASSERT_NOT_NULL(offer);
    if (offer == nullptr) return;
    TEST_ASSERT_TRUE(offer->dst == d->id.nodeId());
    StoreOffer parsed_offer;
    TEST_ASSERT_TRUE(decodeStoreOffer(offer->body, offer->body_len, parsed_offer));
    TEST_ASSERT_EQUAL_UINT8(1, parsed_offer.count);
    TEST_ASSERT_EQUAL_UINT32(stored_msg_ref, parsed_offer.ids[0]);
    // Addressee replies with StoreWant, relay replays the original frame.
    d->engine->onFrame(*offer, Link::Lora, -70, 4, 3200);
    const Frame* want = nullptr;
    for (size_t i = 0; i < d->engine->outbox().size(); ++i) {
        if (d->engine->outbox().at(i).frame.type == FrameType::StoreWant) {
            want = &d->engine->outbox().at(i).frame;
        }
    }
    TEST_ASSERT_NOT_NULL(want);
    if (want == nullptr) return;
    TEST_ASSERT_TRUE(want->dst == relay->id.nodeId());
    relay->engine->outbox().clear();
    relay->engine->onFrame(*want, Link::Lora, -70, 4, 3300);
    const Frame* replay = nullptr;
    for (size_t i = 0; i < relay->engine->outbox().size(); ++i) {
        const Frame& f = relay->engine->outbox().at(i).frame;
        if (f.type == FrameType::Data && f.dst == d->id.nodeId()) replay = &f;
    }
    TEST_ASSERT_NOT_NULL(replay);
    if (replay == nullptr) return;
    TEST_ASSERT_EQUAL_UINT8(relay->engine->config().default_ttl, replay->ttl);
    TEST_ASSERT_EQUAL_UINT32(stored_msg_ref, readU32Be(replay->body + 1));
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned)relay->engine->store().size());
    TEST_ASSERT_EQUAL_UINT32(1, relay->engine->stats().store_delivered);
}

void test_engine_config_and_companion_views() {
    auto node = makeNode(0x71, true, true);
    TEST_ASSERT_TRUE(node->engine->applyConfig("node.name", "ridge-repeater"));
    TEST_ASSERT_EQUAL_STRING("ridge-repeater", node->engine->config().name);
    TEST_ASSERT_TRUE(node->engine->applyConfig("mesh.ttl", "7"));
    TEST_ASSERT_EQUAL_UINT8(7, node->engine->config().default_ttl);
    TEST_ASSERT_FALSE(node->engine->applyConfig("mesh.ttl", "99"));
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.profile", "LONG_FAST"));
    TEST_ASSERT_EQUAL_STRING("LONG_FAST", node->engine->config().profile->name);
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.tx_power", "30"));
    // Legal-region ceiling 27 dBm, board PA cap 22 dBm -> 22; never 14 and never 30.
    TEST_ASSERT_EQUAL_INT(22, node->engine->config().tx_power_dbm);
    // mesh.relay toggles managed-flood participation and the announce caps bit.
    TEST_ASSERT_TRUE(node->engine->config().relay_role);
    TEST_ASSERT_TRUE((node->engine->config().caps & kCapRelay) != 0);
    TEST_ASSERT_TRUE(node->engine->applyConfig("mesh.relay", "0"));
    TEST_ASSERT_FALSE(node->engine->config().relay_role);
    TEST_ASSERT_EQUAL_UINT16(0, node->engine->config().caps & kCapRelay);
    TEST_ASSERT_TRUE(node->engine->applyConfig("mesh.relay", "1"));
    TEST_ASSERT_TRUE(node->engine->config().relay_role);
    TEST_ASSERT_TRUE((node->engine->config().caps & kCapRelay) != 0);
    TEST_ASSERT_FALSE(node->engine->applyConfig("nope.nope", "1"));

    CompanionMsg ack;
    node->engine->fillHelloAck(ack);
    TEST_ASSERT_TRUE(ack.type == CompanionType::HelloAck);
    TEST_ASSERT_EQUAL_UINT8(1, ack.proto);
    TEST_ASSERT_TRUE(ack.node_id == node->id.nodeId());
    TEST_ASSERT_EQUAL_UINT16(kMtu, ack.max_frame);
    TEST_ASSERT_EQUAL_STRING("EU868", ack.region);
    TEST_ASSERT_EQUAL_STRING("LONG_FAST", ack.profile);

    CompanionMsg config;
    node->engine->fillConfig(config);
    TEST_ASSERT_TRUE(config.entry_count >= 8);
    CompanionMsg stats;
    node->engine->fillStats(stats);
    TEST_ASSERT_TRUE(stats.entry_count >= 6);

    // Companion Tx accepts a valid frame and queues it for transmission.
    Frame tx_frame;
    tx_frame.type = FrameType::Announce;
    tx_frame.ttl = kAnnounceTtl;
    tx_frame.src = node->id.nodeId();
    tx_frame.dst = NodeId::broadcast();
    tx_frame.seq = 99;
    Announce announce;
    announce.ident = node->id.publicIdentity();
    uint8_t unsigned_body[kAnnounceBodyLen];
    const size_t unsigned_len = encodeAnnounceUnsigned(announce, unsigned_body,
                                                       sizeof(unsigned_body));
    uint8_t payload[kMtu];
    const size_t payload_len = announceSignaturePayload(tx_frame.src, tx_frame.seq,
                                                         unsigned_body, unsigned_len, payload,
                                                         sizeof(payload));
    uint8_t signature[kSignatureLen];
    TEST_ASSERT_TRUE(node->id.sign(payload, payload_len, signature));
    tx_frame.body_len = (uint16_t)encodeAnnounceBody(announce, signature, tx_frame.body,
                                                     sizeof(tx_frame.body));
    uint8_t encoded[kMtu];
    const size_t encoded_len = tx_frame.encode(encoded, sizeof(encoded));
    node->engine->outbox().clear();
    TEST_ASSERT_TRUE(node->engine->originateFromApp(encoded, encoded_len, 5000));
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned)node->engine->outbox().size());
}

// --- Regulatory policy (v0.5.0) --------------------------------------------------------------
namespace {

const char* configValue(const CompanionMsg& msg, const char* key) {
    for (uint8_t i = 0; i < msg.entry_count; ++i) {
        if (std::strcmp(msg.entries[i].key, key) == 0) return msg.entries[i].value;
    }
    return nullptr;
}

}  // namespace

void test_region_table_v2() {
    struct RegionExpect {
        const char* name;
        uint32_t freq_khz;
        int8_t max_power_dbm;
        int8_t duty_cycle_pct;
        uint16_t bw_khz;
    };
    // Hardcoded normative values (docs/design/regulatory-and-regions.md §1; core util.rs).
    const RegionExpect expected[] = {
        {"EU868", 869525, 27, 10, 250}, {"EU433", 433920, 10, 10, 250},
        {"US915", 915000, 30, -1, 500}, {"AU915", 915000, 30, -1, 500},
        {"IN865", 865000, 30, -1, 250}, {"KR920", 920000, 23, -1, 250},
        {"AS923", 923200, 20, 10, 250},
    };
    for (const auto& e : expected) {
        const Region* region = regionByName(e.name);
        TEST_ASSERT_NOT_NULL(region);
        TEST_ASSERT_EQUAL_STRING(e.name, region->name);
        TEST_ASSERT_EQUAL_UINT32(e.freq_khz, region->freq_khz);
        TEST_ASSERT_EQUAL_INT(e.max_power_dbm, (int)region->max_power_dbm);
        TEST_ASSERT_EQUAL_INT(e.duty_cycle_pct, (int)region->duty_cycle_pct);
        TEST_ASSERT_EQUAL_UINT16(e.bw_khz, region->bw_khz);
    }
    TEST_ASSERT_TRUE(&kRegionEu433 == regionByName("EU433"));
    TEST_ASSERT_NULL(regionByName("EU999"));
    // Region names are unique and defaultRegion() resolves to a table entry.
    for (size_t i = 0; i < sizeof(expected) / sizeof(expected[0]); ++i) {
        for (size_t k = i + 1; k < sizeof(expected) / sizeof(expected[0]); ++k) {
            TEST_ASSERT_TRUE(std::strcmp(expected[i].name, expected[k].name) != 0);
        }
    }
    const Region& def = defaultRegion();
    TEST_ASSERT_NOT_NULL(regionByName(def.name));
    // Profiles are still resolvable and their bandwidths are the presets we claim.
    TEST_ASSERT_EQUAL_UINT16(500, profileByName("SHORT_TURBO")->bw_khz);
    TEST_ASSERT_EQUAL_UINT16(250, profileByName("MEDIUM_FAST")->bw_khz);
    TEST_ASSERT_EQUAL_UINT16(125, profileByName("LONG_SLOW")->bw_khz);
}

void test_profile_bandwidth_validation() {
    // SHORT_TURBO (500 kHz) is legal only in the 500 kHz regions (US915/AU915).
    for (const char* name : {"EU868", "EU433", "IN865", "KR920", "AS923"}) {
        const Region* region = regionByName(name);
        TEST_ASSERT_FALSE(profileFitsRegion(*profileByName("SHORT_TURBO"), *region));
        TEST_ASSERT_TRUE(profileFitsRegion(*profileByName("MEDIUM_FAST"), *region));
        TEST_ASSERT_TRUE(profileFitsRegion(*profileByName("LONG_FAST"), *region));
    }
    for (const char* name : {"US915", "AU915"}) {
        const Region* region = regionByName(name);
        TEST_ASSERT_TRUE(profileFitsRegion(*profileByName("SHORT_TURBO"), *region));
        TEST_ASSERT_TRUE(profileFitsRegion(*profileByName("MEDIUM_FAST"), *region));
    }
    // Engine rejects an illegal profile instead of silently clamping it.
    auto node = makeNode(0x72, false, false);
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.profile", "SHORT_TURBO"));
    TEST_ASSERT_EQUAL_STRING("MEDIUM_FAST", node->engine->config().profile->name);
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.region", "US915"));
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.profile", "SHORT_TURBO"));
    TEST_ASSERT_EQUAL_STRING("SHORT_TURBO", node->engine->config().profile->name);
    // A region change that invalidates the profile falls back safely (LONG_FAST on EU433).
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.region", "EU433"));
    TEST_ASSERT_EQUAL_STRING("LONG_FAST", node->engine->config().profile->name);
    TEST_ASSERT_EQUAL_STRING("EU433", node->engine->config().region->name);
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.region", "NOPE"));
}

void test_board_power_caps() {
    // Single source of truth: firmware/boards/board.h kPaCaps[].
    TEST_ASSERT_EQUAL_INT(15, board::paCapForBoard("t1000e")->max_tx_power_dbm);
    TEST_ASSERT_EQUAL_INT(22, board::paCapForBoard("rak4631_solar")->max_tx_power_dbm);
    TEST_ASSERT_EQUAL_INT(22, board::paCapForBoard("seeed_solar")->max_tx_power_dbm);
    TEST_ASSERT_EQUAL_INT(22, board::paCapForBoard("heltec_tracker")->max_tx_power_dbm);
    TEST_ASSERT_NULL(board::paCapForBoard("nope"));
    TEST_ASSERT_NULL(board::paCapForBoard(nullptr));
    TEST_ASSERT_EQUAL_INT(4, (int)board::kPaCapCount);
    // Default TX power is min(legal region max, board PA cap) for every board.
    const char* board_ids[] = {"t1000e", "rak4631_solar", "seeed_solar", "heltec_tracker"};
    for (const char* id : board_ids) {
        const int8_t cap = board::paCapForBoard(id)->max_tx_power_dbm;
        struct Case {
            const Region* region;
            int8_t expected;
        };
        const Case cases[] = {
            {&kRegionEu868, (int8_t)(cap < 27 ? cap : 27)},
            {&kRegionEu433, (int8_t)(cap < 10 ? cap : 10)},
            {&kRegionUs915, (int8_t)(cap < 30 ? cap : 30)},
            {&kRegionKr920, (int8_t)(cap < 23 ? cap : 23)},
            {&kRegionAs923, (int8_t)(cap < 20 ? cap : 20)},
        };
        for (const Case& c : cases) {
            TEST_ASSERT_EQUAL_INT(c.expected,
                                  effectivePowerDbm(*c.region, cap, kNoTxPowerOverrideDbm, false));
        }
    }
}

void test_effective_power_policy() {
    // Effective power is min(region legal max, board PA cap); an active override may rise only
    // up to the PA cap, never above it.
    TEST_ASSERT_EQUAL_INT(22, effectivePowerDbm(kRegionEu868, 22, kNoTxPowerOverrideDbm, false));
    TEST_ASSERT_EQUAL_INT(15, effectivePowerDbm(kRegionEu868, 15, kNoTxPowerOverrideDbm, false));
    TEST_ASSERT_EQUAL_INT(10, effectivePowerDbm(kRegionEu433, 22, kNoTxPowerOverrideDbm, false));
    // Under an override the power request may exceed the legal region max; only the PA cap
    // is absolute (contract §2.2: power = min(override request, hardware max)).
    TEST_ASSERT_EQUAL_INT(22, effectivePowerDbm(kRegionEu433, 22, 30, true));
    TEST_ASSERT_EQUAL_INT(22, effectivePowerDbm(kRegionUs915, 22, 30, true));
    TEST_ASSERT_EQUAL_INT(22, effectivePowerDbm(kRegionEu868, 22, 30, true));
    TEST_ASSERT_EQUAL_INT(15, effectivePowerDbm(kRegionEu868, 15, 30, true));
    // Without an active override, requests above the legal max are clamped to the legal max.
    TEST_ASSERT_EQUAL_INT(22, effectivePowerDbm(kRegionEu868, 22, 30, false));
    TEST_ASSERT_EQUAL_INT(15, effectivePowerDbm(kRegionEu868, 15, 30, false));
    // Reductions are always honoured, and -9 dBm is the radio floor.
    TEST_ASSERT_EQUAL_INT(10, effectivePowerDbm(kRegionEu868, 22, 10, false));
    TEST_ASSERT_EQUAL_INT(-9, effectivePowerDbm(kRegionEu868, 22, -9, false));
    // Override legality is judged from duty/frequency requests (contract §2.1).
    TEST_ASSERT_FALSE(overrideExceedsLegal(kRegionEu868, -1, 0));
    TEST_ASSERT_FALSE(overrideExceedsLegal(kRegionEu868, 10, kRegionEu868.freq_khz));
    TEST_ASSERT_FALSE(overrideExceedsLegal(kRegionEu868, 5, 0));   // reducing duty is legal
    TEST_ASSERT_TRUE(overrideExceedsLegal(kRegionEu868, 50, 0));
    TEST_ASSERT_TRUE(overrideExceedsLegal(kRegionEu868, -1, 869000));
    TEST_ASSERT_FALSE(overrideExceedsLegal(kRegionUs915, 100, 0));  // fair-use: no legal %
}

void test_duty_override_policy() {
    TEST_ASSERT_EQUAL_INT(10, (int)effectiveDutyPct(kRegionEu868, -1));
    TEST_ASSERT_EQUAL_INT(-1, (int)effectiveDutyPct(kRegionUs915, -1));
    TEST_ASSERT_EQUAL_INT(0, (int)effectiveDutyPct(kRegionEu868, 0));
    TEST_ASSERT_EQUAL_INT(100, (int)effectiveDutyPct(kRegionEu868, 100));
    TEST_ASSERT_EQUAL_INT(100, (int)effectiveDutyPct(kRegionEu868, 150));  // clamped
    AirtimeBudget legal;
    legal.configure(kRegionEu868);
    TEST_ASSERT_TRUE(legal.enabled());
    TEST_ASSERT_FALSE(legal.blocksAllTx());
    TEST_ASSERT_EQUAL_UINT32(360000, legal.capacityMs());
    AirtimeBudget full;
    full.configure(kRegionEu868, 100);
    TEST_ASSERT_EQUAL_INT(100, (int)full.dutyPct());
    TEST_ASSERT_EQUAL_UINT32(3600000, full.capacityMs());  // 100 % of an hour
    full.reset(0);
    TEST_ASSERT_TRUE(full.tryConsume(3600000, 0));
    TEST_ASSERT_FALSE(full.tryConsume(1, 0));
    AirtimeBudget silent;
    silent.configure(kRegionEu868, 0);
    TEST_ASSERT_TRUE(silent.enabled());
    TEST_ASSERT_TRUE(silent.blocksAllTx());
    TEST_ASSERT_EQUAL_UINT32(0, silent.capacityMs());
    TEST_ASSERT_FALSE(silent.tryConsume(1, 0));
    AirtimeBudget reduced;
    reduced.configure(kRegionEu868, 5);
    TEST_ASSERT_EQUAL_UINT32(180000, reduced.capacityMs());
    // Fair-use regions stay unlimited unless an override imposes a limit.
    AirtimeBudget fair;
    fair.configure(kRegionUs915);
    TEST_ASSERT_FALSE(fair.enabled());
    TEST_ASSERT_TRUE(fair.tryConsume(1000000, 0));
    fair.configure(kRegionUs915, 0);
    TEST_ASSERT_TRUE(fair.enabled());
    TEST_ASSERT_TRUE(fair.blocksAllTx());

    // Companion-originated traffic must obey duty=0 without touching queued/airtime counters.
    {
        EngineConfig config = defaultEngineConfig(0x91, false, false, false);
        config.duty_override_pct = 0;
        auto node = makeNodeWithConfig(0x91, config);
        Frame frame = makeStoredCandidate(node->id, NodeId(1, 2, 3, 4, 5, 6, 7, 8),
                                          0x12345678, 1);
        uint8_t encoded[kMtu];
        const size_t len = frame.encode(encoded, sizeof(encoded));
        TEST_ASSERT_TRUE(len > 0);
        TEST_ASSERT_FALSE(node->engine->originateFromApp(encoded, len, 2000));
        TEST_ASSERT_EQUAL_UINT32(0, (unsigned)node->engine->outbox().size());
        TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().budget_drops);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().app_tx_airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().app_tx_frames);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().tx_frames);
    }

    // Exhaust the real engine bucket through the app path. The accepted count proves exactly one
    // charge per frame; rejected traffic must not increment either airtime counter.
    {
        EngineConfig config = defaultEngineConfig(0x92, false, false, false);
        config.profile = &kLongSlow;
        auto node = makeNodeWithConfig(0x92, config);
        uint8_t encoded[kMtu];
        size_t len = 0;
        uint32_t accepted = 0;
        bool rejected = false;
        for (uint32_t seq = 1; seq <= 64; ++seq) {
            Frame frame = makeStoredCandidate(node->id, NodeId(1, 2, 3, 4, 5, 6, 7, 8),
                                              0x10203040, seq);
            frame.body_len = kMaxBody;  // exercise the 240-byte MTU and exhaust deterministically
            len = frame.encode(encoded, sizeof(encoded));
            TEST_ASSERT_TRUE(len > 0);
            if (!node->engine->originateFromApp(encoded, len, 2000)) {
                rejected = true;
                break;
            }
            ++accepted;
            node->engine->outbox().clear();
        }
        const uint32_t per_frame = loraAirtimeMs(kLongSlow, len);
        const uint32_t expected_accepted = 360000u / per_frame;
        TEST_ASSERT_TRUE(rejected);
        TEST_ASSERT_EQUAL_UINT32(expected_accepted, accepted);
        TEST_ASSERT_EQUAL_UINT32(accepted, node->engine->stats().app_tx_frames);
        TEST_ASSERT_EQUAL_UINT32(accepted, node->engine->stats().tx_frames);
        TEST_ASSERT_EQUAL_UINT32(accepted * per_frame, node->engine->stats().airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(accepted * per_frame, node->engine->stats().app_tx_airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().budget_drops);
        TEST_ASSERT_EQUAL_UINT32(0, (unsigned)node->engine->outbox().size());
    }

    // Critical battery blocks app Data but retains the existing signed-announce exception. The
    // accepted announce must consume exactly one frame's duty/airtime, not bypass the budget.
    {
        auto node = makeNode(0x93, false, false);
        BatteryReading critical;
        critical.valid = true;
        critical.battery_mv = kCriticalBatteryMv - 1;
        node->engine->setBattery(critical, 2000);
        Frame data = makeStoredCandidate(node->id, NodeId(1, 2, 3, 4, 5, 6, 7, 8),
                                         0x55667788, 1);
        uint8_t encoded[kMtu];
        size_t len = data.encode(encoded, sizeof(encoded));
        TEST_ASSERT_FALSE(node->engine->originateFromApp(encoded, len, 2001));
        TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().dropped);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().budget_drops);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->stats().app_tx_frames);

        len = encodeAppAnnounceFrame(*node, 2, encoded, sizeof(encoded));
        TEST_ASSERT_TRUE(len > 0);
        TEST_ASSERT_TRUE(node->engine->originateFromApp(encoded, len, 2001));
        TEST_ASSERT_EQUAL_UINT32(1, (unsigned)node->engine->outbox().size());
        TEST_ASSERT_TRUE(node->engine->outbox().at(0).frame.type == FrameType::Announce);
        const uint32_t expected_airtime = loraAirtimeMs(*node->engine->config().profile, len);
        TEST_ASSERT_EQUAL_UINT32(expected_airtime, node->engine->stats().airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(expected_airtime, node->engine->stats().app_tx_airtime_ms);
        TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().app_tx_frames);
        TEST_ASSERT_EQUAL_UINT32(1, node->engine->stats().tx_frames);
    }
}

void test_frequency_override_and_config() {
    TEST_ASSERT_TRUE(validateFrequencyKhz(150000));
    TEST_ASSERT_TRUE(validateFrequencyKhz(433920));
    TEST_ASSERT_TRUE(validateFrequencyKhz(869525));
    TEST_ASSERT_TRUE(validateFrequencyKhz(960000));
    TEST_ASSERT_FALSE(validateFrequencyKhz(149999));
    TEST_ASSERT_FALSE(validateFrequencyKhz(960001));
    TEST_ASSERT_FALSE(validateFrequencyKhz(0));  // 0 means "clear override", not a frequency
    TEST_ASSERT_EQUAL_UINT32(869525, effectiveFrequencyKhz(kRegionEu868, 0));
    TEST_ASSERT_EQUAL_UINT32(433920, effectiveFrequencyKhz(kRegionEu868, 433920));

    auto node = makeNode(0x73, false, false);
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.frequency", "433920"));
    TEST_ASSERT_EQUAL_UINT32(433920, node->engine->config().frequency_override_khz);
    TEST_ASSERT_EQUAL_UINT32(433920, node->engine->effectiveFrequencyKhzValue());
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.frequency", "149999"));
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.frequency", "960001"));
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.frequency", "0"));
    TEST_ASSERT_EQUAL_UINT32(0, node->engine->config().frequency_override_khz);
    // Duty override keys and their reflection in companion Config/Stats.
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.duty_override", "101"));
    TEST_ASSERT_FALSE(node->engine->applyConfig("radio.duty_override", "-2"));
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.duty_override", "100"));
    TEST_ASSERT_EQUAL_INT(100, (int)node->engine->config().duty_override_pct);
    TEST_ASSERT_TRUE(node->engine->overrideActive());
    TEST_ASSERT_EQUAL_STRING(kRegulatoryOverrideWarning, node->engine->overrideWarning());
    CompanionMsg config;
    node->engine->fillConfig(config);
    TEST_ASSERT_EQUAL_STRING("100", configValue(config, "radio.duty_override"));
    TEST_ASSERT_EQUAL_STRING("0", configValue(config, "radio.frequency"));
    CompanionMsg stats;
    node->engine->fillStats(stats);
    TEST_ASSERT_EQUAL_STRING("1", configValue(stats, "override_active"));
    TEST_ASSERT_EQUAL_STRING("100", configValue(stats, "duty_pct"));
    TEST_ASSERT_EQUAL_STRING("22", configValue(stats, "tx_power_dbm"));
    // Clearing the override returns to the legal duty and legal-max power.
    TEST_ASSERT_TRUE(node->engine->applyConfig("radio.duty_override", "-1"));
    TEST_ASSERT_FALSE(node->engine->overrideActive());
    TEST_ASSERT_NULL(node->engine->overrideWarning());
    CompanionMsg stats_after;
    node->engine->fillStats(stats_after);
    TEST_ASSERT_EQUAL_STRING("10", configValue(stats_after, "duty_pct"));
    TEST_ASSERT_EQUAL_STRING("0", configValue(stats_after, "override_active"));
}

void test_regulatory_override_persistence() {
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x81, defaultEngineConfig(0x81, false, false, false),
                                       &storage);
        TEST_ASSERT_TRUE(node->engine->applyConfig("radio.duty_override", "100"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("radio.tx_power", "30"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("radio.frequency", "869000"));
        TEST_ASSERT_TRUE(node->engine->overrideActive());
        TEST_ASSERT_EQUAL_INT(22, node->engine->config().tx_power_dbm);  // board cap
    }
    // A fresh boot with the same storage restores the override and policy.
    auto restored = makeNodeWithConfig(0x82, defaultEngineConfig(0x82, false, false, false),
                                       &storage);
    TEST_ASSERT_EQUAL_INT(100, (int)restored->engine->config().duty_override_pct);
    TEST_ASSERT_EQUAL_INT(30, (int)restored->engine->config().power_override_dbm);
    TEST_ASSERT_EQUAL_UINT32(869000, restored->engine->config().frequency_override_khz);
    TEST_ASSERT_TRUE(restored->engine->overrideActive());
    TEST_ASSERT_EQUAL_INT(100, (int)restored->engine->effectiveDutyPctValue());
    TEST_ASSERT_EQUAL_INT(22, restored->engine->config().tx_power_dbm);
    TEST_ASSERT_NOT_NULL(restored->engine->overrideWarning());
    // Disable in two steps (frequency, then duty); policy returns to the legal maxima.
    TEST_ASSERT_TRUE(restored->engine->applyConfig("radio.frequency", "0"));
    TEST_ASSERT_TRUE(restored->engine->applyConfig("radio.duty_override", "-1"));
    TEST_ASSERT_FALSE(restored->engine->overrideActive());
    TEST_ASSERT_NULL(restored->engine->overrideWarning());
    TEST_ASSERT_EQUAL_INT(10, (int)restored->engine->effectiveDutyPctValue());
    TEST_ASSERT_EQUAL_INT(22, restored->engine->config().tx_power_dbm);
}

void test_relay_config_persistence() {
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x83, defaultEngineConfig(0x83, true, false, false),
                                       &storage);
        TEST_ASSERT_TRUE(node->engine->config().relay_role);
        TEST_ASSERT_TRUE((node->engine->config().caps & kCapRelay) != 0);
        TEST_ASSERT_TRUE(node->engine->applyConfig("mesh.relay", "0"));
        TEST_ASSERT_FALSE(node->engine->config().relay_role);
    }
    // A fresh boot with the same storage restores mesh.relay=0 and clears the caps bit.
    auto restored = makeNodeWithConfig(0x83, defaultEngineConfig(0x83, true, false, false),
                                       &storage);
    TEST_ASSERT_FALSE(restored->engine->config().relay_role);
    TEST_ASSERT_EQUAL_UINT16(0, restored->engine->config().caps & kCapRelay);
    CompanionMsg config;
    restored->engine->fillConfig(config);
    TEST_ASSERT_EQUAL_STRING("0", configValue(config, "mesh.relay"));
    // Re-enabling at runtime restores the caps bit and is persisted again.
    TEST_ASSERT_TRUE(restored->engine->applyConfig("mesh.relay", "1"));
    TEST_ASSERT_TRUE(restored->engine->config().relay_role);
    TEST_ASSERT_TRUE((restored->engine->config().caps & kCapRelay) != 0);
}


// --- Hardware status indicators (unreleased working-tree change on top of v0.7.2) -------------
namespace {

struct IndicatorTrace {
    int light_pulses = 0;
    int sound_pulses = 0;
    uint32_t light_ms = 0;
};

IndicatorCaps fullIndicatorCaps() {
    IndicatorCaps caps;
    caps.light = true;
    caps.sound = true;
    caps.charging_sense = true;
    return caps;
}

IndicatorPolicy audiblePolicy() {
    IndicatorPolicy policy;
    policy.led = true;
    policy.sound = true;
    policy.quiet = false;
    policy.heartbeat = false;
    return policy;
}

// Plays `event` at t=100 ms and samples the outputs once per millisecond for `duration_ms`.
// No sleeps: time is injected, which is how the firmware drives it too.
IndicatorTrace traceIndicator(IndicatorEvent event, const IndicatorCaps& caps,
                              const IndicatorPolicy& policy, uint32_t duration_ms = 3000) {
    Indicators indicators;
    indicators.begin(caps, 0);
    indicators.setPolicy(policy);
    indicators.play(event, 100);
    IndicatorTrace trace;
    bool prev_light = false;
    bool prev_sound = false;
    for (uint32_t t = 100; t < 100 + duration_ms; ++t) {
        const IndicatorOutput out = indicators.update(t);
        if (out.light && !prev_light) ++trace.light_pulses;
        if (out.sound && !prev_sound) ++trace.sound_pulses;
        if (out.light) ++trace.light_ms;
        prev_light = out.light;
        prev_sound = out.sound;
    }
    return trace;
}

}  // namespace

void test_indicator_pattern_lifecycle() {
    Indicators indicators;
    IndicatorPolicy policy = audiblePolicy();
    policy.sound = true;
    indicators.begin(fullIndicatorCaps(), 0);
    indicators.setPolicy(policy);

    // Boot holds the light on (device-on indication) until another event arrives.
    indicators.play(IndicatorEvent::Boot, 0);
    TEST_ASSERT_TRUE(indicators.busy());
    TEST_ASSERT_TRUE(indicators.update(0).light);
    TEST_ASSERT_TRUE(indicators.update(5000).light);
    TEST_ASSERT_FALSE(indicators.update(5000).sound);

    // Ready preempts Boot: two 80 ms pulses with a 150 ms gap; the first pulse chirps.
    indicators.play(IndicatorEvent::Ready, 5000);
    TEST_ASSERT_TRUE(indicators.update(5000).light);
    TEST_ASSERT_TRUE(indicators.update(5000).sound);
    TEST_ASSERT_TRUE(indicators.update(5079).light);
    TEST_ASSERT_FALSE(indicators.update(5080).light);   // gap
    TEST_ASSERT_FALSE(indicators.update(5199).light);
    TEST_ASSERT_TRUE(indicators.update(5200).light);    // second pulse
    TEST_ASSERT_FALSE(indicators.update(5280).light);   // pattern finished, idle
    TEST_ASSERT_FALSE(indicators.busy());
}

void test_indicator_event_patterns() {
    const IndicatorCaps caps = fullIndicatorCaps();
    const IndicatorPolicy policy = audiblePolicy();
    struct Expect {
        IndicatorEvent event;
        int light_pulses;
        int sound_pulses;
    };
    // Documented pattern table (docs/design/indicators.md §3): pulse counts are the contract.
    const Expect cases[] = {
        {IndicatorEvent::Ready, 2, 1},
        {IndicatorEvent::LinkUp, 1, 0},
        {IndicatorEvent::CompanionConnected, 2, 0},
        {IndicatorEvent::DirectMessage, 3, 2},
        {IndicatorEvent::ChannelMessage, 2, 1},
        {IndicatorEvent::Delivery, 1, 1},
        {IndicatorEvent::TxDenied, 4, 3},
        {IndicatorEvent::LowBattery, 3, 1},
        {IndicatorEvent::CriticalBattery, 5, 2},
        {IndicatorEvent::ChargeComplete, 3, 1},
        {IndicatorEvent::ButtonPress, 1, 0},
        {IndicatorEvent::ButtonLongPress, 2, 1},
        {IndicatorEvent::Error, 4, 1},
    };
    for (const Expect& c : cases) {
        const IndicatorTrace trace = traceIndicator(c.event, caps, policy, 2500);
        TEST_ASSERT_EQUAL_INT(c.light_pulses, trace.light_pulses);
        TEST_ASSERT_EQUAL_INT(c.sound_pulses, trace.sound_pulses);
    }
    // Distinct events must be distinguishable by their light pattern (count or on-time), not just
    // by colour. Direct (3 short) and channel (2 short) differ; delivery is one long pulse.
    const IndicatorTrace direct = traceIndicator(IndicatorEvent::DirectMessage, caps, policy);
    const IndicatorTrace channel = traceIndicator(IndicatorEvent::ChannelMessage, caps, policy);
    const IndicatorTrace delivery = traceIndicator(IndicatorEvent::Delivery, caps, policy);
    TEST_ASSERT_TRUE(direct.light_pulses != channel.light_pulses);
    TEST_ASSERT_TRUE(delivery.light_ms > direct.light_ms / 2);
}

void test_indicator_quiet_and_sound_policy() {
    const IndicatorCaps caps = fullIndicatorCaps();
    IndicatorPolicy quiet = audiblePolicy();
    quiet.quiet = true;
    // Silent mode: no light, no sound, no queueing.
    const IndicatorTrace silent = traceIndicator(IndicatorEvent::DirectMessage, caps, quiet, 1000);
    TEST_ASSERT_EQUAL_INT(0, silent.light_pulses);
    TEST_ASSERT_EQUAL_INT(0, silent.sound_pulses);
    const IndicatorTrace silent_button =
        traceIndicator(IndicatorEvent::ButtonPress, caps, quiet, 200);
    TEST_ASSERT_EQUAL_INT(0, silent_button.light_pulses);

    // Sound muted, light still works.
    IndicatorPolicy muted = audiblePolicy();
    muted.sound = false;
    const IndicatorTrace no_sound =
        traceIndicator(IndicatorEvent::DirectMessage, caps, muted, 2000);
    TEST_ASSERT_EQUAL_INT(3, no_sound.light_pulses);
    TEST_ASSERT_EQUAL_INT(0, no_sound.sound_pulses);

    // Light disabled, sound still works (a sound-only board).
    IndicatorPolicy dark = audiblePolicy();
    dark.led = false;
    const IndicatorTrace no_light =
        traceIndicator(IndicatorEvent::DirectMessage, caps, dark, 2000);
    TEST_ASSERT_EQUAL_INT(0, no_light.light_pulses);
    TEST_ASSERT_EQUAL_INT(2, no_light.sound_pulses);

    // Turning quiet on mid-pattern silences immediately and clears the queue.
    Indicators indicators;
    indicators.begin(caps, 0);
    indicators.setPolicy(audiblePolicy());
    indicators.play(IndicatorEvent::DirectMessage, 0);
    TEST_ASSERT_TRUE(indicators.update(0).light);
    IndicatorPolicy now_quiet = audiblePolicy();
    now_quiet.quiet = true;
    indicators.setPolicy(now_quiet);
    const IndicatorOutput after = indicators.update(10);
    TEST_ASSERT_FALSE(after.light);
    TEST_ASSERT_FALSE(after.sound);
    TEST_ASSERT_FALSE(indicators.busy());
}

void test_indicator_no_hardware() {
    // A board without LED and buzzer compiles and behaves as "no indicator": nothing is queued,
    // nothing is driven, and no call blocks or crashes.
    Indicators indicators;
    IndicatorCaps none;
    indicators.begin(none, 0);
    indicators.setPolicy(audiblePolicy());
    const IndicatorEvent events[] = {
        IndicatorEvent::Boot,        IndicatorEvent::Ready,
        IndicatorEvent::DirectMessage, IndicatorEvent::TxDenied,
        IndicatorEvent::CriticalBattery, IndicatorEvent::ChargeComplete,
        IndicatorEvent::ButtonPress, IndicatorEvent::Error,
    };
    for (IndicatorEvent event : events) {
        indicators.play(event, 0);
    }
    for (uint32_t t = 0; t < 5000; t += 100) {
        const IndicatorOutput out = indicators.update(t);
        TEST_ASSERT_FALSE(out.light);
        TEST_ASSERT_FALSE(out.sound);
    }
    TEST_ASSERT_FALSE(indicators.busy());

    // Charge-complete is ignored on a board with no charge-status pin, even with a light.
    Indicators no_charge_sense;
    IndicatorCaps caps;
    caps.light = true;
    no_charge_sense.begin(caps, 0);
    no_charge_sense.setPolicy(audiblePolicy());
    no_charge_sense.play(IndicatorEvent::ChargeComplete, 0);
    TEST_ASSERT_FALSE(no_charge_sense.busy());
}

void test_indicator_heartbeat_and_priority() {
    IndicatorCaps caps;
    caps.light = true;
    IndicatorPolicy heartbeat;
    heartbeat.led = true;
    heartbeat.sound = false;
    heartbeat.heartbeat = true;

    // Idle heartbeat: one 10 ms flash every 10 s, disabled by policy.
    Indicators indicators;
    indicators.begin(caps, 0);
    indicators.setPolicy(heartbeat);
    TEST_ASSERT_FALSE(indicators.update(0).light);
    TEST_ASSERT_FALSE(indicators.update(9999).light);
    TEST_ASSERT_TRUE(indicators.update(10000).light);
    TEST_ASSERT_TRUE(indicators.update(10005).light);   // held for the 10 ms pulse
    TEST_ASSERT_FALSE(indicators.update(10011).light);
    TEST_ASSERT_TRUE(indicators.update(20000).light);

    heartbeat.heartbeat = false;
    Indicators no_heartbeat;
    no_heartbeat.begin(caps, 0);
    no_heartbeat.setPolicy(heartbeat);
    for (uint32_t t = 0; t <= 30000; t += 500) {
        TEST_ASSERT_FALSE(no_heartbeat.update(t).light);
    }

    // Priority: a high-priority event preempts, a lower one queues and plays afterwards.
    Indicators prio;
    prio.begin(fullIndicatorCaps(), 0);
    prio.setPolicy(audiblePolicy());
    prio.play(IndicatorEvent::LinkUp, 0);
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::LinkUp, (int)prio.activeEvent());
    prio.play(IndicatorEvent::DirectMessage, 10);  // higher priority: preempts
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::DirectMessage, (int)prio.activeEvent());
    prio.play(IndicatorEvent::ChannelMessage, 20);  // lower/equal: queued
    prio.play(IndicatorEvent::TxDenied, 30);        // higher: preempts again
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::TxDenied, (int)prio.activeEvent());
    // TxDenied (4 pulses) then the queued channel message (2 pulses) total 6.
    int pulses = 0;
    bool prev = false;
    for (uint32_t t = 30; t < 3000; ++t) {
        const IndicatorOutput out = prio.update(t);
        if (out.light && !prev) ++pulses;
        prev = out.light;
    }
    TEST_ASSERT_EQUAL_INT(6, pulses);

    // Stale queued events are dropped: a burst must not replay long after the fact.
    Indicators stale;
    stale.begin(caps, 0);
    stale.setPolicy(audiblePolicy());
    stale.play(IndicatorEvent::LinkUp, 0);           // active (40 ms)
    stale.play(IndicatorEvent::ChannelMessage, 10);  // queued
    (void)stale.update(0);
    // The caller was stalled past the queue age limit: the queued message is dropped, not replayed.
    const IndicatorOutput late = stale.update(6000);
    TEST_ASSERT_FALSE(late.light);
    TEST_ASSERT_FALSE(stale.busy());
}

void test_indicator_event_mapping() {
    EngineEvent event;
    event.type = EventType::LowBattery;
    std::snprintf(event.detail, sizeof(event.detail), "%s", "critical");
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::CriticalBattery,
                          (int)indicatorEventForEngineEvent(event, false));
    std::snprintf(event.detail, sizeof(event.detail), "%s", "low");
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::LowBattery,
                          (int)indicatorEventForEngineEvent(event, false));

    event = EngineEvent{};
    event.type = EventType::AppMessage;
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::DirectMessage,
                          (int)indicatorEventForEngineEvent(event, false));
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::ChannelMessage,
                          (int)indicatorEventForEngineEvent(event, true));

    event = EngineEvent{};
    event.type = EventType::StoreDelivered;
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::Delivery,
                          (int)indicatorEventForEngineEvent(event, false));
    event.type = EventType::Error;
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::Error,
                          (int)indicatorEventForEngineEvent(event, false));
    event.type = EventType::Announce;
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::LinkUp,
                          (int)indicatorEventForEngineEvent(event, false));
    event.type = EventType::GpsFix;
    TEST_ASSERT_EQUAL_INT((int)IndicatorEvent::None,
                          (int)indicatorEventForEngineEvent(event, false));
}

void test_indicator_config_roundtrip() {
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x84, defaultEngineConfig(0x84, true, false, false),
                                       &storage);
        // Engine defaults are conservative; the board bootstrap raises sound/heartbeat.
        TEST_ASSERT_TRUE(node->engine->config().ui_led);
        TEST_ASSERT_FALSE(node->engine->config().ui_sound);
        TEST_ASSERT_FALSE(node->engine->config().ui_quiet);
        TEST_ASSERT_FALSE(node->engine->config().ui_heartbeat);

        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.led", "0"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.sound", "1"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.quiet", "1"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.heartbeat", "1"));
        // ui.* values are 0/1; any other value is treated as "0" like the other boolean keys.
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.led", "yes"));
        TEST_ASSERT_FALSE(node->engine->config().ui_led);
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.led", "0"));
        TEST_ASSERT_FALSE(node->engine->config().ui_led);

        CompanionMsg config;
        node->engine->fillConfig(config);
        TEST_ASSERT_EQUAL_INT((int)kCompanionMaxEntries, (int)config.entry_count);
        TEST_ASSERT_EQUAL_STRING("0", configValue(config, "ui.led"));
        TEST_ASSERT_EQUAL_STRING("1", configValue(config, "ui.sound"));
        TEST_ASSERT_EQUAL_STRING("1", configValue(config, "ui.quiet"));
        TEST_ASSERT_EQUAL_STRING("1", configValue(config, "ui.heartbeat"));
    }
    // A fresh boot with the same storage restores the ui.* keys.
    auto restored = makeNodeWithConfig(0x84, defaultEngineConfig(0x84, true, false, false),
                                       &storage);
    TEST_ASSERT_FALSE(restored->engine->config().ui_led);
    TEST_ASSERT_TRUE(restored->engine->config().ui_sound);
    TEST_ASSERT_TRUE(restored->engine->config().ui_quiet);
    TEST_ASSERT_TRUE(restored->engine->config().ui_heartbeat);
    CompanionMsg config;
    restored->engine->fillConfig(config);
    TEST_ASSERT_EQUAL_STRING("1", configValue(config, "ui.sound"));
}

void test_indicator_config_v3_migration() {
    // A v3 blob (no ui.* byte) must still load: protocol/mesh keys are restored and the ui.* keys
    // keep the board/bootstrap defaults instead of being reset.
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x85, defaultEngineConfig(0x85, true, false, false),
                                       &storage);
        TEST_ASSERT_TRUE(node->engine->applyConfig("mesh.relay", "0"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("radio.duty_override", "100"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.led", "0"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.sound", "1"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.quiet", "1"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.heartbeat", "1"));
    }
    uint8_t v5[112];
    size_t v5_len = 0;
    TEST_ASSERT_TRUE(storage.load("om_cfg.bin", v5, sizeof(v5), v5_len));
    TEST_ASSERT_EQUAL_UINT32(101, (unsigned long)v5_len);
    TEST_ASSERT_EQUAL_UINT8(5, v5[3]);

    // Downgrade the persisted file to the v3 layout: same bytes through mesh.relay, version 3,
    // no UI flags byte, CRC32 over the 87-byte body.
    uint8_t v3[96];
    std::memset(v3, 0, sizeof(v3));
    std::memcpy(v3, v5, 87);
    v3[3] = 3;
    const uint32_t v3_crc = crc32(v3, 87);
    writeU32Be(v3 + 87, v3_crc);
    TEST_ASSERT_TRUE(storage.save("om_cfg.bin", v3, 91));

    // New engine with board-style defaults (sound/heartbeat raised, led on, quiet off): the v3
    // load must not clobber them.
    EngineConfig config = defaultEngineConfig(0x86, true, false, false);
    config.ui_led = true;
    config.ui_sound = true;
    config.ui_quiet = false;
    config.ui_heartbeat = true;
    auto migrated = makeNodeWithConfig(0x86, config, &storage);
    TEST_ASSERT_FALSE(migrated->engine->config().relay_role);  // v3 field restored
    TEST_ASSERT_EQUAL_INT(100, (int)migrated->engine->config().duty_override_pct);
    TEST_ASSERT_TRUE(migrated->engine->config().ui_led);        // bootstrap defaults kept
    TEST_ASSERT_TRUE(migrated->engine->config().ui_sound);
    TEST_ASSERT_FALSE(migrated->engine->config().ui_quiet);
    TEST_ASSERT_TRUE(migrated->engine->config().ui_heartbeat);

    // Writing again migrates the file to v5 (101 bytes) and a fresh boot reads the new flags.
    TEST_ASSERT_TRUE(migrated->engine->applyConfig("ui.quiet", "1"));
    uint8_t rewritten[112];
    size_t rewritten_len = 0;
    TEST_ASSERT_TRUE(storage.load("om_cfg.bin", rewritten, sizeof(rewritten), rewritten_len));
    TEST_ASSERT_EQUAL_UINT32(101, (unsigned long)rewritten_len);
    TEST_ASSERT_EQUAL_UINT8(5, rewritten[3]);
    auto reloaded = makeNodeWithConfig(0x86, config, &storage);
    TEST_ASSERT_TRUE(reloaded->engine->config().ui_quiet);
}

void test_indicator_cooldown_and_queue_bounds() {
    // Cooldowns suppress immediate repeats; the queue is bounded (newest request dropped).
    const IndicatorCaps caps = fullIndicatorCaps();
    IndicatorPolicy policy = audiblePolicy();
    policy.sound = false;

    Indicators indicators;
    indicators.begin(caps, 0);
    indicators.setPolicy(policy);
    indicators.play(IndicatorEvent::DirectMessage, 0);
    uint32_t t = 0;
    while (indicators.busy() && t < 5000) {
        indicators.update(t);
        t += 10;
    }
    TEST_ASSERT_FALSE(indicators.busy());
    const uint32_t finished_at = t;

    // DirectMessage has an 800 ms cooldown; a repeat inside the window is ignored.
    indicators.play(IndicatorEvent::DirectMessage, finished_at + 100);
    TEST_ASSERT_FALSE(indicators.busy());
    // Once the window has passed the same event plays again.
    indicators.play(IndicatorEvent::DirectMessage, finished_at + 2000);
    TEST_ASSERT_TRUE(indicators.busy());

    // A long high-priority pattern plus more distinct low-priority requests than the queue holds:
    // at most kQueueCapacity are kept, so the drain stays bounded.
    Indicators bounded;
    bounded.begin(caps, 0);
    bounded.setPolicy(policy);
    bounded.play(IndicatorEvent::CriticalBattery, 0);  // priority 9, ~1.4 s
    TEST_ASSERT_TRUE(bounded.busy());
    bounded.play(IndicatorEvent::DirectMessage, 10);   // 3 light pulses
    bounded.play(IndicatorEvent::ChannelMessage, 20);  // 2
    bounded.play(IndicatorEvent::Delivery, 30);        // 1
    bounded.play(IndicatorEvent::TxDenied, 40);        // 4
    bounded.play(IndicatorEvent::Error, 50);           // 4 -> dropped (queue full)

    int light_pulses = 0;
    bool prev_light = false;
    for (uint32_t now = 0; now < 20000; ++now) {
        const IndicatorOutput out = bounded.update(now);
        if (out.light && !prev_light) ++light_pulses;
        prev_light = out.light;
        if (!bounded.busy() && now > 2000) break;
    }
    // CriticalBattery(5) + Direct(3) + Channel(2) + Delivery(1) + TxDenied(4) = 15.
    TEST_ASSERT_EQUAL_INT(15, light_pulses);
}

void test_indicator_config_v2_migration() {
    // A v2 blob (no mesh.relay byte, no ui.* byte) must load without clobbering the bootstrap
    // defaults, like the v3 path.
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x87, defaultEngineConfig(0x87, true, false, false),
                                       &storage);
        TEST_ASSERT_TRUE(node->engine->applyConfig("radio.duty_override", "55"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("ui.led", "0"));
    }
    uint8_t v5[112];
    size_t v5_len = 0;
    TEST_ASSERT_TRUE(storage.load("om_cfg.bin", v5, sizeof(v5), v5_len));
    TEST_ASSERT_EQUAL_UINT32(101, (unsigned long)v5_len);
    TEST_ASSERT_EQUAL_UINT8(5, v5[3]);

    // Downgrade to the v2 layout: identical bytes through the frequency override (86-byte body),
    // version 2, CRC32 over that body; the relay, UI and page-cache bytes do not exist yet.
    uint8_t v2[96];
    std::memset(v2, 0, sizeof(v2));
    std::memcpy(v2, v5, 86);
    v2[3] = 2;
    const uint32_t v2_crc = crc32(v2, 86);
    writeU32Be(v2 + 86, v2_crc);
    TEST_ASSERT_TRUE(storage.save("om_cfg.bin", v2, 90));

    EngineConfig config = defaultEngineConfig(0x88, true, false, false);
    config.ui_led = true;
    config.ui_sound = false;
    config.ui_quiet = false;
    config.ui_heartbeat = true;
    config.relay_role = true;
    auto migrated = makeNodeWithConfig(0x88, config, &storage);
    TEST_ASSERT_EQUAL_INT(55, (int)migrated->engine->config().duty_override_pct);
    TEST_ASSERT_TRUE(migrated->engine->config().relay_role);   // no v2 field: bootstrap default
    TEST_ASSERT_TRUE(migrated->engine->config().ui_led);       // no v2 field: bootstrap default
    TEST_ASSERT_FALSE(migrated->engine->config().ui_sound);
    TEST_ASSERT_FALSE(migrated->engine->config().ui_quiet);
    TEST_ASSERT_TRUE(migrated->engine->config().ui_heartbeat);
}

void test_board_indicator_capabilities() {
    // Shared per-board UX table (firmware/boards/board.h) is what the HAL, docs matrix and tests
    // all read. A board without the hardware reports no notification LED/buzzer and is a no-op.
    const board::BoardUx* t1000e = board::boardUxForBoard("t1000e");
    TEST_ASSERT_NOT_NULL(t1000e);
    TEST_ASSERT_EQUAL_INT(24, t1000e->pins.led);                    // P0.24 green, left off
    TEST_ASSERT_EQUAL_INT((int)board::LedColour::Green, (int)t1000e->pins.led_colour);
    TEST_ASSERT_EQUAL_INT(3, t1000e->pins.led2);                    // P0.03 red notification channel
    TEST_ASSERT_EQUAL_INT((int)board::LedColour::Red, (int)t1000e->pins.led2_colour);
    TEST_ASSERT_EQUAL_INT(2, (int)t1000e->pins.notice_led);        // notifications use red, not green
    TEST_ASSERT_EQUAL_INT(25, t1000e->pins.buzzer);                // P0.25 tone
    TEST_ASSERT_EQUAL_INT(37, t1000e->pins.buzzer_enable);         // P1.05 enable
    TEST_ASSERT_EQUAL_INT(6, t1000e->pins.button);                 // P0.06
    TEST_ASSERT_EQUAL_INT(36, t1000e->charge_status);              // P1.04 charger status

    board::Board t1000e_board;
    t1000e_board.ux = t1000e->pins;
    t1000e_board.power.charge_status = t1000e->charge_status;
    TEST_ASSERT_TRUE(t1000e_board.hasNotificationLed());
    TEST_ASSERT_TRUE(t1000e_board.hasBuzzer());
    TEST_ASSERT_TRUE(t1000e_board.hasButton());
    TEST_ASSERT_TRUE(t1000e_board.canSenseCharging());

    const board::BoardUx* rak = board::boardUxForBoard("rak4631_solar");
    TEST_ASSERT_NOT_NULL(rak);
    TEST_ASSERT_EQUAL_INT(35, rak->pins.led);  // P1.03 green, left off
    TEST_ASSERT_EQUAL_INT(36, rak->pins.led2);  // P1.04 blue notification LED
    TEST_ASSERT_EQUAL_INT((int)board::LedColour::Blue, (int)rak->pins.led2_colour);
    TEST_ASSERT_EQUAL_INT(2, (int)rak->pins.notice_led);  // notifications use the blue LED
    TEST_ASSERT_EQUAL_INT(21, rak->pins.buzzer);          // optional RAK18001
    TEST_ASSERT_EQUAL_INT(9, rak->pins.button);
    TEST_ASSERT_EQUAL_INT(-1, rak->charge_status);
    board::Board rak_board;
    rak_board.ux = rak->pins;
    rak_board.power.charge_status = rak->charge_status;
    TEST_ASSERT_TRUE(rak_board.hasNotificationLed());
    TEST_ASSERT_TRUE(rak_board.hasBuzzer());
    TEST_ASSERT_FALSE(rak_board.canSenseCharging());

    const board::BoardUx* seeed = board::boardUxForBoard("seeed_solar");
    TEST_ASSERT_NOT_NULL(seeed);
    TEST_ASSERT_EQUAL_INT(12, seeed->pins.led);  // P0.12, colour not documented
    TEST_ASSERT_EQUAL_INT(-1, seeed->pins.led2);
    TEST_ASSERT_EQUAL_INT(-1, seeed->pins.buzzer);
    TEST_ASSERT_EQUAL_INT(13, seeed->pins.button);
    TEST_ASSERT_EQUAL_INT((int)board::LedColour::Unknown, (int)seeed->pins.led_colour);
    board::Board seeed_board;
    seeed_board.ux = seeed->pins;
    seeed_board.power.charge_status = seeed->charge_status;
    TEST_ASSERT_TRUE(seeed_board.hasNotificationLed());
    TEST_ASSERT_FALSE(seeed_board.hasBuzzer());
    TEST_ASSERT_FALSE(seeed_board.canSenseCharging());

    const board::BoardUx* heltec = board::boardUxForBoard("heltec_tracker");
    TEST_ASSERT_NOT_NULL(heltec);
    TEST_ASSERT_EQUAL_INT(18, heltec->pins.led);
    TEST_ASSERT_EQUAL_INT(-1, heltec->pins.buzzer);
    TEST_ASSERT_EQUAL_INT(0, heltec->pins.button);
    TEST_ASSERT_TRUE(heltec->pins.has_screen);
    TEST_ASSERT_EQUAL_INT(38, heltec->pins.tft_cs);
    board::Board heltec_board;
    heltec_board.ux = heltec->pins;
    heltec_board.power.charge_status = heltec->charge_status;
    TEST_ASSERT_TRUE(heltec_board.hasNotificationLed());
    TEST_ASSERT_FALSE(heltec_board.hasBuzzer());
    TEST_ASSERT_FALSE(heltec_board.canSenseCharging());

    TEST_ASSERT_NULL(board::boardUxForBoard("nope"));
    TEST_ASSERT_NULL(board::boardUxForBoard(nullptr));
    TEST_ASSERT_EQUAL_INT(4, (int)board::kBoardUxCount);

    // No indicator hardware at all: the helpers report false and the state machine is a no-op.
    board::Board bare;
    TEST_ASSERT_FALSE(bare.hasNotificationLed());
    TEST_ASSERT_FALSE(bare.hasBuzzer());
    TEST_ASSERT_FALSE(bare.hasButton());
    TEST_ASSERT_FALSE(bare.canSenseCharging());
}

// --- v0.9 opt-in repeater / room-server page cache -------------------------------------------
namespace {

constexpr uint32_t kPageTestNow = 5000;

PageBlockId pageBlockId(const uint8_t* data, size_t len) {
    PageBlockId id;
    om_sha256(data, len, id.b);
    return id;
}

// Builds a canonical ManifestEnvelope {body, sig} for one page block. The site identity signs
// "openmesh/v1/page-manifest" || SHA-256(body), exactly like crates/openmesh-core/src/pages.rs.
std::vector<uint8_t> makeSignedPageManifest(const Identity& site, const uint8_t* page,
                                            size_t page_len, PageBlockId& block,
                                            uint64_t version = 3) {
    block = pageBlockId(page, page_len);
    uint8_t body[1024];
    CborWriter w(body, sizeof(body));
    w.mapHeader(7);
    w.key("v");
    w.uint(1);
    w.key("site");
    w.bytes(site.pub.sign_pk, 32);
    w.key("version");
    w.uint(version);
    w.key("updated_ms");
    w.uint(1760000000000ull);
    w.key("index");
    w.text("index");
    w.key("pages");
    w.arrayHeader(1);
    w.mapHeader(4);
    w.key("path");
    w.text("index");
    w.key("title");
    w.text("Cache test");
    w.key("block");
    w.bytes(block.b, 32);
    w.key("size");
    w.uint(page_len);
    w.key("assets");
    w.arrayHeader(0);
    if (!w.ok()) return {};
    const size_t body_len = w.size();
    static const char kDomain[] = "openmesh/v1/page-manifest";
    uint8_t digest[32];
    om_sha256(body, body_len, digest);
    uint8_t payload[sizeof(kDomain) - 1 + 32];
    std::memcpy(payload, kDomain, sizeof(kDomain) - 1);
    std::memcpy(payload + sizeof(kDomain) - 1, digest, 32);
    uint8_t sig[64];
    if (!site.sign(payload, sizeof(payload), sig)) return {};
    uint8_t envelope[1200];
    CborWriter e(envelope, sizeof(envelope));
    e.mapHeader(2);
    e.key("body");
    e.bytes(body, body_len);
    e.key("sig");
    e.bytes(sig, 64);
    if (!e.ok()) return {};
    return std::vector<uint8_t>(envelope, envelope + e.size());
}

struct PageResourceFrameSet {
    Frame manifest;
    std::vector<Frame> chunks;
    ResourceManifest info;
};

// Builds one page-MIME resource over a channel: sealed blob + manifest Data frame + Resource
// chunk frames (the transport shape the bridge produces for flow B).
bool buildChannelPageResource(const ChannelKey& channel, const Identity& sender,
                              const char* mime, const uint8_t* plaintext, size_t len,
                              uint32_t res_id, uint32_t msg_id, uint32_t& seq,
                              PageResourceFrameSet& out) {
    const uint16_t chunk_bytes = 180;
    const size_t total_len = 1 + kSealOverhead + len;
    auto* blob = new uint8_t[total_len];
    RngState blob_rng;
    const size_t sealed = sealResourceBlob(testRng, &blob_rng, channel.key, res_id, msg_id,
                                           (uint32_t)total_len, chunk_bytes, plaintext, len,
                                           blob, total_len);
    if (sealed != total_len) {
        delete[] blob;
        return false;
    }
    out.info = ResourceManifest{};
    out.info.res_id = res_id;
    out.info.msg_id = msg_id;
    out.info.kind = ResourceKind::Attachment;
    const size_t mime_len = std::strlen(mime);
    std::memcpy(out.info.mime, mime, mime_len);
    out.info.mime_len = (uint8_t)mime_len;
    out.info.total_len = (uint32_t)total_len;
    out.info.chunk_bytes = chunk_bytes;
    out.info.chunk_count = (uint16_t)((total_len + chunk_bytes - 1) / chunk_bytes);
    om_sha256(blob, total_len, out.info.sha256);

    uint8_t manifest_cbor[256];
    const size_t manifest_len = encodeResourceManifest(out.info, manifest_cbor,
                                                        sizeof(manifest_cbor));
    if (manifest_len == 0) {
        delete[] blob;
        return false;
    }
    out.manifest = Frame{};
    out.manifest.type = FrameType::Data;
    out.manifest.flags = kFlagEncrypted;
    out.manifest.ttl = kDefaultTtl;
    out.manifest.src = sender.nodeId();
    out.manifest.dst = channel.id;
    out.manifest.seq = ++seq;
    uint8_t aad[kHeaderLen];
    out.manifest.aad(aad);
    static RngState rng_state;
    const size_t body_len = channel.sealBody(testRng, &rng_state, msg_id,
                                             kPayloadFlagIsManifest, aad, manifest_cbor,
                                             manifest_len, out.manifest.body,
                                             sizeof(out.manifest.body));
    if (body_len == 0) {
        delete[] blob;
        return false;
    }
    out.manifest.body_len = (uint16_t)body_len;
    out.chunks.clear();
    for (uint16_t i = 0; i < out.info.chunk_count; ++i) {
        const size_t offset = (size_t)i * chunk_bytes;
        size_t slice = total_len - offset;
        if (slice > chunk_bytes) slice = chunk_bytes;
        Frame frame;
        frame.type = FrameType::Resource;
        frame.flags = kFlagEncrypted;
        frame.ttl = kDefaultTtl;
        frame.src = sender.nodeId();
        frame.dst = channel.id;
        frame.seq = ++seq;
        frame.body[0] = 0;
        writeU32Be(frame.body + 1, msg_id);
        writeU32Be(frame.body + 5, res_id);
        writeU16Be(frame.body + 9, i);
        std::memcpy(frame.body + 11, blob + offset, slice);
        frame.body_len = (uint16_t)(11 + slice);
        out.chunks.push_back(frame);
    }
    delete[] blob;
    return true;
}

bool feedPageResource(Engine& engine, const PageResourceFrameSet& set, uint64_t now_ms) {
    engine.onFrame(set.manifest, Link::Lora, -50, 8, now_ms);
    for (const Frame& chunk : set.chunks) {
        engine.onFrame(chunk, Link::Lora, -50, 8, now_ms);
    }
    return true;
}

}  // namespace

void test_page_cache_put_get_lru_quota_dedup() {
    PageCache cache;
    cache.begin(nullptr);
    cache.configure(true, 3 * kPageSlotBytes, 0, kPageTestNow);
    TEST_ASSERT_TRUE(cache.enabled());
    TEST_ASSERT_EQUAL_UINT32(3 * kPageSlotBytes, cache.capacityBytes());

    uint8_t data[128];
    uint8_t payload[4][128];
    PageBlockId ids[4];
    for (size_t i = 0; i < 4; ++i) {
        std::memset(data, (int)(0x10 + i), sizeof(data));
        std::memcpy(payload[i], data, sizeof(data));
        ids[i] = pageBlockId(data, sizeof(data));
        if (i < 3) {
            TEST_ASSERT_TRUE(cache.putBlock(ids[i], data, sizeof(data), true, kPageTestNow + i));
        }
    }
    TEST_ASSERT_EQUAL_UINT32(3, (unsigned long)cache.entries());
    // Dedup: the same content-addressed block is not stored twice.
    TEST_ASSERT_TRUE(cache.putBlock(ids[0], payload[0], sizeof(data), true, kPageTestNow + 10));
    TEST_ASSERT_EQUAL_UINT32(3, (unsigned long)cache.entries());
    TEST_ASSERT_EQUAL_UINT32(1, cache.stats().duplicates);

    PageCacheReply reply;
    TEST_ASSERT_TRUE(cache.getBlock(ids[0], kPageTestNow + 11, reply));
    TEST_ASSERT_EQUAL_UINT32(128, (unsigned long)reply.len);
    TEST_ASSERT_EQUAL_UINT8((uint8_t)PageMime::PageCbor, (uint8_t)reply.mime);

    // LRU: ids[0] was just used, so inserting a fourth block evicts ids[1].
    std::memset(data, 0x44, sizeof(data));
    ids[3] = pageBlockId(data, sizeof(data));
    TEST_ASSERT_TRUE(cache.putBlock(ids[3], data, sizeof(data), true, kPageTestNow + 12));
    TEST_ASSERT_EQUAL_UINT32(3, (unsigned long)cache.entries());
    TEST_ASSERT_TRUE(cache.getBlock(ids[0], kPageTestNow + 13, reply));
    TEST_ASSERT_FALSE(cache.getBlock(ids[1], kPageTestNow + 13, reply));
    TEST_ASSERT_TRUE(cache.getBlock(ids[2], kPageTestNow + 13, reply));
    TEST_ASSERT_TRUE(cache.getBlock(ids[3], kPageTestNow + 13, reply));

    // Runtime quota: one slot means the next insert evicts the previous entry.
    cache.configure(true, kPageSlotBytes, 0, kPageTestNow);
    TEST_ASSERT_EQUAL_UINT32(kPageSlotBytes, cache.capacityBytes());
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned long)cache.entries());
    // Private/direct content is refused even when a caller asks.
    std::memset(data, 0x77, sizeof(data));
    const PageBlockId private_id = pageBlockId(data, sizeof(data));
    TEST_ASSERT_FALSE(cache.putBlock(private_id, data, sizeof(data), false, kPageTestNow));
    TEST_ASSERT_FALSE(cache.getBlock(private_id, kPageTestNow, reply));
    // A mismatched id/bytes pair is refused: the cache only stores what it verified itself.
    PageBlockId wrong_id = private_id;
    wrong_id.b[0] ^= 0x01;
    TEST_ASSERT_FALSE(cache.putBlock(wrong_id, data, sizeof(data), true, kPageTestNow));

    // Age-based TTL (opt-in; 0 disables it).
    cache.configure(true, kPageSlotBytes, 1000, kPageTestNow);
    std::memset(data, 0x55, sizeof(data));
    TEST_ASSERT_TRUE(cache.putBlock(pageBlockId(data, sizeof(data)), data, sizeof(data), true,
                                    kPageTestNow));
    cache.prune(kPageTestNow + 999);
    TEST_ASSERT_EQUAL_UINT32(1, (unsigned long)cache.entries());
    cache.prune(kPageTestNow + 1001);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)cache.entries());
}

void test_page_cache_persistence_and_restart() {
    InMemoryStorage storage;
    uint8_t page[300];
    for (size_t i = 0; i < sizeof(page); ++i) page[i] = (uint8_t)(i * 7);
    const PageBlockId block = pageBlockId(page, sizeof(page));
    const Identity site = makeIdentity(0x91);
    PageBlockId manifest_block;
    const std::vector<uint8_t> manifest =
        makeSignedPageManifest(site, page, sizeof(page), manifest_block);
    TEST_ASSERT_FALSE(manifest.empty());

    {
        PageCache cache;
        cache.begin(&storage);
        cache.configure(true, 2 * kPageSlotBytes, 0, kPageTestNow);
        TEST_ASSERT_TRUE(cache.putBlock(block, page, sizeof(page), true, kPageTestNow));
        PageSiteKey persisted_site;
        std::memcpy(persisted_site.b, site.pub.sign_pk, 32);
        TEST_ASSERT_TRUE(cache.putManifest(persisted_site, manifest.data(), manifest.size(),
                                           true, 3, kPageTestNow));
        TEST_ASSERT_TRUE(cache.dirty());
        TEST_ASSERT_TRUE(cache.save());
        TEST_ASSERT_FALSE(cache.dirty());
    }
    // A fresh boot with the same backend restores both entries and their bytes.
    {
        PageCache cache;
        cache.begin(&storage);
        cache.configure(true, 2 * kPageSlotBytes, 0, kPageTestNow + 10000);
        TEST_ASSERT_EQUAL_UINT32(2, (unsigned long)cache.entries());
        PageCacheReply reply;
        TEST_ASSERT_TRUE(cache.getBlock(block, kPageTestNow + 10000, reply));
        TEST_ASSERT_EQUAL_UINT32(sizeof(page), (unsigned long)reply.len);
        TEST_ASSERT_EQUAL_MEMORY(page, reply.data, sizeof(page));
        PageSiteKey site_key;
        std::memcpy(site_key.b, site.pub.sign_pk, 32);
        TEST_ASSERT_TRUE(cache.getManifest(site_key, kPageTestNow + 10000, reply));
        TEST_ASSERT_EQUAL_UINT32((unsigned long)manifest.size(), (unsigned long)reply.len);
    }
    // Corrupting a block blob is detected on the next boot: that entry is dropped, the rest of
    // the cache still loads, and the corrupt bytes are never served.
    {
        char hex[65];
        block.toHex(hex);
        char name[64];
        std::snprintf(name, sizeof(name), "om_pg_%.32s.bin", hex);
        uint8_t corrupt[300];
        std::memcpy(corrupt, page, sizeof(corrupt));
        corrupt[0] ^= 0xFF;
        TEST_ASSERT_TRUE(storage.save(name, corrupt, sizeof(corrupt)));
        PageCache cache;
        cache.begin(&storage);
        cache.configure(true, 2 * kPageSlotBytes, 0, kPageTestNow + 20000);
        TEST_ASSERT_EQUAL_UINT32(1, (unsigned long)cache.entries());
        PageCacheReply reply;
        TEST_ASSERT_FALSE(cache.getBlock(block, kPageTestNow + 20000, reply));
        TEST_ASSERT_TRUE(cache.clear());
    }
    // Clearing is the factory-reset hook: it removes the index and every block blob, and a fresh
    // boot sees an empty cache.
    PageCache fresh;
    fresh.begin(&storage);
    fresh.configure(true, 2 * kPageSlotBytes, 0, kPageTestNow);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)fresh.entries());
}

void test_page_cache_disabled_noop() {
    PageCache cache;
    cache.begin(nullptr);
    cache.configure(false, 4096, 0, kPageTestNow);
    TEST_ASSERT_FALSE(cache.enabled());
    uint8_t page[32];
    std::memset(page, 0x22, sizeof(page));
    const PageBlockId id = pageBlockId(page, sizeof(page));
    TEST_ASSERT_FALSE(cache.putBlock(id, page, sizeof(page), true, kPageTestNow));
    PageCacheReply reply;
    TEST_ASSERT_FALSE(cache.getBlock(id, kPageTestNow, reply));
    TEST_ASSERT_FALSE(cache.handleRequest("OM/page/1 block 0000000000000000000000000000000000000000000000000000000000000000",
                                          NodeId{}, kPageTestNow, reply));
    TEST_ASSERT_FALSE(cache.save());
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)cache.entries());
    // A zero quota is also a no-op even when the enable flag is set.
    cache.configure(true, 0, 0, kPageTestNow);
    TEST_ASSERT_FALSE(cache.enabled());
}

void test_page_flow_c_request_policy() {
    PageCache cache;
    cache.begin(nullptr);
    cache.configure(true, 2 * kPageSlotBytes, 0, kPageTestNow);
    uint8_t page[256];
    std::memset(page, 0x5A, sizeof(page));
    const PageBlockId block = pageBlockId(page, sizeof(page));
    TEST_ASSERT_TRUE(cache.putBlock(block, page, sizeof(page), true, kPageTestNow));
    const Identity site = makeIdentity(0x92);
    PageBlockId manifest_block;
    const std::vector<uint8_t> manifest =
        makeSignedPageManifest(site, page, sizeof(page), manifest_block);
    PageSiteKey site_key;
    std::memcpy(site_key.b, site.pub.sign_pk, 32);
    TEST_ASSERT_TRUE(cache.putManifest(site_key, manifest.data(), manifest.size(), true, 3,
                                       kPageTestNow));
    // Manifest versions are monotonic: a replayed older manifest (or same version with different
    // bytes) is refused, a strictly newer verified manifest replaces the cached one.
    PageBlockId ignored_block;
    const std::vector<uint8_t> older =
        makeSignedPageManifest(site, page, sizeof(page), ignored_block, 2);
    TEST_ASSERT_FALSE(cache.putManifest(site_key, older.data(), older.size(), true, 2,
                                        kPageTestNow));
    const std::vector<uint8_t> newer =
        makeSignedPageManifest(site, page, sizeof(page), ignored_block, 4);
    TEST_ASSERT_TRUE(cache.putManifest(site_key, newer.data(), newer.size(), true, 4,
                                       kPageTestNow));

    char block_hex[65];
    block.toHex(block_hex);
    std::string block_text = std::string("OM/page/1 block ") + block_hex;
    char site_hex[65];
    for (size_t i = 0; i < 32; ++i) {
        static const char digits[] = "0123456789abcdef";
        site_hex[i * 2] = digits[site.pub.sign_pk[i] >> 4];
        site_hex[i * 2 + 1] = digits[site.pub.sign_pk[i] & 0x0F];
    }
    site_hex[64] = '\0';
    const std::string root_text = std::string("OM/page/1 root ") + site_hex;

    const NodeId sender{0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80};
    PageCacheReply reply;
    TEST_ASSERT_TRUE(cache.handleRequest(block_text.c_str(), sender, kPageTestNow, reply));
    TEST_ASSERT_TRUE(reply.hit);
    TEST_ASSERT_EQUAL_UINT32(256, (unsigned long)reply.len);
    TEST_ASSERT_EQUAL_UINT32(1, cache.stats().requests_served);

    // 1 req/s per sender: the immediate repeat is dropped but still counted by the limiter.
    TEST_ASSERT_FALSE(cache.handleRequest(root_text.c_str(), sender, kPageTestNow + 500, reply));
    TEST_ASSERT_EQUAL_UINT32(1, cache.stats().requests_rate_limited);
    TEST_ASSERT_TRUE(cache.handleRequest(root_text.c_str(), sender, kPageTestNow + 1000, reply));
    TEST_ASSERT_TRUE(reply.hit);
    TEST_ASSERT_EQUAL_UINT32((unsigned long)newer.size(), (unsigned long)reply.len);

    // A miss is silent and does not produce a reply.
    char miss_hex[65];
    std::memset(miss_hex, '0', 64);
    miss_hex[64] = '\0';
    const std::string miss_text = std::string("OM/page/1 block ") + miss_hex;
    TEST_ASSERT_FALSE(cache.handleRequest(miss_text.c_str(), sender, kPageTestNow + 2100, reply));
    TEST_ASSERT_FALSE(reply.hit);

    // Unrelated control text is not a page request and does not count against the limiter.
    TEST_ASSERT_FALSE(cache.handleRequest("hello", sender, kPageTestNow + 2200, reply));
    // 60 requests/minute: requests at 1 s intervals succeed up to 60 in the window, the 61st is
    // rate-limited (the test starts a fresh sender to make the window unambiguous).
    const NodeId other{0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x11, 0x22};
    int served = 0;
    for (int i = 0; i < 61; ++i) {
        if (cache.handleRequest(block_text.c_str(), other, kPageTestNow + 10000 + i * 1000,
                                reply)) {
            ++served;
        }
    }
    TEST_ASSERT_EQUAL_INT(60, served);
}

void test_page_cache_engine_public_channel_and_flow_c() {
    // Node A is a repeater with the cache enabled; node B is the publisher/requester; node C is
    // the site signing identity. Only a channel marked public may feed the cache.
    EngineConfig config = defaultEngineConfig(0xA1, true, false, false);
    config.region = &kRegionUs915;  // no duty cap: the test is deterministic without waiting
    config.pages_cache = true;
    config.pages_max_bytes = 4 * kPageSlotBytes;
    auto node = makeNodeWithConfig(0xA1, config);

    uint8_t psk[32];
    std::memset(psk, 0x31, sizeof(psk));
    node->engine->setChannel("PubTest", psk, /*public_channel=*/true);
    ChannelKey channel;
    TEST_ASSERT_TRUE(ChannelKey::derive(psk, "PubTest", 7, channel));

    uint8_t page[320];
    for (size_t i = 0; i < sizeof(page); ++i) page[i] = (uint8_t)(i * 3 + 1);
    const Identity site = makeIdentity(0xC3);
    PageBlockId page_block;
    const std::vector<uint8_t> manifest =
        makeSignedPageManifest(site, page, sizeof(page), page_block);
    TEST_ASSERT_FALSE(manifest.empty());

    const Identity publisher = makeIdentity(0xB2);
    uint32_t seq = 100;
    uint64_t now = kPageTestNow;
    PageResourceFrameSet manifest_resource;
    PageResourceFrameSet page_resource;
    TEST_ASSERT_TRUE(buildChannelPageResource(channel, publisher, kPageMimeManifest,
                                              manifest.data(), manifest.size(), 0x1001,
                                              0x2001, seq, manifest_resource));
    TEST_ASSERT_TRUE(buildChannelPageResource(channel, publisher, kPageMimePage, page,
                                              sizeof(page), 0x1002, 0x2002, seq,
                                              page_resource));
    feedPageResource(*node->engine, manifest_resource, now);
    feedPageResource(*node->engine, page_resource, now + 10);
    TEST_ASSERT_TRUE(node->engine->pages().enabled());
    TEST_ASSERT_EQUAL_UINT32(2, (unsigned long)node->engine->pages().entries());
    PageSiteKey site_key;
    std::memcpy(site_key.b, site.pub.sign_pk, 32);
    PageCacheReply cached;
    TEST_ASSERT_TRUE(node->engine->mutablePages().getManifest(site_key, now + 20, cached));
    TEST_ASSERT_TRUE(node->engine->mutablePages().getBlock(page_block, now + 20, cached));

    // B asks for the page block with a direct control message (flow C). A must know B's public
    // identity to encrypt the response, exactly like the bridge (the request itself is identity-
    // less because a full identity hint does not fit in one direct frame).
    auto bridge = makeNodeWithConfig(0xB3, defaultEngineConfig(0xB3, false, false, false));
    Frame announce;
    TEST_ASSERT_TRUE(bridge->engine->buildAnnounce(now, announce));
    node->engine->onFrame(announce, Link::Lora, -50, 8, now + 20);
    const Identity requester = bridge->id;
    AppMessage request;
    request.id = 0x3001;
    request.kind = MessageKind::Control;
    request.sent_at_ms = now;
    request.has_text = true;
    char block_hex[65];
    page_block.toHex(block_hex);
    std::snprintf(request.text.data, sizeof(request.text.data), "OM/page/1 block %s", block_hex);
    request.text.len = std::strlen(request.text.data);
    uint8_t request_cbor[256];
    const size_t request_len = encodeAppMessage(request, request_cbor, sizeof(request_cbor));
    TEST_ASSERT_TRUE(request_len > 0);
    Frame request_frame = makeSealedDirectFrame(requester, node->id.publicIdentity(),
                                                node->id.nodeId(), request_cbor, request_len,
                                                request.id, 901, kFlagEncrypted, false);
    TEST_ASSERT_TRUE(request_frame.body_len > 0);
    node->engine->onFrame(request_frame, Link::Lora, -50, 8, now + 30);

    // Pump the responder: the manifest and its paced chunks leave A's outbox toward B.
    std::vector<Frame> sent;
    uint64_t pump = now + 30;
    for (int i = 0; i < 30; ++i) {
        node->engine->tick(pump);
        while (node->engine->outbox().size() > 0) {
            const OutFrame& out = node->engine->outbox().at(0);
            if (out.frame.dst == requester.nodeId()) sent.push_back(out.frame);
            node->engine->outbox().popFront();
        }
        pump += 1000;
    }
    bool have_manifest = false;
    ResourceManifest served_manifest;
    std::vector<uint8_t> blob;
    for (const Frame& frame : sent) {
        if (frame.type == FrameType::Data) {
            SealedBodyView view;
            TEST_ASSERT_TRUE(SealedBodyView::parse(frame.body, frame.body_len, view));
            if ((view.payload_flags & kPayloadFlagIsManifest) == 0) continue;
            uint8_t aad[kHeaderLen];
            frame.aad(aad);
            uint8_t plaintext[kMaxBody];
            size_t plaintext_len = 0;
            TEST_ASSERT_TRUE(requester.openDirectBody(node->id.publicIdentity(), view, aad,
                                                      plaintext, sizeof(plaintext),
                                                      plaintext_len));
            TEST_ASSERT_TRUE(decodeResourceManifest(plaintext, plaintext_len, served_manifest));
            have_manifest = true;
            blob.resize(served_manifest.total_len);
        } else if (frame.type == FrameType::Resource && have_manifest) {
            const uint32_t res_id = readU32Be(frame.body + 5);
            const uint16_t index = readU16Be(frame.body + 9);
            if (res_id != served_manifest.res_id || index >= served_manifest.chunk_count) continue;
            const size_t offset = (size_t)index * served_manifest.chunk_bytes;
            size_t slice = served_manifest.total_len - offset;
            if (slice > served_manifest.chunk_bytes) slice = served_manifest.chunk_bytes;
            if (frame.body_len != 11 + slice) continue;
            std::memcpy(blob.data() + offset, frame.body + 11, slice);
        }
    }
    TEST_ASSERT_TRUE(have_manifest);
    TEST_ASSERT_EQUAL_STRING(kPageMimePage, served_manifest.mime);
    TEST_ASSERT_EQUAL_UINT32((unsigned long)blob.size(), (unsigned long)served_manifest.total_len);
    uint8_t digest[32];
    om_sha256(blob.data(), blob.size(), digest);
    TEST_ASSERT_EQUAL_MEMORY(served_manifest.sha256, digest, 32);
    uint8_t dm_key[32];
    TEST_ASSERT_TRUE(requester.dmKey(node->id.publicIdentity(), dm_key));
    uint8_t plaintext[512];
    size_t plaintext_len = 0;
    TEST_ASSERT_TRUE(openResourceBlob(dm_key, served_manifest.res_id, served_manifest.msg_id,
                                      served_manifest.total_len, served_manifest.chunk_bytes,
                                      blob.data(), blob.size(), plaintext, sizeof(plaintext),
                                      plaintext_len));
    TEST_ASSERT_EQUAL_UINT32(sizeof(page), (unsigned long)plaintext_len);
    TEST_ASSERT_EQUAL_MEMORY(page, plaintext, sizeof(page));

    // A cache miss produces no response stream, and disabling the cache makes a fresh ingest a
    // no-op (the "no page cache" path).
    PageCacheReply miss;
    char zero_hex[65];
    std::memset(zero_hex, '0', 64);
    zero_hex[64] = '\0';
    char miss_text[128];
    std::snprintf(miss_text, sizeof(miss_text), "OM/page/1 block %s", zero_hex);
    TEST_ASSERT_FALSE(node->engine->mutablePages().handleRequest(miss_text, requester.nodeId(),
                                                          pump + 1000, miss));
    TEST_ASSERT_TRUE(node->engine->applyConfig("pages.cache", "0"));
    TEST_ASSERT_TRUE(node->engine->clearPageCache(pump + 1000));
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)node->engine->pages().entries());
    feedPageResource(*node->engine, page_resource, pump + 2000);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)node->engine->pages().entries());

    // A private channel is never eligible: the same page resource is relayed but not cached.
    EngineConfig private_config = defaultEngineConfig(0xD4, true, false, false);
    private_config.pages_cache = true;
    private_config.pages_max_bytes = 4 * kPageSlotBytes;
    auto private_node = makeNodeWithConfig(0xD4, private_config);
    private_node->engine->setChannel("PubTest", psk, /*public_channel=*/false);
    feedPageResource(*private_node->engine, page_resource, pump + 3000);
    TEST_ASSERT_EQUAL_UINT32(0, (unsigned long)private_node->engine->pages().entries());
}

void test_page_config_v4_migration() {
    InMemoryStorage storage;
    {
        auto node = makeNodeWithConfig(0x93, defaultEngineConfig(0x93, true, false, false),
                                       &storage);
        // v0.9 defaults: opt-in cache off, quota equal to the compiled board capacity.
        TEST_ASSERT_FALSE(node->engine->config().pages_cache);
        TEST_ASSERT_EQUAL_UINT32((unsigned long)OM_PAGE_CACHE_BYTES,
                                 (unsigned long)node->engine->config().pages_max_bytes);
        TEST_ASSERT_EQUAL_UINT32(0, node->engine->config().pages_ttl_seconds);
        TEST_ASSERT_TRUE(node->engine->applyConfig("pages.cache", "1"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("pages.max_bytes", "4096"));
        TEST_ASSERT_TRUE(node->engine->applyConfig("pages.ttl", "3600"));
        // Values above the compiled capacity are rejected, not silently clamped.
        TEST_ASSERT_FALSE(node->engine->applyConfig(
            "pages.max_bytes", "999999999"));
        CompanionMsg config;
        node->engine->fillConfig(config);
        TEST_ASSERT_EQUAL_STRING("1", configValue(config, "pages.cache"));
        TEST_ASSERT_EQUAL_STRING("4096", configValue(config, "pages.max_bytes"));
        TEST_ASSERT_EQUAL_STRING("3600", configValue(config, "pages.ttl"));
        TEST_ASSERT_EQUAL_INT((int)kCompanionMaxEntries, (int)config.entry_count);
        // The 18-entry Config reply still fits the 1024-byte companion payload budget.
        uint8_t payload[1024];
        TEST_ASSERT_TRUE(encodeCompanionPayload(config, payload, sizeof(payload)) > 0);
    }
    // The persisted blob is v5 (101 bytes including CRC32).
    uint8_t v5[112];
    size_t v5_len = 0;
    TEST_ASSERT_TRUE(storage.load("om_cfg.bin", v5, sizeof(v5), v5_len));
    TEST_ASSERT_EQUAL_UINT32(101, (unsigned long)v5_len);
    TEST_ASSERT_EQUAL_UINT8(5, v5[3]);

    // Downgrade the same file to the v4 layout (92 bytes, no page-cache fields). A fresh boot with
    // bootstrap page defaults must keep those defaults instead of zeroing them.
    uint8_t v4[112];
    std::memset(v4, 0, sizeof(v4));
    std::memcpy(v4, v5, 88);
    v4[3] = 4;
    writeU32Be(v4 + 88, crc32(v4, 88));
    TEST_ASSERT_TRUE(storage.save("om_cfg.bin", v4, 92));

    EngineConfig bootstrap = defaultEngineConfig(0x94, true, false, false);
    bootstrap.pages_cache = true;
    bootstrap.pages_max_bytes = 2048;
    bootstrap.pages_ttl_seconds = 123;
    auto migrated = makeNodeWithConfig(0x94, bootstrap, &storage);
    TEST_ASSERT_TRUE(migrated->engine->config().pages_cache);
    TEST_ASSERT_EQUAL_UINT32(2048, migrated->engine->config().pages_max_bytes);
    TEST_ASSERT_EQUAL_UINT32(123, migrated->engine->config().pages_ttl_seconds);
    // Writing again upgrades the file to v5 and preserves the page-cache keys.
    TEST_ASSERT_TRUE(migrated->engine->applyConfig("pages.ttl", "600"));
    uint8_t rewritten[112];
    size_t rewritten_len = 0;
    TEST_ASSERT_TRUE(storage.load("om_cfg.bin", rewritten, sizeof(rewritten), rewritten_len));
    TEST_ASSERT_EQUAL_UINT32(101, (unsigned long)rewritten_len);
    TEST_ASSERT_EQUAL_UINT8(5, rewritten[3]);
    auto reloaded = makeNodeWithConfig(0x94, bootstrap, &storage);
    TEST_ASSERT_TRUE(reloaded->engine->config().pages_cache);
    TEST_ASSERT_EQUAL_UINT32(2048, reloaded->engine->config().pages_max_bytes);
    TEST_ASSERT_EQUAL_UINT32(600, reloaded->engine->config().pages_ttl_seconds);
}

void test_board_page_cache_budget() {
    // Per-board-class ceiling derived from the documented flash size: 1/64, capped at 64 KiB,
    // rounded down to 4 KiB. These are policy ceilings, not flash-wear measurements.
    TEST_ASSERT_EQUAL_UINT32(16384, board::pageCacheBytesForFlash(1024u * 1024u));
    TEST_ASSERT_EQUAL_UINT32(16384, board::pageCacheBytesForFlash(1024u * 1024u));
    TEST_ASSERT_EQUAL_UINT32(32768, board::pageCacheBytesForFlash(2u * 1024u * 1024u));
    TEST_ASSERT_EQUAL_UINT32(65536, board::pageCacheBytesForFlash(8u * 1024u * 1024u));
    TEST_ASSERT_EQUAL_UINT32(0, board::pageCacheBytesForFlash(0));
    // The actual board tables carry the documented flash sizes used above.
    TEST_ASSERT_TRUE(board::pageCacheBytesForFlash(1024u * 1024u) >= kPageSlotBytes);
    TEST_ASSERT_TRUE(kPageCacheCompiledIn);
    TEST_ASSERT_TRUE(OM_PAGE_CACHE_BYTES >= 8192);  // host/native build capacity
}

// --- Radio health (F19) ----------------------------------------------------------------------

static bool report_is(om::RadioHealth::Report got, om::RadioHealth::Report want) {
    return got == want;
}

using om::RadioHealth;

void test_radio_health_reports_a_single_error_once() {
    RadioHealth health;
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 1000), RadioHealth::Report::Silent));
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 2000), RadioHealth::Report::RadioError));
    TEST_ASSERT_TRUE(health.down());
    // Sparse errors (one per second, each starting a new streak) never look like a dead path and
    // are reported at most every 30 s.
    for (uint32_t t = 3000; t < 32000; t += 1000) {
        TEST_ASSERT_TRUE(report_is(health.noteReceive(false, t), RadioHealth::Report::Silent));
        TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(t)));
    }
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 33000), RadioHealth::Report::RadioError));
    // A good poll ends the fault without a "recovered" Event (no recovery happened).
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 34000), RadioHealth::Report::Silent));
    TEST_ASSERT_FALSE(health.down());
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 35000), RadioHealth::Report::RadioError));
}

void test_radio_health_dead_receive_path_escalates_and_recovers() {
    RadioHealth health;
    // A receive error on every poll (~20 ms apart) is a dead receive path.
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 10'000), RadioHealth::Report::RadioError));
    for (uint32_t i = 1; i < RadioHealth::kRxErrorStreak - 1; ++i) {
        TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 10'000 + 20 * i), RadioHealth::Report::Silent));
        TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(10'000 + 20 * i)));
    }
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 10'080), RadioHealth::Report::Silent));
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(health.action(10'080)));
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(10'081)));
    // The re-init does not help: step up to the deeper recovery, twice, then give up into Off.
    health.noteRecoverFinished(false, 10'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(10'500)));
    health.noteRecoverFinished(false, 12'000);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(12'000)));
    health.noteRecoverFinished(false, 13'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(13'500)));
    TEST_ASSERT_TRUE(health.off());
    TEST_ASSERT_EQUAL_UINT8(RadioHealth::kRecoveriesBeforeReset, health.failedRecoveries());
    // No device reset: the radio never proved healthy since boot. Errors keep coming, reported
    // once per kErrorReportIntervalMs (the first report was at 10_000).
    for (uint32_t t = 13'520; t < 40'000; t += 20) {
        TEST_ASSERT_TRUE(report_is(health.noteReceive(false, t), RadioHealth::Report::Silent));
        TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(t)));
    }
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 40'000), RadioHealth::Report::RadioError));
    // Off: a recovery attempt every kOffRetryMs; this one holds.
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(health.action(73'500)));
    health.noteRecoverFinished(true, 74'000);
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 74'020), RadioHealth::Report::Silent));
    TEST_ASSERT_TRUE(health.down());
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 75'900), RadioHealth::Report::Silent));
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 76'010), RadioHealth::Report::RadioRecovered));
    TEST_ASSERT_FALSE(health.down());
    TEST_ASSERT_EQUAL_UINT8(0, health.failedRecoveries());
}

void test_radio_health_recovery_that_fails_again_is_a_failed_recovery() {
    RadioHealth health;
    for (uint32_t t = 10'000; t <= 10'080; t += 20) health.noteReceive(false, t);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(health.action(10'080)));
    health.noteRecoverFinished(true, 10'400);
    // On the air again, but it fails inside the quiet window: the recovery did not hold (the
    // fault was reported a second ago; no new Event is due).
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 10'420), RadioHealth::Report::Silent));
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 11'000), RadioHealth::Report::Silent));
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(11'000)));
    TEST_ASSERT_EQUAL_UINT8(1, health.failedRecoveries());
    // A failure after the quiet window is a new fault of a healthy radio.
    health.noteRecoverFinished(true, 11'500);
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 13'600), RadioHealth::Report::RadioRecovered));
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, 20'000), RadioHealth::Report::RadioError));
    for (uint32_t t = 20'020; t <= 20'080; t += 20) health.noteReceive(false, t);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(health.action(20'080)));
    TEST_ASSERT_EQUAL_UINT8(0, health.failedRecoveries());
}

void test_radio_health_device_reset_needs_a_healthy_start_and_is_rate_limited() {
    // Healthy for over a minute, then dead: after the recoveries fail, reset the device once.
    RadioHealth health;
    for (uint32_t t = 0; t <= 70'000; t += 1000) health.noteReceive(true, t);
    for (uint32_t t = 70'000; t <= 70'080; t += 20) health.noteReceive(false, t);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(health.action(70'080)));
    health.noteRecoverFinished(false, 70'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(70'500)));
    health.noteRecoverFinished(false, 71'000);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(71'000)));
    health.noteRecoverFinished(false, 71'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::ResetDevice), static_cast<int>(health.action(71'500)));
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(71'501)));
    TEST_ASSERT_TRUE(health.off());

    // The reset fixed it (the run restarts, but the rate limit holds within one run): healthy
    // again for over a minute, then dead inside the reset interval -> Off, no second reset.
    TEST_ASSERT_TRUE(report_is(health.noteReceive(true, 72'000), RadioHealth::Report::RadioRecovered));
    for (uint32_t t = 73'000; t <= 140'000; t += 1000) health.noteReceive(true, t);
    for (uint32_t t = 140'000; t <= 140'080; t += 20) health.noteReceive(false, t);
    health.action(140'080);
    health.noteRecoverFinished(false, 140'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(140'500)));
    health.noteRecoverFinished(false, 141'000);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(health.action(141'000)));
    health.noteRecoverFinished(false, 141'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(health.action(141'500)));
    TEST_ASSERT_TRUE(health.off());

    // A radio that is healthy for less than a minute is never reset for (no reset loops).
    RadioHealth fresh;
    for (uint32_t t = 0; t <= 30'000; t += 1000) fresh.noteReceive(true, t);
    for (uint32_t t = 30'000; t <= 30'080; t += 20) fresh.noteReceive(false, t);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio), static_cast<int>(fresh.action(30'080)));
    fresh.noteRecoverFinished(false, 30'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(fresh.action(30'500)));
    fresh.noteRecoverFinished(false, 31'000);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::DeepRecoverRadio), static_cast<int>(fresh.action(31'000)));
    fresh.noteRecoverFinished(false, 31'500);
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::None), static_cast<int>(fresh.action(31'500)));
    TEST_ASSERT_TRUE(fresh.off());
    TEST_ASSERT_EQUAL_UINT8(RadioHealth::kRecoveriesBeforeReset, fresh.failedRecoveries());
}

void test_radio_health_is_wrap_safe() {
    RadioHealth health;
    const uint32_t near_wrap = 0xFFFFFFF0u;
    TEST_ASSERT_TRUE(report_is(health.noteReceive(false, near_wrap), RadioHealth::Report::RadioError));
    for (uint32_t i = 1; i < RadioHealth::kRxErrorStreak; ++i) health.noteReceive(false, near_wrap + 20 * i);
    // The streak spans the 32-bit millis() wrap.
    TEST_ASSERT_EQUAL_INT(static_cast<int>(RadioHealth::Action::RecoverRadio),
                           static_cast<int>(health.action(near_wrap + 100)));
}
