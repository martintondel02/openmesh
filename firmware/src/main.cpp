// SPDX-License-Identifier: AGPL-3.0-or-later
// OpenMesh firmware entry point: one codebase, four boards, standalone mesh node + companion
// radio. The protocol itself lives in lib/openmesh (Arduino-free); this file wires it to the
// board HAL: RadioLib, LittleFS/InternalFileSystem, USB CDC + BLE NUS, GNSS UART and ADC.
#include <Arduino.h>

#include <cstdio>
#include <cstring>

#include "board_select.h"
#include "hal/hal.h"
#include "hal/hal_companion.h"
#include "hal/hal_diag.h"
#include "hal/hal_radio.h"
#include "hal/hal_storage.h"
#include "openmesh/om_companion.h"
#include "openmesh/om_engine.h"
#include "openmesh/om_gps.h"
#include "openmesh/om_identity.h"
#include "openmesh/om_indicators.h"
#include "openmesh/om_power.h"
#include "openmesh/om_radio_health.h"
#include "openmesh/om_region.h"
#include "openmesh/om_sha256.h"

#ifndef OM_FW_VERSION
#define OM_FW_VERSION "0.5.0"
#endif
#ifndef OM_DEFAULT_CHANNEL_NAME
#define OM_DEFAULT_CHANNEL_NAME "openmesh-public"
#endif
#ifndef OM_ENABLE_BLE
#define OM_ENABLE_BLE 0
#endif
#ifndef OM_ANNOUNCE_TTL_SECONDS
#define OM_ANNOUNCE_TTL_SECONDS 1800
#endif
// Bring-up diagnostics: set to 1 to print the BLE companion burst-queue counters to USB serial
// every 10 s. The counters themselves are always compiled (used for drop/evdrop provability).
#ifndef OM_BLE_TX_DIAG
#define OM_BLE_TX_DIAG 0
#endif

