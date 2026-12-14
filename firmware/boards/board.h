// SPDX-License-Identifier: AGPL-3.0-or-later
// Board description consumed by the PlatformIO HAL and the engine bootstrap.
//
// Pin numbers are Arduino/RadioLib pin indices as used by the vendor Arduino core for each
// board (for the nRF52 boards these equal the raw nRF GPIO number, port*32+pin). Sources are
// cited per board and in /NOTICE; see docs/hardware/boards.md for the human-readable tables.
#ifndef OPENMESH_BOARD_H
#define OPENMESH_BOARD_H

#include <cstddef>
#include <cstdint>

#include "openmesh/om_messages.h"

namespace om {
namespace board {

// Which firmware role the board runs unless the companion app configures otherwise.
enum class DefaultRole : uint8_t { Tracker, Repeater, Gateway, Client };

// Hard PA caps for the reference radios (v0.5.0 regulatory contract): SX1262 boards 22 dBm,
// LR1110 (T1000-E) 15 dBm. These are absolute: neither region maxima nor the regulatory
// override may exceed them. Single source of truth for both the board factories and the host
// parity tests (firmware/test/test_protocol).
constexpr int8_t kMaxTxPowerSx1262Dbm = 22;
constexpr int8_t kMaxTxPowerLr1110Dbm = 15;

struct PaCap {
    const char* board_id;
    int8_t max_tx_power_dbm;
};

constexpr PaCap kPaCaps[] = {
    {"t1000e", kMaxTxPowerLr1110Dbm},
    {"rak4631_solar", kMaxTxPowerSx1262Dbm},
    {"seeed_solar", kMaxTxPowerSx1262Dbm},
    {"heltec_tracker", kMaxTxPowerSx1262Dbm},
};
constexpr size_t kPaCapCount = sizeof(kPaCaps) / sizeof(kPaCaps[0]);

inline const PaCap* paCapForBoard(const char* id) {
    if (id == nullptr) return nullptr;
    for (size_t i = 0; i < kPaCapCount; ++i) {
        const char* a = kPaCaps[i].board_id;
        const char* b = id;
        while (*a != '\0' && *a == *b) {
            ++a;
            ++b;
        }
        if (*a == '\0' && *b == '\0') return &kPaCaps[i];
    }
    return nullptr;
}

enum class GnssModule : uint8_t { None, Airoha, L76K, UC6580 };

struct RadioPins {
    int8_t cs = -1;
    int8_t irq = -1;      // DIO1 / IRQ
    int8_t reset = -1;
    int8_t busy = -1;     // DIO2 used as BUSY on Semtech modules
    int8_t rxen = -1;     // external RX switch enable (RADIOLIB_NC if unused)
    int8_t txen = -1;
    int8_t power_en = -1; // rail enable required before radio init
    int8_t sck = -1;
    int8_t miso = -1;
    int8_t mosi = -1;
    float tcxo_voltage = 0.0f;  // 0 = no TCXO controlled by DIO3
    bool dio2_as_rf_switch = false;
    bool lr1110 = false;  // true for LR1110-class radios (RadioLib LR1110 driver)
};

struct GpsPins {
    int8_t rx = -1;    // MCU RX (from GNSS TX)
    int8_t tx = -1;    // MCU TX (to GNSS RX)
    int8_t en = -1;
    int8_t reset = -1;
    int8_t standby = -1;
    int8_t pps = -1;
    uint32_t baud = 9600;
    GnssModule module = GnssModule::None;
};

struct PowerPins {
    int8_t battery_adc = -1;
    int8_t solar_adc = -1;
    int8_t adc_ctrl = -1;       // divider enable (active HIGH)
    int8_t charge_status = -1;
    int8_t usb_detect = -1;
    float adc_multiplier = 1.0f;
    const uint16_t* ocv_table = nullptr;
    uint8_t ocv_count = 0;
};

// Colour of a board LED. A single LED's colour is a hardware fact; boards with two drive channels
// (the T1000-E red/green indicator, the RAK4631 green/blue pair) choose which channel carries
// notifications. Green is never the intended notification colour: the red T1000-E channel and the
// blue RAK4631 channel are used instead, and truly single-colour boards carry meaning in temporal
// patterns (docs/design/indicators.md).
enum class LedColour : uint8_t { Unknown = 0, Green, Blue, Amber, White, Red };

struct UxPins {
    int8_t led = -1;              // primary LED (Arduino pin index)
    bool led_active_high = true;
    LedColour led_colour = LedColour::Unknown;
    int8_t led2 = -1;             // secondary LED when the board has one
    bool led2_active_high = true;
    LedColour led2_colour = LedColour::Unknown;
    // Which LED carries notification patterns: 1 = led, 2 = led2. The other LED is kept off, so a
    // green power LED is not mistaken for a notification.
    uint8_t notice_led = 1;
    int8_t buzzer = -1;           // buzzer drive/tone pin; -1 = no buzzer
    int8_t buzzer_enable = -1;    // optional buzzer enable rail, held HIGH while the buzzer is used
    bool buzzer_active_high = true;
    int8_t button = -1;
    bool has_screen = false;
    int8_t tft_cs = -1;
    int8_t tft_dc = -1;
    int8_t tft_reset = -1;
    int8_t tft_backlight = -1;
};

// Per-board UX/indicator capabilities. This is the single source of truth for the HAL, the host
// tests and the docs capability matrix (docs/hardware/boards.md): boards/<board>.cpp copies it at
// boot instead of repeating pin numbers. Sources for the pins are cited per board in /NOTICE and
// docs/hardware/boards.md §2.
struct BoardUx {
    const char* board_id;
    UxPins pins;
    // Charger status input; -1 = the board has no status pin. The T1000-E pin is CHARGE_DONE
    // (P1.04), so the indicator reports "charge complete", not "charging" (P1.03 CHARGE_STA is
    // unmodelled; its polarity is bench-unverified).
    int8_t charge_status;
};

constexpr UxPins t1000eUxPins() {
    UxPins u;
    // One physical indicator with two drive channels: green P0.24 (LED_GREEN) and red P0.03
    // (LED_RED; the stock Seeed firmware uses red for charger state). P0.24 is kept off so green is
    // never the notification colour; red carries the patterns. There is no blue channel and this is
    // not an RGB part. Sources: Seeed T1000-E Arduino core variant and LoRaWAN firmware config
    // (docs/hardware/boards.md §2.1 LED note).
    u.led = 24;  // P0.24, green: left off
    u.led_colour = LedColour::Green;
    u.led2 = 3;  // P0.03, red: notification LED
    u.led2_colour = LedColour::Red;
    u.notice_led = 2;
    // Vendor variant: P1.05 is the buzzer enable rail (held HIGH) and P0.25 is the PWM tone output.
    // The firmware drives the enable and the tone line as on/off chirps; audible output depends on
    // the buzzer part and is unverified on hardware (docs/design/indicators.md §7).
    u.buzzer = 25;         // P0.25
    u.buzzer_enable = 37;  // P1.05
    u.button = 6;          // P0.06
    return u;
}

constexpr UxPins rak4631SolarUxPins() {
    UxPins u;
    u.led = 35;  // P1.03, green: left off
    u.led_colour = LedColour::Green;
    u.led2 = 36;  // P1.04, blue: notification LED (green is not the notification colour)
    u.led2_colour = LedColour::Blue;
    u.notice_led = 2;
    u.buzzer = 21;  // P0.21, optional RAK18001 buzzer module
    u.button = 9;   // P0.09
    return u;
}

constexpr UxPins seeedSolarUxPins() {
    UxPins u;
    u.led = 12;  // Arduino D12 = P0.19 ("Breathing LED" in the vendor variant); colour undocumented
    u.led_colour = LedColour::Unknown;
    u.button = 13;  // D13
    return u;
}

constexpr UxPins heltecTrackerUxPins() {
    UxPins u;
    u.led = 18;  // GPIO18; colour not documented
    u.led_colour = LedColour::Unknown;
    u.button = 0;  // BOOT button
    u.has_screen = true;
    u.tft_cs = 38;
    u.tft_dc = 40;
    u.tft_reset = 39;
    u.tft_backlight = 21;
    return u;
}

constexpr BoardUx kBoardUx[] = {
    {"t1000e", t1000eUxPins(), 36},  // P1.04 CHARGE_DONE -> charge complete (not "charging")
    {"rak4631_solar", rak4631SolarUxPins(), -1},
    {"seeed_solar", seeedSolarUxPins(), -1},
    {"heltec_tracker", heltecTrackerUxPins(), -1},
};
constexpr size_t kBoardUxCount = sizeof(kBoardUx) / sizeof(kBoardUx[0]);

inline const BoardUx* boardUxForBoard(const char* id) {
    if (id == nullptr) return nullptr;
    for (size_t i = 0; i < kBoardUxCount; ++i) {
        const char* a = kBoardUx[i].board_id;
        const char* b = id;
        while (*a != '\0' && *a == *b) {
            ++a;
            ++b;
        }
        if (*a == '\0' && *b == '\0') return &kBoardUx[i];
    }
    return nullptr;
}

// Page-cache capacity ceiling per board class (v0.9, opt-in, default off). Derived from the
// documented flash size, not from flash-wear measurements: 1/64 of flash, capped at 64 KiB and
// rounded down to a whole 4 KiB step. This is a conservative policy ceiling; endurance and
// write amplification remain hardware QA (docs/design/pages-repeater-cache.md §4).
constexpr uint32_t pageCacheBytesForFlash(uint32_t flash_bytes) {
    uint32_t bytes = flash_bytes / 64u;
    if (bytes > 65536u) bytes = 65536u;
    return (bytes / 4096u) * 4096u;
}

struct Board {
    const char* id = "";
    const char* display_name = "";
    const char* mcu = "";
    const char* radio_chip = "";
    const char* default_region = "EU868";
    const char* default_profile = "MEDIUM_FAST";
    DefaultRole default_role = DefaultRole::Client;
    RadioPins radio{};
    GpsPins gps{};
    PowerPins power{};
    UxPins ux{};
    uint32_t flash_bytes = 0;
    bool has_wifi = false;
    bool has_ethernet = false;
    bool has_ble = true;
    bool has_usb = true;
    bool has_solar = false;
    // Hardware PA ceiling in dBm; the effective TX power is min(region legal max, this).
    int8_t max_tx_power_dbm = kMaxTxPowerSx1262Dbm;

    // Indicator capability helpers. Boards without the hardware return false and the indicator
    // state machine behaves as "no indicator" (firmware/lib/openmesh/om_indicators.h).
    bool hasNotificationLed() const {
        return ux.notice_led == 2 ? ux.led2 >= 0 : ux.led >= 0;
    }
    bool hasBuzzer() const { return ux.buzzer >= 0; }
    bool hasButton() const { return ux.button >= 0; }
    bool canSenseCharging() const { return power.charge_status >= 0; }
};

// Implemented by exactly one firmware/boards/<board>.cpp, selected with -DOM_BOARD_*.
const Board& get();

}  // namespace board
}  // namespace om

#endif  // OPENMESH_BOARD_H
