// SPDX-License-Identifier: AGPL-3.0-or-later
// Non-blocking indicator pattern state machine (docs/design/indicators.md is the normative table).
//
// Timing is injected: the caller passes monotonic milliseconds to play()/update(). Nothing here
// blocks, sleeps, allocates or reads a clock. A board with a light and no buzzer (or neither)
// simply gets fewer/no outputs, so the same code runs on every target and on the host.
#include "openmesh/om_indicators.h"

#include <cstring>

namespace om {

namespace {

// One on/off step. on_ms == 0 means "hold this step until another event" (used for Boot only).
// Sound, when enabled, chirps for the step's on duration.
struct Step {
    uint16_t on_ms;
    uint16_t off_ms;
    bool light;
    bool sound;
};

struct Pattern {
    const Step* steps;
    uint8_t count;
    uint8_t priority;      // higher preempts the pattern currently playing
    uint16_t cooldown_ms;  // suppresses repeats of the same event
};

// --- Pattern table (docs/design/indicators.md §3) -------------------------------------------
constexpr Step kBootSteps[] = {{0, 0, true, false}};
constexpr Step kReadySteps[] = {{80, 120, true, true}, {80, 0, true, false}};
constexpr Step kLinkUpSteps[] = {{40, 0, true, false}};
constexpr Step kCompanionSteps[] = {{120, 120, true, false}, {120, 0, true, false}};
constexpr Step kDirectSteps[] = {{60, 100, true, true}, {60, 100, true, true},
                                 {60, 0, true, false}};
constexpr Step kChannelSteps[] = {{60, 100, true, true}, {60, 0, true, false}};
constexpr Step kDeliverySteps[] = {{200, 0, true, true}};
constexpr Step kTxDeniedSteps[] = {{40, 80, true, true}, {40, 80, true, true},
                                   {40, 80, true, true}, {40, 0, true, false}};
constexpr Step kLowBatterySteps[] = {{200, 200, true, true}, {200, 200, true, false},
                                     {200, 0, true, false}};
constexpr Step kCriticalBatterySteps[] = {{80, 120, true, true}, {80, 120, true, true},
                                           {80, 120, true, false}, {80, 120, true, false},
                                           {80, 0, true, false}};
constexpr Step kChargeCompleteSteps[] = {{60, 120, true, true}, {60, 240, true, false},
                                   {60, 0, true, false}};
constexpr Step kButtonPressSteps[] = {{30, 0, true, false}};
constexpr Step kButtonLongPressSteps[] = {{80, 100, true, true}, {80, 0, true, false}};
constexpr Step kErrorSteps[] = {{200, 200, true, true}, {200, 200, true, false},
                                {200, 200, true, false}, {200, 0, true, false}};

// Indexed by IndicatorEvent. Keep in the enum order declared in om_indicators.h.
constexpr Pattern kPatterns[kIndicatorEventCount] = {
    {nullptr, 0, 0, 0},                             // None
    {kBootSteps, 1, 0, 0},                         // Boot
    {kReadySteps, 2, 4, 1000},                     // Ready
    {kLinkUpSteps, 1, 1, 30000},                   // LinkUp
    {kCompanionSteps, 2, 3, 1000},                 // CompanionConnected
    {kDirectSteps, 3, 6, 800},                     // DirectMessage
    {kChannelSteps, 2, 5, 800},                    // ChannelMessage
    {kDeliverySteps, 1, 6, 1000},                  // Delivery
    {kTxDeniedSteps, 4, 8, 2000},                  // TxDenied
    {kLowBatterySteps, 3, 7, 30000},               // LowBattery
    {kCriticalBatterySteps, 5, 9, 30000},          // CriticalBattery
    {kChargeCompleteSteps, 3, 3, 60000},                 // ChargeComplete
    {kButtonPressSteps, 1, 2, 100},                // ButtonPress
    {kButtonLongPressSteps, 2, 5, 1000},           // ButtonLongPress
    {kErrorSteps, 4, 8, 5000},                     // Error
};
static_assert(sizeof(kPatterns) / sizeof(kPatterns[0]) == kIndicatorEventCount,
              "indicator pattern table must cover every IndicatorEvent");

inline const Pattern& patternFor(IndicatorEvent event) {
    return kPatterns[static_cast<size_t>(event)];
}

inline bool validEvent(IndicatorEvent event) {
    return event > IndicatorEvent::None && event < IndicatorEvent::Count;
}

}  // namespace

IndicatorEvent indicatorEventForEngineEvent(const EngineEvent& event, bool app_message_on_channel) {
    switch (event.type) {
        case EventType::LowBattery:
            return std::strcmp(event.detail, "critical") == 0 ? IndicatorEvent::CriticalBattery
                                                              : IndicatorEvent::LowBattery;
        case EventType::StoreDelivered:
            return IndicatorEvent::Delivery;
        case EventType::AppMessage:
            return app_message_on_channel ? IndicatorEvent::ChannelMessage
                                          : IndicatorEvent::DirectMessage;
        case EventType::Announce:
        case EventType::RxFrame:
            return IndicatorEvent::LinkUp;
        case EventType::Error:
            return IndicatorEvent::Error;
        case EventType::GpsFix:
            return IndicatorEvent::None;
    }
    return IndicatorEvent::None;
}

void Indicators::begin(const IndicatorCaps& caps, uint32_t now_ms) {
    caps_ = caps;
    policy_ = IndicatorPolicy{};
    active_ = IndicatorEvent::None;
    step_ = 0;
    step_start_ms_ = now_ms;
    started_ = true;
    std::memset(played_, 0, sizeof(played_));
    std::memset(last_played_ms_, 0, sizeof(last_played_ms_));
    queue_head_ = 0;
    queue_count_ = 0;
    heartbeat_last_ms_ = now_ms;
    heartbeat_active_ = false;
    gap_until_ms_ = 0;
}

void Indicators::setPolicy(const IndicatorPolicy& policy) {
    const bool was_quiet = policy_.quiet;
    policy_ = policy;
    if (policy_.quiet && !was_quiet) clear();
}

void Indicators::clear() {
    active_ = IndicatorEvent::None;
    step_ = 0;
    queue_head_ = 0;
    queue_count_ = 0;
    heartbeat_active_ = false;
    gap_until_ms_ = 0;
}

bool Indicators::cooledDown(IndicatorEvent event, uint32_t now_ms) const {
    const size_t index = static_cast<size_t>(event);
    if (!played_[index]) return true;
    const uint32_t cooldown = patternFor(event).cooldown_ms;
    return cooldown == 0 || (uint32_t)(now_ms - last_played_ms_[index]) >= cooldown;
}

bool Indicators::hasUsableOutput(IndicatorEvent event) const {
    if (!validEvent(event)) return false;
    const Pattern& pattern = patternFor(event);
    for (uint8_t i = 0; i < pattern.count; ++i) {
        const Step& step = pattern.steps[i];
        if ((step.light && caps_.light && policy_.led) ||
            (step.sound && caps_.sound && policy_.sound)) {
            return true;
        }
    }
    return false;
}

void Indicators::enqueue(IndicatorEvent event, uint32_t now_ms) {
    for (uint8_t i = 0; i < queue_count_; ++i) {
        if (queue_[(queue_head_ + i) % kQueueCapacity].event == event) return;  // already pending
    }
    if (queue_count_ >= kQueueCapacity) return;  // newest request dropped, state stays bounded
    queue_[(queue_head_ + queue_count_) % kQueueCapacity] = Queued{event, now_ms};
    ++queue_count_;
}

void Indicators::start(IndicatorEvent event, uint32_t now_ms) {
    active_ = event;
    step_ = 0;
    step_start_ms_ = now_ms;
    gap_until_ms_ = 0;
    const size_t index = static_cast<size_t>(event);
    played_[index] = true;
    last_played_ms_[index] = now_ms;
}

void Indicators::finish(uint32_t now_ms) {
    for (uint8_t guard = 0; guard < kQueueCapacity; ++guard) {
        if (queue_count_ == 0) break;
        const Queued queued = queue_[queue_head_];
        queue_head_ = (uint8_t)((queue_head_ + 1) % kQueueCapacity);
        --queue_count_;
        if (queued.event != IndicatorEvent::CriticalBattery &&
            (uint32_t)(now_ms - queued.at_ms) > kQueuedEventMaxAgeMs) {
            continue;  // stale: a burst of traffic must not replay minutes later
        }
        if (!cooledDown(queued.event, now_ms)) continue;
        if (!hasUsableOutput(queued.event)) continue;
        if (queued.event == IndicatorEvent::ChargeComplete && !caps_.charging_sense) continue;
        // Separate the queued pattern from the one that just ended so the two do not merge into
        // one long pulse.
        start(queued.event, now_ms + kInterPatternGapMs);
        gap_until_ms_ = now_ms + kInterPatternGapMs;
        return;
    }
    active_ = IndicatorEvent::None;
    step_ = 0;
    heartbeat_last_ms_ = now_ms;
    heartbeat_active_ = false;
}

void Indicators::play(IndicatorEvent event, uint32_t now_ms) {
    if (!started_ || !validEvent(event)) return;
    if (!caps_.light && !caps_.sound) return;
    if (policy_.quiet) return;
    if (event == IndicatorEvent::ChargeComplete && !caps_.charging_sense) return;
    if (!hasUsableOutput(event)) return;
    if (!cooledDown(event, now_ms)) return;

    if (active_ != IndicatorEvent::None &&
        patternFor(event).priority <= patternFor(active_).priority) {
        enqueue(event, now_ms);
        return;
    }
    start(event, now_ms);
}

IndicatorOutput Indicators::renderActive(uint32_t now_ms) {
    IndicatorOutput out;
    // Bounded loop: at most the current pattern plus the queued patterns when several finish in
    // the same update (a loop stall longer than a whole pattern).
    for (uint16_t guard = 0; guard < 64; ++guard) {
        if (active_ == IndicatorEvent::None) return out;
        if (gap_until_ms_ != 0) return out;  // next queued pattern starts after the off gap
        const Pattern& pattern = patternFor(active_);
        if (step_ >= pattern.count) {
            finish(now_ms);
            continue;
        }
        const Step& step = pattern.steps[step_];
        if (step.on_ms == 0) {
            // Hold until another event preempts the pattern (Boot).
            out.light = step.light && caps_.light && policy_.led;
            out.sound = step.sound && caps_.sound && policy_.sound;
            return out;
        }
        const uint32_t elapsed = (uint32_t)(now_ms - step_start_ms_);
        if (elapsed < step.on_ms) {
            out.light = step.light && caps_.light && policy_.led;
            out.sound = step.sound && caps_.sound && policy_.sound;
            return out;
        }
        const uint32_t total = (uint32_t)step.on_ms + (uint32_t)step.off_ms;
        if (elapsed < total) return out;  // gap between pulses: both outputs off
        if (step_ + 1 < pattern.count) {
            ++step_;
            step_start_ms_ += total;
            continue;
        }
        finish(now_ms);
    }
    return out;
}

IndicatorOutput Indicators::update(uint32_t now_ms) {
    IndicatorOutput out;
    if (!started_ || (!caps_.light && !caps_.sound)) return out;
    if (policy_.quiet) {
        if (active_ != IndicatorEvent::None || queue_count_ > 0) clear();
        return out;
    }
    if (gap_until_ms_ != 0) {
        if ((int32_t)(now_ms - gap_until_ms_) < 0) return out;  // inter-pattern off gap
        gap_until_ms_ = 0;
    }
    if (active_ != IndicatorEvent::None) return renderActive(now_ms);

    // Idle heartbeat: one short flash every kHeartbeatPeriodMs. Off by default on solar boards
    // (ui.heartbeat default), and never while a pattern is playing.
    if (!policy_.heartbeat || !caps_.light || !policy_.led) return out;
    if (heartbeat_active_) {
        if ((uint32_t)(now_ms - heartbeat_last_ms_) < kHeartbeatOnMs) {
            out.light = true;
            return out;
        }
        heartbeat_active_ = false;
        return out;
    }
    if ((uint32_t)(now_ms - heartbeat_last_ms_) >= kHeartbeatPeriodMs) {
        heartbeat_last_ms_ = now_ms;
        heartbeat_active_ = true;
        out.light = true;
    }
    return out;
}

}  // namespace om