namespace {

using namespace om;

constexpr char kSeedFile[] = "om_seed.bin";
constexpr uint32_t kCompanionTimeoutMs = 90000;
constexpr uint32_t kBatteryIntervalMs = 30000;
constexpr uint32_t kStoreSaveIntervalMs = 300000;

hal::Radio g_radio;
// F19: receive-path failure escalation and radio_error Event pacing (om_radio_health.h).
om::RadioHealth g_radio_health;
hal::HalStorage g_storage;
hal::UsbTransport g_usb;
hal::BleTransport g_ble;
Engine g_engine;
NmeaParser g_gps;
SlipDecoder g_usb_slip;
SlipDecoder g_ble_slip;
Identity g_identity;
const board::Board* g_board = nullptr;

// Latched fail-closed state: set when identity generation/sealing or the sequence slots cannot
// be trusted. The loop then refuses all engine TX paths and the condition is surfaced once over
// the serial console and the companion error event.
bool g_fail_closed = false;

// Stack budget: the Adafruit nRF52 core runs setup()/loop() on a FreeRTOS task created with
// LOOP_STACK_SZ = 1024 words = 4 KiB (framework cores/nRF5/main.cpp; xTaskCreate sizes are words).
// The old companion path put a 2048-byte chunk, a 4096-byte SLIP buffer and a 1608-byte
// CompanionMsg (~7.7 KiB worst case) on that stack, so the first companion reply overflowed it and
// hung the node (reproduced on T1000-E hardware 2026-11-27). The firmware main loop is
// single-threaded; these file-scope scratch areas replace the on-stack copies.
CompanionMsg g_rx_msg;     // decoded inbound companion message
CompanionMsg g_tx_msg;     // outgoing reply, built while g_rx_msg is still being read
CompanionMsg g_event_msg;  // outgoing event; may be built from inside a reply handler
uint8_t g_companion_rx[512];
uint8_t g_companion_chunk[2048];
uint8_t g_companion_slip[4096];

uint64_t g_last_usb_ms = 0;
uint64_t g_last_ble_ms = 0;
uint64_t g_last_battery_ms = 0;
uint64_t g_last_store_save_ms = 0;
uint64_t g_last_gps_ms = 0;
bool g_gps_emitted = false;
bool g_button_handled = false;
uint64_t g_button_down_ms = 0;
// Hardware status indicators. One owner for the LED/buzzer: the pattern state machine lives in
// lib/openmesh (Arduino-free, host-tested) and the HAL only maps its outputs to board pins.
Indicators g_indicators;
bool g_lora_rx_seen = false;
bool g_rx_is_channel = false;
bool g_charging_seen = false;
uint32_t g_budget_drops_seen = 0;
uint32_t g_tx_fail_seen = 0;
uint32_t g_acks_rx_seen = 0;
uint32_t g_ble_rx_events_fwd = 0;  // RxFrame events handed to the companion link (BLE+USB)

// TX-path outcome counters (gated diag only; no companion/StatsGet layout change). These make
// silent discards visible: a radio TX failure used to be counted as `malformed` (an RX bucket)
// and the frame was dropped with no retry; an encode failure was discarded with no counter at all.
uint32_t g_radio_tx_attempts = 0;
uint32_t g_radio_tx_ok = 0;
uint32_t g_radio_tx_fail = 0;
uint32_t g_tx_encode_fail = 0;
uint32_t g_companion_decode_fail = 0;  // app->radio companion chunks that failed CBOR/CRC decode
// App-forwarded acknowledgement TX outcomes (ACK frames carry the phone's window ACKs; these are
// the frames whose loss stalls media transfers). txfail_logged caps per-frame failure log lines.
uint32_t g_app_ack_tx_ok = 0;
uint32_t g_app_ack_tx_fail = 0;
uint32_t g_txfail_logged = 0;

// True when a companion app is attached and consuming traffic (BLE connected, or a USB host has
// spoken companion protocol recently). Used to switch relay copies to best-effort mode.
bool companionTransportActive() {
    if (g_ble.enabled() && g_ble.connected()) return true;
    return g_last_usb_ms != 0 && (millis() - g_last_usb_ms) < kCompanionTimeoutMs;
}

// Board capability facts for the indicator state machine (no hardware -> no output).
IndicatorCaps indicatorCapsForBoard(const board::Board& board) {
    IndicatorCaps caps;
    caps.light = board.hasNotificationLed();
    caps.sound = board.hasBuzzer();
    caps.charging_sense = board.canSenseCharging();
    return caps;
}

// Applies the persisted/companion ui.* configuration and advances the pattern state machine.
void serviceIndicators() {
    IndicatorPolicy policy;
    const EngineConfig& config = g_engine.config();
    policy.led = config.ui_led;
    policy.sound = config.ui_sound;
    policy.quiet = config.ui_quiet;
    policy.heartbeat = config.ui_heartbeat;
    g_indicators.setPolicy(policy);
    hal::setIndicator(g_indicators.update((uint32_t)millis()));
}

uint32_t deviceUniqueWord(uint32_t index) {
#if defined(ARDUINO_ARCH_NRF52) || defined(NRF52_SERIES)
    if (index == 0) return NRF_FICR->DEVICEID[0];
    if (index == 1) return NRF_FICR->DEVICEID[1];
    return NRF_FICR->DEVICEADDR[index & 1];
#elif defined(ESP32)
    const uint64_t mac = ESP.getEfuseMac();
    return index == 0 ? (uint32_t)mac : (uint32_t)(mac >> 32);
#else
    return 0x4F4D3031u ^ index;
#endif
}

// Device key for seeding encryption at rest: derived from the MCU unique id. This protects
// against casual flash extraction only; see firmware/README.md "Key storage".
void deviceKey(uint8_t out[32]) {
    uint8_t material[16];
    for (int i = 0; i < 4; ++i) writeU32Be(material + i * 4, deviceUniqueWord((uint32_t)i));
    om_sha256(material, sizeof(material), out);
}

bool loadOrCreateIdentity() {
    uint8_t key[32];
    deviceKey(key);
    uint8_t sealed[kSealedSeedLen];
    size_t sealed_len = 0;
    if (g_storage.load(kSeedFile, sealed, sizeof(sealed), sealed_len) &&
        sealed_len == kSealedSeedLen) {
        uint8_t seed[32];
        if (openSeedAtRest(sealed, sealed_len, key, seed)) {
            const bool ok = Identity::fromSeed(seed, g_identity);
            secureWipe(seed, sizeof(seed));
            if (ok) return true;
        }
    }
    if (!Identity::generate(hal::randomBytes, nullptr, g_identity)) return false;
    if (!sealSeedAtRest(g_identity.seed, key, hal::randomBytes, nullptr, sealed)) {
        // A failed/weak RNG at first boot must not leave a usable identity that could be
        // regenerated unpredictably on the next boot.
        g_identity.wipe();
        return false;
    }
    if (!g_storage.save(kSeedFile, sealed, sizeof(sealed))) {
        g_identity.wipe();
        return false;
    }
    return true;
}

void defaultChannelPsk(const char* name, uint8_t psk[32]) {
    // Well-known default channel for out-of-the-box mesh testing. Documented in firmware/README
    // and docs/hardware/boards.md: it is a public channel, not a secret; users should add their
    // own channel PSK via the companion ConfigSet API.
    char material[96];
    const char domain[] = "openmesh/v1/default-channel";
    const size_t domain_len = sizeof(domain) - 1;
    std::memcpy(material, domain, domain_len);
    const size_t name_len = std::strlen(name);
    std::memcpy(material + domain_len, name, name_len);
    uint8_t digest[32];
    om_sha256(material, domain_len + name_len, digest);
    std::memcpy(psk, digest, 32);
}

bool configureEngine() {
    EngineConfig config;
    config.cls = NodeClass::Client;
    switch (g_board->default_role) {
        case board::DefaultRole::Tracker: config.cls = NodeClass::Tracker; break;
        case board::DefaultRole::Repeater: config.cls = NodeClass::Repeater; break;
        case board::DefaultRole::Gateway: config.cls = NodeClass::Gateway; break;
        case board::DefaultRole::Client: config.cls = NodeClass::Client; break;
    }
    config.store_role = g_board->default_role == board::DefaultRole::Repeater ||
                        g_board->default_role == board::DefaultRole::Gateway;
    // Default: participate in managed flooding. The persisted `mesh.relay` config key (default 1)
    // may override this at boot; companion-attached radios can disable relaying to save airtime.
    config.relay_role = true;
    config.accept_channels = true;
    config.position_sharing = g_board->gps.module != board::GnssModule::None;
    config.default_ttl = kDefaultTtl;
    config.profile = profileByName(g_board->default_profile);
    if (config.profile == nullptr) config.profile = &kMediumFast;
    config.region = regionByName(g_board->default_region);
    if (config.region == nullptr) config.region = &defaultRegion();
    // A board default profile may not be legal in its default region (e.g. a 500 kHz preset in
    // EU868); fall back rather than transmit an illegal bandwidth.
    if (!profileFitsRegion(*config.profile, *config.region)) {
        config.profile = (config.region == &kRegionEu433) ? &kLongFast : &kMediumFast;
    }
    // v0.5.0: defaults are the legal maxima, limited by the board PA cap.
    config.hardware_max_power_dbm = g_board->max_tx_power_dbm;
    config.tx_power_dbm = effectivePowerDbm(*config.region, config.hardware_max_power_dbm, -1,
                                            false);
    config.announce_interval_ms =
        config.store_role ? (uint32_t)kAnnounceIntervalRelayMs : (uint32_t)kAnnounceIntervalClientMs;
    config.telemetry_interval_ms = 900000;
    // Indicator defaults are conservative: sound only where the board documents a buzzer, and no
    // permanent heartbeat on solar boards. Persisted ui.* values override these in begin().
    config.ui_led = true;
    // Sound is opt-in until the buzzer parts are bench-verified; light patterns work everywhere.
    config.ui_sound = false;
    config.ui_quiet = false;
    config.ui_heartbeat = !g_board->has_solar;
    config.caps = 0;
    if (g_board->has_usb) config.caps |= kCapUsb;
    if (g_board->has_ble && OM_ENABLE_BLE) config.caps |= kCapBle;
    if (g_board->gps.module != board::GnssModule::None) config.caps |= kCapGps;
    if (g_board->has_wifi) config.caps |= kCapWifi;
    if (g_board->has_ethernet) config.caps |= kCapEthernet;
    if (g_board->has_solar) config.caps |= kCapSolar;
    if (g_board->ux.has_screen) config.caps |= kCapScreen;
    config.name_len = (uint8_t)std::snprintf(config.name, sizeof(config.name), "%s-%02x%02x",
                                             g_board->id, g_identity.nodeId().b[0],
                                             g_identity.nodeId().b[1]);
    if (!g_engine.begin(g_identity, config, hal::randomBytes, nullptr, &g_storage)) return false;
    uint8_t channel_psk[32];
    defaultChannelPsk(OM_DEFAULT_CHANNEL_NAME, channel_psk);
    // The documented default channel is deliberately public (well-known PSK, see firmware/README
    // and docs/hardware/boards.md). Only channels marked public are eligible for page-cache
    // ingest; companion-added channels stay private unless the boot code marks them.
    g_engine.setChannel(OM_DEFAULT_CHANNEL_NAME, channel_psk, /*public_channel=*/true);
    // Engine::begin() already loaded the atomic store slots and the sequence state.
    g_engine.start(millis());
    return true;
}

void companionSend(const CompanionMsg& msg) {
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagSendEnter);
#endif
    const size_t chunk_len =
        encodeCompanionChunk(msg, g_companion_chunk, sizeof(g_companion_chunk));
    if (chunk_len == 0) return;
    const size_t slip_len = slipEncode(g_companion_chunk, chunk_len, g_companion_slip,
                                       sizeof(g_companion_slip));
    if (slip_len == 0) return;
    // Only write to links that recently carried a companion Hello; a USB CDC write with no
    // host attached can block.
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagSendUsb);
#endif
    if (millis() - g_last_usb_ms < kCompanionTimeoutMs) g_usb.write(g_companion_slip, slip_len);
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagSendBle);
#endif
    if (g_ble.enabled() && g_ble.connected() && millis() - g_last_ble_ms < kCompanionTimeoutMs) {
        g_ble.write(g_companion_slip, slip_len);
    }
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagSendDone);
#endif
}

