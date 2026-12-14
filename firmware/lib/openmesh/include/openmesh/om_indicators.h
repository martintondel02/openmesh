// SPDX-License-Identifier: AGPL-3.0-or-later
// Hardware status indicators: a small, non-blocking event -> light/sound pattern state machine.
//
// Portable C++17 with no Arduino includes and no dynamic allocation. The caller injects monotonic
// milliseconds into update(); the module never sleeps, delays or reads a clock itself. The board
// HAL (firmware/src/hal/) translates the abstract indicator outputs to LED/buzzer pins; the
// capability matrix and the documented pattern table live in docs/design/indicators.md.
//
// Green is never the intended notification colour: boards with a second drive channel use it for
// notifications (red on the T1000-E, blue on the RAK4631), and truly single-colour boards carry the
// meaning in temporal patterns.
#ifndef OPENMESH_OM_INDICATORS_H
#define OPENMESH_OM_INDICATORS_H

#include <cstddef>
#include <cstdint>

#include "openmesh/om_engine.h"

namespace om {

// One user-visible/hardware-visible occasion. Keep this list and the pattern table in
// om_indicators.cpp in sync (docs/design/indicators.md §3 is the normative table).
enum class IndicatorEvent : uint8_t {
    None = 0,
    Boot = 1,               // power-on/reset: light held on until another event
    Ready = 2,              // node configured, engine started, radio initialised
    LinkUp = 3,             // first frame received from the radio (one-shot cue; peer announces)
    CompanionConnected = 4, // companion app Hello over USB/BLE
    DirectMessage = 5,      // direct (unicast) message received
    ChannelMessage = 6,     // channel/group message received
    Delivery = 7,           // acknowledgement received / stored envelope replayed
    TxDenied = 8,           // TX refused: duty budget, critical battery, radio TX failure
    LowBattery = 9,         // battery policy entered low-power mode
    CriticalBattery = 10,   // battery policy entered critical mode
    ChargeComplete = 11,    // charger reports battery full on a board with a status input
    ButtonPress = 12,       // short button press feedback
    ButtonLongPress = 13,   // 3 s press that forces an announce
    Error = 14,             // radio/config/other error
    Count = 15,
};

constexpr size_t kIndicatorEventCount = static_cast<size_t>(IndicatorEvent::Count);

// Abstract outputs. The HAL maps these to the board's notification LED and buzzer; a board without
// the hardware simply never reports output.
struct IndicatorOutput {
    bool light = false;
    bool sound = false;
};

// What the board can actually drive. `charging_sense` is a board fact (a charger status input);
// the ChargeComplete event is ignored when it is false.
struct IndicatorCaps {
    bool light = false;
    bool sound = false;
    bool charging_sense = false;
};

// User configuration (companion keys ui.led / ui.sound / ui.quiet / ui.heartbeat).
struct IndicatorPolicy {
    bool led = true;        // ui.led: master light enable
    bool sound = false;     // ui.sound: buzzer chirps
    bool quiet = false;     // ui.quiet: silent mode, suppresses light and sound
    bool heartbeat = false; // ui.heartbeat: idle 10 ms flash every 10 s
};

// Maps an engine event to the indicator event that should be played. `app_message_on_channel`
// tells a channel message from a direct one (the engine event itself does not carry the address
// class). Returns None for events with no user-facing indication (GpsFix, RxFrame with no other
// meaning, unknown).
IndicatorEvent indicatorEventForEngineEvent(const EngineEvent& event, bool app_message_on_channel);

// Non-blocking pattern player. One instance per device; all time is injected by the caller.
class Indicators {
public:
    static constexpr size_t kQueueCapacity = 4;
    static constexpr uint32_t kHeartbeatPeriodMs = 10000;
    static constexpr uint32_t kHeartbeatOnMs = 10;
    // Queued patterns are separated by a short off gap so two patterns never visually merge.
    static constexpr uint32_t kInterPatternGapMs = 40;
    // Queued events older than this are dropped when their turn comes (except CriticalBattery), so
    // a burst of messages cannot be replayed long after the fact.
    static constexpr uint32_t kQueuedEventMaxAgeMs = 5000;

    // Caps are fixed for the lifetime of the object. now_ms seeds the heartbeat phase.
    void begin(const IndicatorCaps& caps, uint32_t now_ms);
    // Applies ui.* configuration. Turning quiet on silences everything immediately.
    void setPolicy(const IndicatorPolicy& policy);
    // Requests a pattern. May be ignored (quiet, no usable output, cooldown) or queued (a
    // higher-priority pattern is playing).
    void play(IndicatorEvent event, uint32_t now_ms);
    // Advances the state machine and returns the outputs to apply now. Call every loop.
    IndicatorOutput update(uint32_t now_ms);
    // Drops the active pattern and the queue (used on shutdown / quiet).
    void clear();

    bool busy() const { return active_ != IndicatorEvent::None; }
    IndicatorEvent activeEvent() const { return active_; }
    const IndicatorCaps& caps() const { return caps_; }
    const IndicatorPolicy& policy() const { return policy_; }

private:
    struct Queued {
        IndicatorEvent event = IndicatorEvent::None;
        uint32_t at_ms = 0;
    };

    void start(IndicatorEvent event, uint32_t now_ms);
    void finish(uint32_t now_ms);
    void enqueue(IndicatorEvent event, uint32_t now_ms);
    bool cooledDown(IndicatorEvent event, uint32_t now_ms) const;
    bool hasUsableOutput(IndicatorEvent event) const;
    IndicatorOutput renderActive(uint32_t now_ms);

    IndicatorCaps caps_{};
    IndicatorPolicy policy_{};
    IndicatorEvent active_ = IndicatorEvent::None;
    uint8_t step_ = 0;
    uint32_t step_start_ms_ = 0;
    bool started_ = false;
    bool played_[kIndicatorEventCount]{};
    uint32_t last_played_ms_[kIndicatorEventCount]{};
    Queued queue_[kQueueCapacity]{};
    uint8_t queue_head_ = 0;
    uint8_t queue_count_ = 0;
    uint32_t heartbeat_last_ms_ = 0;
    bool heartbeat_active_ = false;
    uint32_t gap_until_ms_ = 0;
};

}  // namespace om

#endif  // OPENMESH_OM_INDICATORS_H
