// SPDX-License-Identifier: AGPL-3.0-or-later
// Radio failure escalation and companion-event pacing (F19): a small, non-blocking state machine.
//
// Portable C++17 with no Arduino includes and no dynamic allocation. The caller feeds every radio
// poll result and recovery outcome in with monotonic milliseconds and acts on the returned
// action; the module never touches the radio or a clock itself.
//
// Why it exists (hardware QA 2026-12-16/17): after a half-duplex collision the T1000-E's LR1110
// once stopped answering in both directions while the MCU stayed alive. Every receive() then
// returned an error, the main loop emitted one 42-byte `radio_error/receive` companion Event per
// iteration (~45-50/s, about 2 KB/s to the phone, which decodes Events silently), and the 5 s
// health poll's re-initialisation did not recover the chip; only a reset did. This module
// (1) recognises a dead receive path after a few consecutive errors within a short window instead
// of waiting for the health poll, (2) steps the recovery up: radio re-init, a deeper re-init,
// then a device reset that is rate-limited and only allowed once the radio has proven healthy
// since boot (no reset loops for a chip that is dead at boot), and (3) paces the companion Events
// so a long outage produces one `radio_error` and then at most one per 30 s, plus one
// `radio_recovered` when the receive path works again.
#ifndef OPENMESH_OM_RADIO_HEALTH_H
#define OPENMESH_OM_RADIO_HEALTH_H

#include <cstdint>

namespace om {

class RadioHealth {
public:
    // What the caller should do next; each requested action is returned once.
    enum class Action : uint8_t {
        None = 0,
        RecoverRadio,      // re-initialise the transceiver (driver begin, NRST toggle)
        DeepRecoverRadio,  // re-create the driver objects and the SPI bus, then re-initialise
        ResetDevice,       // reset the MCU; only after a healthy start, and rate-limited
    };
    // The companion Event the caller emits for the result just reported.
    enum class Report : uint8_t {
        Silent = 0,
        RadioError,      // `radio_error`: the receive path failed (paced while the fault lasts)
        RadioRecovered,  // `radio_recovered`: the receive path works again
    };

    // Consecutive receive errors that count as a dead receive path, within kRxErrorWindowMs.
    static constexpr uint32_t kRxErrorStreak = 5;
    static constexpr uint32_t kRxErrorWindowMs = 500;
    // Minimum spacing between two `radio_error` Events while a fault persists.
    static constexpr uint32_t kErrorReportIntervalMs = 30'000;
    // A recovery holds when no receive error follows within this time; otherwise it failed.
    static constexpr uint32_t kRecoverQuietMs = 2'000;
    // Failed recoveries (shallow, then deep, then deep) before a device reset is considered.
    static constexpr uint8_t kRecoveriesBeforeReset = 3;
    // A device reset is only considered after the radio has run healthy for this long since boot.
    static constexpr uint32_t kMinHealthyForResetMs = 60'000;
    // At most one device reset per this interval; otherwise the radio is left off and the
    // recovery is retried on kOffRetryMs instead.
    static constexpr uint32_t kResetIntervalMs = 600'000;
    static constexpr uint32_t kOffRetryMs = 60'000;

    RadioHealth() = default;

    // Feed one radio poll result: `ok` is true for a frame length >= 0 (a frame, or no frame).
    // Returns the Event to emit. Wrap-safe in 32-bit millis().
    Report noteReceive(bool ok, uint32_t now_ms) {
        if (ok) return noteOk(now_ms);
        return noteError(now_ms);
    }

    // The caller finished the recovery action it was given by action().
    void noteRecoverFinished(bool ok, uint32_t now_ms) {
        in_recovery_ = false;
        if (ok) {
            state_ = State::Recovering;
            recover_ok_ms_ = now_ms;
            proving_ = true;
            return;
        }
        if (failed_recoveries_ < kRecoveriesBeforeReset) ++failed_recoveries_;
        streak_ = 0;
        requestRecovery(now_ms);
    }

    // The action to run now; a requested action is returned once and its outcome must be
    // reported with noteRecoverFinished() (a ResetDevice ends the run).
    Action action(uint32_t now_ms) {
        if (in_recovery_) return Action::None;
        if (pending_ != Action::None) {
            const Action action = pending_;
            pending_ = Action::None;
            if (action == Action::ResetDevice) {
                reset_done_ = true;
                last_reset_ms_ = now_ms;
                last_recover_try_ms_ = now_ms;
                state_ = State::Off;  // if the reset somehow does not happen: radio off
                return action;
            }
            in_recovery_ = true;
            return action;
        }
        if (state_ == State::Off && within(last_recover_try_ms_, now_ms, kOffRetryMs) == false) {
            last_recover_try_ms_ = now_ms;
            in_recovery_ = true;
            return Action::RecoverRadio;
        }
        return Action::None;
    }