void sendEvent(const char* kind, const char* detail) {
    CompanionMsg& msg = g_event_msg;
    msg.type = CompanionType::Event;
    std::snprintf(msg.kind, sizeof(msg.kind), "%s", kind);
    std::snprintf(msg.detail, sizeof(msg.detail), "%s", detail);
    companionSend(msg);
}

void drainEvents() {
    while (g_engine.events().size() > 0) {
        const EngineEvent& event = g_engine.events().at(0);
        switch (event.type) {
            case EventType::RxFrame: {
                CompanionMsg& msg = g_tx_msg;
                msg.type = CompanionType::Rx;
                const size_t len = event.frame_len;
                std::memcpy(msg.frame, event.frame, len);
                msg.frame_len = (uint16_t)len;
                msg.rssi = event.rssi;
                msg.snr = event.snr;
                std::snprintf(msg.link, sizeof(msg.link), event.link == Link::Ble ? "ble" : "lora");
                msg.at_ms = millis();
                companionSend(msg);
                ++g_ble_rx_events_fwd;
                if (companionTransportActive()) g_engine.noteCompanionActivity(millis());
                // Remember whether this frame was addressed to a channel, so the following
                // AppMessage event can choose the channel vs direct notification pattern.
                {
                    Frame rx;
                    if (decodeFrame(event.frame, event.frame_len, rx).ok()) {
                        g_rx_is_channel = isChannelAddress(rx.dst);
                    }
                }
                break;
            }
            case EventType::LowBattery:
                sendEvent("low_battery", event.detail);
                g_indicators.play(indicatorEventForEngineEvent(event, false),
                                  (uint32_t)millis());
                break;
            case EventType::StoreDelivered:
                sendEvent("store_deliver", "envelope replayed");
                g_indicators.play(IndicatorEvent::Delivery, (uint32_t)millis());
                break;
            case EventType::Error:
                sendEvent("error", event.detail);
                g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
                break;
            case EventType::Announce:
                sendEvent("announce_rx", event.announce.name);
                g_indicators.play(IndicatorEvent::LinkUp, (uint32_t)millis());
                break;
            case EventType::AppMessage:
                // The raw Rx frame already carried this message; the pattern distinguishes a
                // direct message from a channel message.
                g_indicators.play(indicatorEventForEngineEvent(event, g_rx_is_channel),
                                  (uint32_t)millis());
                break;
            case EventType::GpsFix:
                sendEvent("gps_fix", "position acquired");
                break;
        }
        g_engine.events().popFront();
    }
}

#if OM_BLE_TX_DIAG
// Symbolic names for the RadioLib status codes we expect on LoRa TX failures (RadioLib 7.8.1
// TypeDef.h). Printed with the txfail correlation lines so the bridge log can be interpreted
// without a lookup table: -5 = TX_TIMEOUT (radio busy / missed IRQ), -7 = CRC_MISMATCH (stale
// IRQ/chip state rather than a normal TX failure), -2 = CHIP_NOT_FOUND (SPI/hardware).
const char* radioTxErrorName(int16_t code) {
    switch (code) {
        case 0: return "NONE";
        case -1: return "UNKNOWN";
        case -2: return "CHIP_NOT_FOUND";
        case -3: return "MEMORY";
        case -4: return "PACKET_TOO_LONG";
        case -5: return "TX_TIMEOUT";
        case -6: return "RX_TIMEOUT";
        case -7: return "CRC_MISMATCH";
        case -8: return "INVALID_BANDWIDTH";
        case -9: return "INVALID_SPREADING_FACTOR";
        case -10: return "INVALID_CODING_RATE";
        case -11: return "INVALID_BIT_RANGE";
        case -12: return "INVALID_FREQUENCY";
        case -13: return "INVALID_OUTPUT_POWER";
        case -16: return "SPI_WRITE_FAILED";
        case -17: return "INVALID_CURRENT_LIMIT";
        case -18: return "INVALID_PREAMBLE_LENGTH";
        case -20: return "WRONG_MODEM";
        case -25: return "UNSUPPORTED";
        case -30: return "PACKET_TOO_SHORT";
        default: return "OTHER";
    }
}
#endif

