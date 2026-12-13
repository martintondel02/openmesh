// SPDX-License-Identifier: AGPL-3.0-or-later
//
// Arduino pin definitions for the Heltec Wireless Tracker V1.1 (ESP32-S3).
//
// Arduino-ESP32 2.0.x — the core installed by the `espressif32` 6.x PlatformIO platform — does not
// ship a `heltec_wireless_tracker` variant, although the core expects every board variant to
// provide `pins_arduino.h` (Arduino.h, esp32-hal-gpio.h, HardwareSerial.cpp, ...). The four
// hardware environments need a clean `pio run`, so this variant lives in-tree and is added to the
// include path from platformio.ini (`-Ivariants/heltec_wireless_tracker`). It contains only pin
// numbers, which are hardware facts; the authoritative OpenMesh pin map is
// firmware/boards/heltec_tracker.cpp and the citations are in firmware/NOTICE and
// docs/hardware/boards.md §2.4.
//
// The board's own code does not use the Arduino pin aliases (it drives GPIO numbers), but the
// core and its libraries include this header, so the standard aliases below must be consistent
// with the schematic.

#ifndef Pins_Arduino_h
#define Pins_Arduino_h

#include <stdint.h>

// USB IDs reported by the Arduino core (matched by boards/pio/heltec_wireless_tracker.json);
// the product image uses the ESP32-S3 USB-Serial/JTAG CDC, not TinyUSB descriptors.
#define USB_VID 0x303a
#define USB_PID 0x1001

// Status LED: GPIO18, active high (docs/hardware/boards.md §2.4).
static const uint8_t LED_BUILTIN = 18;
#define BUILTIN_LED LED_BUILTIN  // backward compatibility
#define LED_BUILTIN LED_BUILTIN  // allow #ifdef LED_BUILTIN

// ESP32-S3 UART0 default pins (boot console).
static const uint8_t TX = 43;
static const uint8_t RX = 44;

// SPI bus shared by the radio: SX1262 SCK=9, MISO=11, MOSI=10, NSS=8.
static const uint8_t SS = 8;
static const uint8_t MOSI = 10;
static const uint8_t MISO = 11;
static const uint8_t SCK = 9;

// Power rail for the GNSS module, its LNA and the TFT (active high): GPIO3.
static const uint8_t Vext = 3;

// User button (BOOT): GPIO0.
static const uint8_t BUTTON = 0;

#endif /* Pins_Arduino_h */
