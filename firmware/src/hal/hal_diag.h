// SPDX-License-Identifier: AGPL-3.0-or-later
// F17 diagnostic support: watchdog + retained (.noinit) breadcrumb of the main-loop stage, BLE
// connect/disconnect markers and HardFault capture.
//
// Compiled in only when OM_F17_DIAG=1 (dedicated PIO envs f17_rak4631 / f17_t1000e). Default
// builds are unchanged: OM_F17_ENABLED is 0 there and every call site is compiled out.
//
// How to read it: after a reset (watchdog or HardFault) the retained record of the previous run is
// printed over USB CDC at boot as "[om] F17 breadcrumb ..." and, once a companion handshake
// happens, sent as the companion Event kind="breadcrumb" (so the bridge logs it as
// "serial radio event kind=breadcrumb detail=..."). The record is then reset and tracks the
// current run until the next reset.
#ifndef OPENMESH_HAL_DIAG_H
#define OPENMESH_HAL_DIAG_H

#include <cstdint>

#if defined(OM_F17_DIAG) && (OM_F17_DIAG) && \
    (defined(ARDUINO_ARCH_NRF52) || defined(NRF52_SERIES))
#define OM_F17_ENABLED 1
#else
#define OM_F17_ENABLED 0
#endif

namespace om {
namespace hal {

#if OM_F17_ENABLED

// Watchdog timeout in seconds. Must exceed the longest legitimate blocking operation of the main
// loop; see the F17 notes in the QA report for the list (radio TX wait <= ~2 s, bounded USB write
// <= 1 s per frame, flash store save, battery ADC; typical loop iteration is a few ms).
constexpr uint32_t kDiagWdtSeconds = 12;

// Stage IDs. The same numbering as the temporary USB diagnostics used during the 2026-12-16
// investigation (s=100..171) is kept where it overlaps, with explicit "enter"/"done" pairs so the
// last value tells whether the loop was *inside* a step or just after it.
enum DiagStage : uint32_t {
    kDiagStageNone = 0,
    kDiagLoopTop = 100,
    kDiagPollRadioEnter = 101,
    kDiagPollRadioDone = 102,
    kDiagPollHealthEnter = 103,
    kDiagPollHealthDone = 104,
    kDiagRadioEvent = 105,
    kDiagPollCompanionEnter = 106,
    kDiagPollCompanionDone = 107,
    kDiagBleServiceEnter = 108,
    kDiagBleServiceDone = 109,
    kDiagCompanionLinkDone = 110,
    kDiagRadioConfigDone = 111,
    kDiagEngineTickEnter = 112,
    kDiagEngineTickDone = 113,
    kDiagDrainEventsDone = 114,
    kDiagDrainOutboxEnter = 115,
    kDiagDrainOutboxDone = 116,
    kDiagLoopPostEngine = 117,
    kDiagBatteryEnter = 120,
    kDiagBatteryReadDone = 121,
    kDiagBatteryDone = 122,
    kDiagGpsEnter = 125,
    kDiagGpsDone = 126,
    kDiagButtonDone = 127,
    kDiagStoreSaveDone = 128,
    kDiagLoopSleep = 129,
    kDiagDrainOutboxPreTx = 140,
    kDiagDrainOutboxPostTx = 141,
    kDiagDrainOutboxPostStartRx = 142,
    kDiagTxHandlerEnter = 150,
    kDiagTxHandlerDone = 151,
    kDiagRadioTxEnter = 160,
    kDiagRadioTxExit = 161,
    kDiagRadioTxPostArm = 162,
    kDiagArmReceiverEnter = 170,
    kDiagArmReceiverDone = 171,
    kDiagSetupDone = 999,
};

// Retained across warm resets (watchdog / HardFault / software) in the .noinit section of the
// linker script; not zeroed by the startup code and not part of the loaded image.
struct DiagRetained {
    uint32_t magic;       // kDiagMagic when this record is valid
    uint32_t stage;       // last stage ID (may be a BLE/HardFault marker: see kDiagBleDisconnected)
    uint32_t loops;       // main-loop iterations in this run
    uint32_t last_ms;     // millis() when stage was last updated
    uint32_t ble_task;    // last BLE-task event: 0 none, 1 connected, 2 disconnected
    uint32_t ble_conn;    // CONNECTED events seen by the BLE task
    uint32_t ble_disc;    // DISCONNECTED events seen by the BLE task
    uint32_t loop_ble;    // last BLE state observed from the loop: 0 disconnected, 1 connected
    uint32_t loop_disc;   // loop-observed connected -> disconnected transitions
    uint32_t hf;          // 1 = HardFault handler ran in this run
    uint32_t hf_pc;       // stacked PC at the fault
    uint32_t hf_lr;       // stacked LR at the fault
    uint32_t hf_cfsr;     // SCB->CFSR at the fault
    uint32_t hf_hfsr;     // SCB->HFSR at the fault
    uint32_t hf_bfar;     // SCB->BFAR at the fault
    uint32_t hf_mmfar;    // SCB->MMFAR at the fault
    uint32_t boot;        // boot counter (incremented every boot, retained)
};

// Early in setup(), right after Serial.begin(): snapshots the previous run's breadcrumb, prints it
// as "[om] F17 breadcrumb ..." over USB CDC, and starts a fresh record for the current run.
void diagInit();
// End of setup(): starts the watchdog (kDiagWdtSeconds; runs even while the CPU sleeps).
void diagWdtStart();
// Main loop: reload the watchdog. Call once per loop iteration.
void diagWdtFeed();
// Main loop: increment the retained loop counter.
void diagLoopTick();
// Main loop / radio HAL: record the last stage (stage + millis).
void diagStage(uint32_t stage);
// BLE task (called from the Bluefruit event callback): connected/disconnected marker + counters.
void diagBleEvent(bool connected);
// Main loop (called from BleTransport::service): loop-observed BLE state + disconnect count.
void diagLoopBle(bool connected);
// Human-readable name for a stage ID (boot report / breadcrumb event).
const char* diagStageName(uint32_t stage);
// Short breadcrumb string describing the PREVIOUS run (and why the current boot happened), for the
// companion Event kind="breadcrumb" sent right after the boot event in the Hello handler.
const char* diagBreadcrumbEvent();
// Records a HardFault (stacked exception frame) and spins until the watchdog resets the MCU.
// Called from the global f17_hardfault_c trampoline that HardFault_Handler branches to.
void diagHardFault(uint32_t* frame);

#endif  // OM_F17_ENABLED

}  // namespace hal
}  // namespace om

#endif  // OPENMESH_HAL_DIAG_H