void drainOutbox() {
    if (g_engine.txBlocked()) {
        // Fail closed: never let a frame queued before the fault reach the radio.
        while (g_engine.outbox().size() > 0) g_engine.outbox().removeAt(0);
        return;
    }
    uint8_t encoded[kMtu];
    const size_t none = SIZE_MAX;
    while (g_engine.outbox().size() > 0) {
        // App-forwarded frames and the radio's own control frames jump ahead of relay copies:
        // relay work is best-effort and must never delay the phone's window ACKs.
        const uint32_t now_ms = (uint32_t)millis();
        size_t index = none;
        for (size_t i = 0; i < g_engine.outbox().size() && index == none; ++i) {
            if (!g_engine.outbox().at(i).relay) index = i;
        }
        if (index == none) {
            // Only relay copies are queued: a copy held by the relay hold (F15/F20) stays queued
            // until its release time, so the radio keeps receiving the sender's burst; the loop
            // retries on its next iteration.
            for (size_t i = 0; i < g_engine.outbox().size(); ++i) {
                if (om::Engine::relayCopyDue(g_engine.outbox().at(i), now_ms)) {
                    index = i;
                    break;
                }
            }
        }
        if (index == none) break;
        const OutFrame& out = g_engine.outbox().at(index);
        const bool app_frame = out.app;
        const bool ack_frame = app_frame && isAckFrame(out.frame);
        const size_t len = out.frame.encode(encoded, sizeof(encoded));
        if (len > 0) {
            ++g_radio_tx_attempts;
#if OM_F17_ENABLED
            hal::diagStage(hal::kDiagDrainOutboxPreTx);
#endif
            if (!g_radio.transmit(encoded, len)) {
                // Radio TX failure: the frame is discarded here (no retry). Counted separately from
                // malformed RX frames so a wedged/refusing transmitter is distinguishable.
                ++g_radio_tx_fail;
                if (ack_frame) ++g_app_ack_tx_fail;
#if OM_BLE_TX_DIAG
                // Correlate with the bridge's per-frame RX/ACK logs: destination node-id prefix,
                // seq, ACK msg_ref (body[1..4], plaintext in the sealed-body layout) and the
                // RadioLib status code (busy/half-duplex vs hardware fault).
                if (g_txfail_logged < 32) {
                    ++g_txfail_logged;
                    uint32_t ack_ref = 0;
                    if (ack_frame && out.frame.body_len >= 5) {
                        ack_ref = ((uint32_t)out.frame.body[1] << 24) |
                                  ((uint32_t)out.frame.body[2] << 16) |
                                  ((uint32_t)out.frame.body[3] << 8) | (uint32_t)out.frame.body[4];
                    }
                    Serial.printf(
                        "[om] txfail dst=%02X%02X%02X%02X seq=%lu ack=%d ref=0x%08lX "
                        "err=%d(%s) app=%d txq=%lu at=%lu\n",
                        out.frame.dst.b[0], out.frame.dst.b[1], out.frame.dst.b[2],
                        out.frame.dst.b[3], (unsigned long)out.frame.seq, ack_frame ? 1 : 0,
                        (unsigned long)ack_ref, (int)g_radio.lastTxError(),
                        radioTxErrorName(g_radio.lastTxError()), app_frame ? 1 : 0,
                        (unsigned long)g_engine.outbox().size(), (unsigned long)millis());
                }
#endif
            } else {
                ++g_radio_tx_ok;
                if (ack_frame) ++g_app_ack_tx_ok;
#if OM_F17_ENABLED
                hal::diagStage(hal::kDiagDrainOutboxPostTx);
#endif
                g_radio.startReceive();
#if OM_F17_ENABLED
                hal::diagStage(hal::kDiagDrainOutboxPostStartRx);
#endif
            }
        } else {
            ++g_tx_encode_fail;  // encode failure: previously discarded silently
        }
        g_engine.outbox().removeAt(index);
    }
}

void handleCompanionMessage(const CompanionMsg& msg) {
#if OM_F17_ENABLED
    // F17 v2: generic handler marker; the Hello and Tx cases set more specific stages.
    hal::diagStage(hal::kDiagHandleEnter);
#endif
    switch (msg.type) {
        case CompanionType::Hello: {
#if OM_F17_ENABLED
            hal::diagStage(hal::kDiagHelloEnter);
#endif
            g_engine.fillHelloAck(g_tx_msg);
            companionSend(g_tx_msg);
#if OM_F17_ENABLED
            hal::diagStage(hal::kDiagHelloAckSent);
#endif
            sendEvent("boot", OM_FW_VERSION);
#if OM_F17_ENABLED
            hal::diagStage(hal::kDiagHelloBootSent);
            // F17: previous-run breadcrumb as a companion event, so a reset cycle with the bridge
            // attached shows the last stage in the bridge log ("serial radio event
            // kind=breadcrumb detail=...") right after the boot event. The detail merges the
            // .noinit record of the run that ended in this reset with the GPREGRET2 marker; see
            // hal_diag.h for the fields.
            sendEvent("breadcrumb", hal::diagBreadcrumbEvent());
            if (hal::diagPrevHardfault()) {
                // F17 v2c: the previous run's HardFault: stacked pc/lr/cfsr/hfsr, then the
                // faulting context (EXC_RETURN / frame SP / PSP / MSP) and the current task
                // (xPSR / task name / TCB). Split into three Events because the detail buffer is
                // 64 bytes.
                sendEvent("hardfault", hal::diagHardfaultEvent());
                sendEvent("hfctx", hal::diagHardfaultCtxEvent());
                sendEvent("hftask", hal::diagHardfaultTaskEvent());
                sendEvent("hfstacks", hal::diagHfStacksEvent(0));
                sendEvent("hfstacks2", hal::diagHfStacksEvent(1));
            }
            // Free stack of every task in bytes (two Events: 64-byte detail buffer).
            sendEvent("stacks", hal::diagStacksEvent(0));
            sendEvent("stacks2", hal::diagStacksEvent(1));
            hal::diagStage(hal::kDiagHelloCrumbSent);
#endif
            if (g_fail_closed) sendEvent("error", "fail_closed");
            else if (!g_engine.sequenceAvailable()) sendEvent("error", "sequence_unavailable");
            g_indicators.play(IndicatorEvent::CompanionConnected, (uint32_t)millis());
#if OM_F17_ENABLED
            hal::diagStage(hal::kDiagHelloDone);
#endif
            break;
        }
        case CompanionType::ConfigGet: {
            g_engine.fillConfig(g_tx_msg);
            companionSend(g_tx_msg);
            break;
        }
        case CompanionType::ConfigSet: {
            if (!g_engine.applyConfig(msg.key, msg.value)) {
                const char* detail = "unknown_config_key";
                if (std::strcmp(msg.key, "radio.profile") == 0) {
                    detail = "profile_bw_exceeds_region_bw";
                } else if (std::strcmp(msg.key, "radio.frequency") == 0) {
                    detail = "frequency_out_of_range";
                } else if (std::strcmp(msg.key, "radio.duty_override") == 0) {
                    detail = "duty_override_out_of_range";
                } else if (std::strcmp(msg.key, "radio.region") == 0) {
                    detail = "unknown_region";
                }
                sendEvent("error", detail);
                g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
            } else {
                g_engine.fillConfig(g_tx_msg);
                companionSend(g_tx_msg);
            }
            break;
        }
        case CompanionType::Tx:
            if (g_fail_closed || g_engine.txBlocked()) {
                sendEvent("error", "tx_disabled_fail_closed");
                g_indicators.play(IndicatorEvent::TxDenied, (uint32_t)millis());
            } else if (msg.frame_len > kMtu) {
                sendEvent("error", "frame_too_large");
                g_indicators.play(IndicatorEvent::TxDenied, (uint32_t)millis());
            } else {
#if OM_F17_ENABLED
                hal::diagStage(hal::kDiagTxHandlerEnter);
#endif
                const bool app_ok = g_engine.originateFromApp(msg.frame, msg.frame_len, millis());
#if OM_F17_ENABLED
                hal::diagStage(hal::kDiagTxHandlerDone);
#endif
                if (!app_ok) {
                    sendEvent("error", "tx_rejected");
                    g_indicators.play(IndicatorEvent::TxDenied, (uint32_t)millis());
                }
            }
            break;
        case CompanionType::StatsGet: {
            g_engine.fillStats(g_tx_msg);
            companionSend(g_tx_msg);
            break;
        }
        case CompanionType::Ping: {
            g_tx_msg.type = CompanionType::Pong;
            g_tx_msg.nonce = msg.nonce;
            companionSend(g_tx_msg);
            break;
        }
        case CompanionType::Reset:
            sendEvent("boot", "reset requested");
            delay(200);
            hal::systemReset();
            break;
        default:
            break;
    }
}

