// SPDX-License-Identifier: AGPL-3.0-or-later
// Board HAL façade: radio, flash storage, companion transports, time, RNG and sleep.
// The protocol core in lib/openmesh is Arduino-free; everything Arduino/RadioLib specific
// lives behind this header.
#ifndef OPENMESH_HAL_H
#define OPENMESH_HAL_H

#include <cstddef>
#include <cstdint>

#include "board.h"
#include "openmesh/om_engine.h"
#include "openmesh/om_indicators.h"
#include "openmesh/om_region.h"

namespace om {
namespace hal {

// Monotonic milliseconds since boot.
uint64_t nowMs();
// Fills `out` from the hardware CSPRNG (nRF52 NRF_RNG/SoftDevice, ESP32 esp_fill_random).
// Returns false when the source could not produce bytes. There is no weaker production fallback;
// the engine and identity code fail closed on a false return.
bool randomBytes(void* ctx, uint8_t* out, size_t len);
// Busy/light sleep for `ms`; deep-sleep friendly on both MCUs.
void sleepMs(uint32_t ms);

// Configures the status LEDs, buzzer and button from the board definition.
void initUx(const board::Board& board);
// Applies the abstract light/sound output produced by om::Indicators to the board's notification
// LED and buzzer. This is the only code that writes the LED/buzzer pins: the indicator state
// machine in lib/openmesh owns the patterns, the HAL only owns the pins. A board without the
// hardware ignores the output.
void setIndicator(const om::IndicatorOutput& output);
bool buttonPressed();

// GNSS UART + power control. Returns bytes read into `buf` (0 when none).
bool gpsBegin(const board::Board& board);
int gpsRead(uint8_t* buf, size_t cap);
void gpsSetEnabled(bool enabled);

// Battery / solar / charger measurement using the board divider table.
om::BatteryReading readBattery(const board::Board& board);

// Wall clock (Unix ms) when the platform knows it (GPS time once fixed, else 0).
uint64_t wallTimeMs();

// Enables the nRF52 SoftDevice without starting BLE (BLE-compiled-out product images still need
// it: Adafruit's InternalFS flash writes use sd_flash_* SVCs, valid only with the SoftDevice on).
// Returns true when the SoftDevice is running. No-op false on the other platforms.
bool beginSoftDevice();
// Internal: records whether the SoftDevice is enabled so randomBytes() uses the SD RNG API
// instead of touching the SoftDevice-owned RNG peripheral.
void setSoftDeviceEnabled(bool enabled);
// True when the SoftDevice is currently enabled (BLE-on builds or the BLE-closed + SD-on images).
bool softDeviceEnabled();
// Platform reset. On nRF52 with the SoftDevice enabled this uses sd_nvic_SystemReset(); a plain
// NVIC_SystemReset() from application code is not the supported path and was observed to leave the
// next boot unresponsive.
void systemReset();

}  // namespace hal
}  // namespace om

#endif  // OPENMESH_HAL_H