    // True while the receive path is considered down (failing, recovering or off).
    bool down() const { return state_ != State::Ok; }
    // True once the escalation limit is reached: the radio is left off and retried periodically.
    bool off() const { return state_ == State::Off; }
    uint8_t failedRecoveries() const { return failed_recoveries_; }
    uint32_t consecutiveErrors() const { return streak_; }

private:
    enum class State : uint8_t { Ok, Failing, Recovering, Off };

    static bool within(uint32_t start_ms, uint32_t now_ms, uint32_t window_ms) {
        return static_cast<int32_t>(now_ms - start_ms) < static_cast<int32_t>(window_ms);
    }

    Report noteOk(uint32_t now_ms) {
        streak_ = 0;
        if (state_ == State::Ok) {
            if (healthy_since_ms_ == 0) healthy_since_ms_ = now_ms;  // healthy since boot
            return Report::Silent;
        }
        if (state_ == State::Recovering && proving_ && within(recover_ok_ms_, now_ms, kRecoverQuietMs)) {
            // Back on the air, but right after its recovery: let it prove itself first.
            return Report::Silent;
        }
        const bool recovered = state_ == State::Recovering || state_ == State::Off;
        failed_recoveries_ = 0;
        proving_ = false;
        fault_reported_ = false;
        state_ = State::Ok;
        healthy_since_ms_ = now_ms;
        return recovered ? Report::RadioRecovered : Report::Silent;
    }

    Report noteError(uint32_t now_ms) {
        if (streak_ == 0 || !within(streak_start_ms_, now_ms, kRxErrorWindowMs)) {
            streak_start_ms_ = now_ms;
            streak_ = 1;
        } else if (streak_ < kRxErrorStreak) {
            ++streak_;
        }
        if (state_ == State::Recovering && proving_) {
            if (within(recover_ok_ms_, now_ms, kRecoverQuietMs)) {
                // It failed again right after the recovery: that recovery did not hold.
                proving_ = false;
                if (failed_recoveries_ < kRecoveriesBeforeReset) ++failed_recoveries_;
                streak_ = 0;
                requestRecovery(now_ms);
            }
            // Else the recovery held for the quiet window: the errors are a new fault, judged
            // from here (the next successful poll reports the radio recovered).
            else {
                proving_ = false;
                state_ = State::Failing;
            }
        } else {
            const bool live = state_ == State::Ok || state_ == State::Failing;
            if (live && streak_ >= kRxErrorStreak && within(streak_start_ms_, now_ms, kRxErrorWindowMs)) {
                streak_ = 0;
                requestRecovery(now_ms);
            } else if (state_ == State::Ok) {
                state_ = State::Failing;  // a few errors: reported once, no recovery yet
            }
        }
        if (!fault_reported_) {
            fault_reported_ = true;
            last_report_ms_ = now_ms;
            return Report::RadioError;
        }
        if (within(last_report_ms_, now_ms, kErrorReportIntervalMs)) return Report::Silent;
        last_report_ms_ = now_ms;
        return Report::RadioError;
    }

    // Choose the next step after a failed recovery or a dead receive path.
    void requestRecovery(uint32_t now_ms) {
        if (failed_recoveries_ >= kRecoveriesBeforeReset) {
            const bool proven = healthy_since_ms_ != 0 &&
                                !within(healthy_since_ms_, now_ms, kMinHealthyForResetMs);
            if (proven && (!reset_done_ || !within(last_reset_ms_, now_ms, kResetIntervalMs))) {
                pending_ = Action::ResetDevice;
                return;
            }
            state_ = State::Off;
            last_recover_try_ms_ = now_ms;  // first periodic retry kOffRetryMs from now
            return;
        }
        pending_ = failed_recoveries_ == 0 ? Action::RecoverRadio : Action::DeepRecoverRadio;
        if (state_ != State::Off) state_ = State::Recovering;
    }

    State state_ = State::Ok;
    Action pending_ = Action::None;
    bool in_recovery_ = false;
    bool proving_ = false;  // a recovery succeeded and is proving itself
    bool fault_reported_ = false;  // the current fault's first `radio_error` was emitted
    uint8_t streak_ = 0;
    uint8_t failed_recoveries_ = 0;
    uint32_t streak_start_ms_ = 0;
    uint32_t last_report_ms_ = 0;
    uint32_t recover_ok_ms_ = 0;      // when the last successful recovery finished
    uint32_t healthy_since_ms_ = 0;  // start of the current/last healthy period (0 = never)
    uint32_t last_recover_try_ms_ = 0;
    uint32_t last_reset_ms_ = 0;
    bool reset_done_ = false;
};

}  // namespace om

#endif  // OPENMESH_OM_RADIO_HEALTH_H