void pollCompanion() {
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagCompUsbRead);
#endif
    int n = g_usb.read(g_companion_rx, sizeof(g_companion_rx));
    for (int i = 0; i < n; ++i) {
        if (g_usb_slip.feed(g_companion_rx[i]) && g_usb_slip.frameValid()) {
            if (decodeCompanionChunk(g_usb_slip.chunk(), g_usb_slip.chunkLen(), g_rx_msg)) {
                g_last_usb_ms = millis();
                g_engine.noteCompanionActivity(g_last_usb_ms);
                handleCompanionMessage(g_rx_msg);
            } else {
                ++g_companion_decode_fail;
            }
        }
    }
    if (g_ble.enabled()) {
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagCompBleRead);
#endif
        n = g_ble.read(g_companion_rx, sizeof(g_companion_rx));
        for (int i = 0; i < n; ++i) {
            if (g_ble_slip.feed(g_companion_rx[i]) && g_ble_slip.frameValid()) {
                if (decodeCompanionChunk(g_ble_slip.chunk(), g_ble_slip.chunkLen(), g_rx_msg)) {
                    g_last_ble_ms = millis();
                    g_engine.noteCompanionActivity(g_last_ble_ms);
                    handleCompanionMessage(g_rx_msg);
                } else {
                    ++g_companion_decode_fail;
                }
            }
        }
    }
}

void pollRadio() {
    uint8_t buffer[kMtu];
    int16_t rssi = 0;
    int16_t snr = 0;
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagRadioRxEnter);
#endif
    const int len = g_radio.receive(buffer, sizeof(buffer), rssi, snr);
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagRadioRxDone);
#endif
    const uint32_t now_ms = (uint32_t)millis();
    // F19: a receive error is reported once per fault (then at most every 30 s); a run of errors
    // is a dead receive path and is recovered at once, escalating to a deeper re-init and — only
    // after the radio proved healthy since boot, and rarely — a device reset.
    switch (g_radio_health.noteReceive(len >= 0, now_ms)) {
        case om::RadioHealth::Report::RadioError:
            sendEvent("radio_error", "receive");
            g_indicators.play(IndicatorEvent::Error, now_ms);
            break;
        case om::RadioHealth::Report::RadioRecovered:
            sendEvent("radio_recovered", "receive");
            break;
        case om::RadioHealth::Report::Silent:
            break;
    }
    switch (g_radio_health.action(now_ms)) {
        case om::RadioHealth::Action::RecoverRadio: {
            const bool ok = g_radio.hardRecover(now_ms);
            g_radio_health.noteRecoverFinished(ok, (uint32_t)millis());
            if (!ok) sendEvent("radio_error", "reinit_failed");
            break;
        }
        case om::RadioHealth::Action::DeepRecoverRadio: {
            const bool ok = g_radio.deepRecover();
            g_radio_health.noteRecoverFinished(ok, (uint32_t)millis());
            if (!ok) sendEvent("radio_error", "reinit_failed_deep");
            break;
        }
        case om::RadioHealth::Action::ResetDevice:
            // Last resort for a radio that worked after this boot and then died: restart the MCU
            // (bounded: at most once per kResetIntervalMs, never for a radio dead from boot).
            sendEvent("radio_error", "device_reset");
            Serial.println("[om] radio health: resetting the device");
            Serial.flush();
            delay(200);
            hal::systemReset();
            break;
        case om::RadioHealth::Action::None:
            break;
    }
    if (len > 0) {
        g_engine.onBytes(buffer, (size_t)len, Link::Lora, rssi, snr, millis());
        if (!g_lora_rx_seen) {
            // Link/connection feedback: the first valid mesh frame heard after boot.
            g_lora_rx_seen = true;
            g_indicators.play(IndicatorEvent::LinkUp, (uint32_t)millis());
        }
    }
}

void pollGps() {
    if (g_board->gps.module == board::GnssModule::None) return;
    uint8_t buffer[128];
    const int n = hal::gpsRead(buffer, sizeof(buffer));
    for (int i = 0; i < n; ++i) {
        g_gps.feed((char)buffer[i], millis());
    }
    if (g_gps.fix().valid) {
        if (!g_gps_emitted) {
            g_gps_emitted = true;
            EngineEvent event;
            event.type = EventType::GpsFix;
            g_engine.events().push(event);
        }
        // Emit at most one position per five minutes; the engine also rate-limits.
        if (millis() - g_last_gps_ms >= 60000u) {
            g_last_gps_ms = millis();
            g_engine.setGpsFix(g_gps.fix(), millis());
        }
    }
}

void pollButton() {
    if (g_board->ux.button < 0) return;
    const bool pressed = hal::buttonPressed();
    if (pressed && g_button_down_ms == 0) {
        g_button_down_ms = millis();
        g_indicators.play(IndicatorEvent::ButtonPress, (uint32_t)g_button_down_ms);
    }
    if (pressed && !g_button_handled && millis() - g_button_down_ms > 3000u) {
        g_button_handled = true;
        g_indicators.play(IndicatorEvent::ButtonLongPress, (uint32_t)millis());
        Frame announce;
        if (g_engine.buildAnnounce(millis(), announce)) sendEvent("announce_tx", "button");
    }
    if (!pressed) {
        g_button_down_ms = 0;
        g_button_handled = false;
    }
}

// Tracks the last radio configuration handed to the HAL so region/profile/power/frequency
// ConfigSet changes are applied without a reboot, and logs the regulatory warning once per
// activation.
struct AppliedRadioConfig {
    const om::LoraProfile* profile = nullptr;
    const om::Region* region = nullptr;
    int8_t power_dbm = 0;
    uint32_t frequency_khz = 0;
    bool valid = false;
};
AppliedRadioConfig g_applied_radio;
bool g_override_warning_logged = false;

void applyRadioConfigIfChanged() {
    const om::EngineConfig& config = g_engine.config();
    const int8_t power = config.tx_power_dbm;
    const uint32_t freq = config.frequency_override_khz;
    const bool changed = !g_applied_radio.valid ||
                         g_applied_radio.profile != config.profile ||
                         g_applied_radio.region != config.region ||
                         g_applied_radio.power_dbm != power ||
                         g_applied_radio.frequency_khz != freq;
    if (changed) {
        const bool ok = g_radio.reconfigure(*config.profile, *config.region, power, freq);
        if (!ok) {
            sendEvent("radio_error", "reconfigure");
            g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
        }
        g_applied_radio.profile = config.profile;
        g_applied_radio.region = config.region;
        g_applied_radio.power_dbm = power;
        g_applied_radio.frequency_khz = freq;
        g_applied_radio.valid = true;
    }
    if (g_engine.overrideActive() && !g_override_warning_logged) {
        g_override_warning_logged = true;
        Serial.println();
        Serial.println("WARNING: regulatory override active - may violate local law.");
        Serial.println(om::kRegulatoryOverrideWarning);
        sendEvent("error", "regulatory_override_active");
    } else if (!g_engine.overrideActive()) {
        g_override_warning_logged = false;
    }
}

}  // namespace

// First-article startup tracing: this runs before setup() (static/global constructors). It uses
// direct GPIO if available so it can report that the application image itself started.
#if defined(OM_BOOT_TRACE)
extern "C" void om_boot_trace_ctor(void) __attribute__((constructor(101)));
extern "C" void om_boot_trace_ctor(void) {
    pinMode(LED_BUILTIN, OUTPUT);
    for (int i = 0; i < 3; ++i) {
        digitalWrite(LED_BUILTIN, HIGH);
        for (volatile int j = 0; j < 400000; ++j) {
        }
        digitalWrite(LED_BUILTIN, LOW);
        for (volatile int j = 0; j < 400000; ++j) {
        }
    }
}
#endif

void setup() {
    // Trace marker: LED solid before USB/serial so a silent crash after setup entry is visible too.
#if defined(OM_BOOT_TRACE)
    pinMode(LED_BUILTIN, OUTPUT);
    digitalWrite(LED_BUILTIN, HIGH);
#endif
    // USB/serial first: the init markers below must be visible even if a later step fails.
    Serial.begin(115200);
    delay(250);
    Serial.println();
    Serial.println("[om] setup: begin");
#if OM_F17_ENABLED
    // F17: snapshot + print the previous run's retained breadcrumb over USB, then start a fresh
    // retained record for this run.
    hal::diagInit();
#endif
    delay(150);
#if defined(OM_EARLY_STOP)
    Serial.println("[om] EARLY STOP: USB alive"); Serial.flush();
    for (;;) { digitalWrite(LED_BUILTIN, (millis() / 500) % 2 ? HIGH : LOW); delay(1000); }
#endif
    g_board = &board::get();
    Serial.printf("[om] board=%s\n", g_board->id); Serial.flush(); delay(150);
#if defined(OM_ENABLE_SOFTDEVICE) && (OM_ENABLE_SOFTDEVICE)
    // BLE-compiled-out images still enable the SoftDevice: InternalFS flash writes use sd_flash_*
    // SVCs that need it. Must happen before g_storage.begin()/identity load. The TinyUSB <-> SD
    // hand-off this triggers runs once here, before the companion link is used.
    {
        const bool sd_ok = hal::beginSoftDevice();
        Serial.printf("[om] softdevice=%s (BLE closed)\n", sd_ok ? "ok" : "ERROR");
        Serial.flush();
        delay(150);
    }
#endif
#if OM_ENABLE_BLE
#if defined(ARDUINO_ARCH_NRF52) || defined(NRF52_SERIES)
    // nRF52: enable the SoftDevice during setup, but start BLE advertising only after boot (see
    // loop()). Advertising/connectable radio activity overlapping setup's USB hand-off and the
    // radio bring-up made the BLE-on images unstable (T1000-E power-on resets, RAK USB
    // re-enumeration); separating them gives stable USB + BLE on both first articles (verified
    // 2026-11-27). The SoftDevice also has to be on for InternalFS sd_flash_* writes.
    {
        const bool sd_ok = hal::beginSoftDevice();
        Serial.printf("[om] softdevice=%s (BLE advertised after boot)\n", sd_ok ? "ok" : "ERROR");
        Serial.flush(); delay(150);
    }
#else
    {
        char device_name[24];
        std::snprintf(device_name, sizeof(device_name), "%s", g_board->display_name);
        const bool ble_ok = g_ble.begin(device_name);
        Serial.printf("[om] ble=%s\n", ble_ok ? "ok" : "ERROR"); Serial.flush(); delay(150);
    }
#endif
#endif
    hal::initUx(*g_board);
    g_indicators.begin(indicatorCapsForBoard(*g_board), (uint32_t)millis());
    Serial.println("[om] ux"); Serial.flush(); delay(150);
    g_storage.begin();
    Serial.println("[om] storage"); Serial.flush(); delay(150);
    if (!loadOrCreateIdentity()) {
        g_fail_closed = true;
        sendEvent("error", "identity_rng");
        g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
        Serial.println("[om] identity: ERROR (fail closed)");
        Serial.flush();
    } else {
        Serial.println("[om] identity"); Serial.flush(); delay(150);
    }
    if (!g_fail_closed && !configureEngine()) {
        g_fail_closed = true;
        sendEvent("error", "engine_init");
        g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
        Serial.println("[om] engine: ERROR (fail closed)");
        Serial.flush();
    } else if (!g_fail_closed) {
        if (!g_engine.sequenceAvailable()) {
            sendEvent("error", "sequence_unavailable");
            g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
            Serial.println("[om] sequence: ERROR (TX disabled)");
            Serial.flush();
        } else {
            Serial.println("[om] engine"); Serial.flush(); delay(150);
        }
    }
    // Apply the (possibly persisted) ui.* indicator policy before the boot/ready patterns, so a
    // persisted ui.quiet suppresses the boot indication too.
    serviceIndicators();
    g_indicators.play(IndicatorEvent::Boot, (uint32_t)millis());
    serviceIndicators();  // light held on for the boot indication
    if (g_board->gps.module != board::GnssModule::None) {
        hal::gpsBegin(*g_board);
        Serial.println("[om] gps"); Serial.flush(); delay(150);
    }
    const bool radio_ok = g_radio.begin(*g_board, *g_engine.config().profile,
                                        *g_engine.config().region,
                                        g_engine.config().tx_power_dbm,
                                        g_engine.config().frequency_override_khz);
    Serial.printf("[om] radio=%s\n", radio_ok ? "ok" : "ERROR"); Serial.flush(); delay(150);
    g_usb.begin();
    Serial.println("[om] usb"); Serial.flush(); delay(250);
    g_indicators.play(IndicatorEvent::Ready, (uint32_t)millis());
    serviceIndicators();
    g_applied_radio.profile = g_engine.config().profile;
    g_applied_radio.region = g_engine.config().region;
    g_applied_radio.power_dbm = g_engine.config().tx_power_dbm;
    g_applied_radio.frequency_khz = g_engine.config().frequency_override_khz;
    g_applied_radio.valid = radio_ok;
    if (g_engine.overrideActive()) {
        g_override_warning_logged = true;
        Serial.println();
        Serial.println("WARNING: regulatory override restored from flash - may violate local law.");
        Serial.println(om::kRegulatoryOverrideWarning);
    }
    g_last_store_save_ms = millis();
    g_last_battery_ms = 0;
    if (!radio_ok) {
        sendEvent("radio_error", "init");
        g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
    }
    char node_hex[17];
    g_engine.identity().nodeId().toHex(node_hex);
    Serial.printf("OpenMesh %s on %s, node %s, radio %s\n", OM_FW_VERSION, g_board->id, node_hex,
                  radio_ok ? "ok" : "ERROR");
#if OM_F17_ENABLED
    // F17: all blocking bring-up is done; start the watchdog before entering the loop.
    hal::diagStage(hal::kDiagSetupDone);
    hal::diagWdtStart();
    // F17 v2: repeat the boot report now that USB CDC is up, so a serial reader that opened the
    // port slightly after the reset still captures it.
    hal::diagBootReport();
#endif
}

void loop() {
    const uint64_t now = millis();
#if OM_F17_ENABLED
    hal::diagLoopTick();
    hal::diagStage(hal::kDiagLoopTop);
#endif
#if OM_ENABLE_BLE && (defined(ARDUINO_ARCH_NRF52) || defined(NRF52_SERIES))
    // Start advertising once the boot-time USB hand-off and radio bring-up have settled.
    static bool s_ble_started = false;
    if (!s_ble_started && now >= 5000u) {
        char device_name[24];
        std::snprintf(device_name, sizeof(device_name), "%s", g_board->display_name);
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagBleBeginEnter);
#endif
        const bool ble_ok = g_ble.begin(device_name);
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagBleBeginDone);
#endif
        s_ble_started = true;
        Serial.printf("[om] ble=%s\n", ble_ok ? "ok" : "ERROR");
        Serial.flush();
    }
#endif
    if (!g_fail_closed) {
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagPollRadioEnter);
#endif
        pollRadio();
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagPollRadioDone);
#endif
    }
    // Radio health watchdog: a live retune (ConfigSet / app settings push) used to leave the
    // transceiver in standby with the receiver disarmed. The HAL now re-arms on retune and this
    // watchdog recovers any other "deaf but MCU alive" state without rebooting the node.
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagPollHealthEnter);
#endif
    g_radio.pollHealth((uint32_t)now);
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagPollHealthDone);
#endif
    for (const char* radio_detail = g_radio.takeRadioEvent(); radio_detail != nullptr;
         radio_detail = g_radio.takeRadioEvent()) {
        if (std::strcmp(radio_detail, "reinit_failed") == 0) {
            sendEvent("radio_error", radio_detail);
            g_indicators.play(IndicatorEvent::Error, (uint32_t)millis());
        } else {
            sendEvent("radio_recovered", radio_detail);
        }
    }
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagPollCompanionEnter);
#endif
    pollCompanion();
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagPollCompanionDone);
#endif
#if OM_ENABLE_BLE
    // Drain companion replies/events toward the BLE app at the link's pace (burst-safe queue).
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagBleServiceEnter);
#endif
    g_ble.service();
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagBleServiceDone);
#endif
#endif
    // Relay copies are best-effort while a companion app is attached (relay priority), including
    // across the bridge's ~12 s paced-batch gaps.
    g_engine.setCompanionLinkActive(companionTransportActive());
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagCompanionLinkDone);
#endif
#if OM_ENABLE_BLE
#if OM_BLE_TX_DIAG
    {
        static uint32_t s_ble_stats_ms = 0;
        static uint32_t s_ble_drops_seen = 0;
        const uint32_t ble_drops = g_ble.droppedFrames();
        const bool drop_changed = ble_drops != s_ble_drops_seen;
        if (drop_changed || now - s_ble_stats_ms >= 10000u) {
            s_ble_stats_ms = (uint32_t)now;
            if (drop_changed || g_ble.sentChunks() > 0 || g_ble.queuedBytes() > 0) {
                Serial.printf(
                    "[om] ble tx mtu=%u q=%lu peak=%lu sent=%lu fail=%lu drops=%lu drop_bytes=%lu "
                    "rx=%lu fwd=%lu evdrop=%lu relayed=%lu txf=%lu txair=%lu "
                    "txq=%lu apptx=%lu acktx=%lu acktxok=%lu acktxfail=%lu appair=%lu "
                    "reldef=%lu relvict=%lu "
                    "txatt=%lu txok=%lu txfail=%lu encfail=%lu slipdrop=%lu blerxdrop=%lu "
                    "decfail=%lu\n",
                    (unsigned)g_ble.mtu(), (unsigned long)g_ble.queuedBytes(),
                    (unsigned long)g_ble.peakQueuedBytes(), (unsigned long)g_ble.sentChunks(),
                    (unsigned long)g_ble.notifyFailures(), (unsigned long)ble_drops,
                    (unsigned long)g_ble.droppedBytes(),
                    (unsigned long)g_engine.stats().rx_frames,
                    (unsigned long)g_ble_rx_events_fwd,
                    (unsigned long)g_engine.stats().events_dropped,
                    (unsigned long)g_engine.stats().relayed,
                    (unsigned long)g_engine.stats().tx_frames,
                    (unsigned long)g_engine.stats().airtime_ms,
                    (unsigned long)g_engine.outbox().size(),
                    (unsigned long)g_engine.stats().app_tx_frames,
                    (unsigned long)g_engine.stats().app_ack_tx_frames,
                    (unsigned long)g_app_ack_tx_ok, (unsigned long)g_app_ack_tx_fail,
                    (unsigned long)g_engine.stats().app_tx_airtime_ms,
                    (unsigned long)g_engine.stats().relay_deferred,
                    (unsigned long)g_engine.stats().relay_evicted,
                    (unsigned long)g_radio_tx_attempts, (unsigned long)g_radio_tx_ok,
                    (unsigned long)g_radio_tx_fail, (unsigned long)g_tx_encode_fail,
                    (unsigned long)(g_usb_slip.framesDropped() + g_ble_slip.framesDropped()),
                    (unsigned long)g_ble.rxOverflowBytes(),
                    (unsigned long)g_companion_decode_fail);
            }
            s_ble_drops_seen = ble_drops;
        }
    }
#endif  // OM_BLE_TX_DIAG
#endif
    applyRadioConfigIfChanged();
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagRadioConfigDone);
#endif
    if (!g_fail_closed) {
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagEngineTickEnter);
#endif
        g_engine.tick(now);
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagEngineTickDone);
        hal::diagStage(hal::kDiagDrainEventsEnter);
#endif
        drainEvents();
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagDrainEventsDone);
#endif
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagDrainOutboxEnter);
#endif
        drainOutbox();
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagDrainOutboxDone);
#endif
        static bool s_rng_fault_logged = false;
        if (g_engine.rngFaulted() && !s_rng_fault_logged) {
            s_rng_fault_logged = true;
            Serial.println("[om] RNG fault: TX disabled (fail closed)");
            Serial.flush();
        }
    }
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagLoopPostEngine);
#endif

    if (!g_fail_closed && now - g_last_battery_ms >= kBatteryIntervalMs) {
        g_last_battery_ms = now;
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagBatteryEnter);
#endif
        const BatteryReading reading = hal::readBattery(*g_board);
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagBatteryReadDone);
#endif
        g_engine.setBattery(reading, now);
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagBatteryDone);
#endif
        const bool charging = reading.valid && reading.charging;
        if (charging && !g_charging_seen) {
            // The board's status pin reports charge complete, not "charging" (board.h).
            g_indicators.play(IndicatorEvent::ChargeComplete, (uint32_t)now);
        }
        g_charging_seen = charging;
        const uint64_t wall = hal::wallTimeMs();
        if (wall != 0) g_engine.setWallTime(wall, now);
    }
    if (!g_fail_closed) {
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagGpsEnter);
#endif
        pollGps();
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagGpsDone);
#endif
        pollButton();
#if OM_F17_ENABLED
        hal::diagStage(hal::kDiagButtonDone);
#endif
    }

    if (!g_fail_closed && now - g_last_store_save_ms >= kStoreSaveIntervalMs) {
        g_last_store_save_ms = now;
        if (g_engine.store().dirty()) g_engine.saveStore(now);
    }
#if OM_F17_ENABLED
    hal::diagStage(hal::kDiagStoreSaveDone);
#endif
    // Hardware indicators: watch engine/radio counters for TX refusals and deliveries, then let
    // the pattern state machine drive the LED/buzzer. This is the only LED/buzzer writer.
    const uint32_t budget_drops = g_engine.stats().budget_drops;
    if (budget_drops != g_budget_drops_seen) {
        g_budget_drops_seen = budget_drops;
        g_indicators.play(IndicatorEvent::TxDenied, (uint32_t)now);
    }
    if (g_radio_tx_fail != g_tx_fail_seen) {
        g_tx_fail_seen = g_radio_tx_fail;
        g_indicators.play(IndicatorEvent::TxDenied, (uint32_t)now);
    }
    const uint32_t acks_rx = g_engine.stats().acks_rx;
    if (acks_rx != g_acks_rx_seen) {
        g_acks_rx_seen = acks_rx;
        g_indicators.play(IndicatorEvent::Delivery, (uint32_t)now);
    }
    serviceIndicators();

    // Trackers and battery nodes sleep between scheduler ticks; repeaters stay responsive.
#if OM_F17_ENABLED
    // F17: one watchdog feed per completed main-loop iteration. A hang anywhere above stops the
    // feed and the watchdog resets the MCU after kDiagWdtSeconds.
    hal::diagStage(hal::kDiagLoopSleep);
    hal::diagWdtFeed();
#endif
    if (g_board->default_role == board::DefaultRole::Tracker) {
        hal::sleepMs(20);
    } else {
        hal::sleepMs(4);
    }
}
