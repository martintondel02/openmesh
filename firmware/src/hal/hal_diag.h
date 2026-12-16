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
//
// F17 v2 retention (2026-12-16, after the v1 record was lost on every boot):
//  - The record lives in a fixed .noinit slot at 0x2003F000, below the stack guard and away from
//    the bottom-of-RAM / heap boundary (the v1 slot at __bss_end__ was overwritten within the same
//    boot). It carries magic + canary; the heap is shrunk so the slot is outside it.
//  - A redundant 32-bit marker in POWER->GPREGRET2 (retained across watchdog/soft/pin resets,
//    cleared only on power-on; the UF2 bootloader uses GPREGRET, not GPREGRET2) is rewritten on
//    every diagStage()/diagHardFault()/diagWdtStart(): magic(4) | stage(12) | boot(8) | hf |
//    armed | loop-ble(2) | reserved(4). If the .noinit record is lost, the stage/hf still come
//    from this marker.
//  - RESETREAS is read for information only (the UF2 bootloader clears it before the app runs, so
//    it is always 0x0); "unclean" is inferred from the retained record/marker instead: unclean=1
//    means a previous F17 run was active when this reset happened (WDT, HardFault, pin or soft;
//    they cannot be distinguished without RESETREAS).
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
    kDiagDrainEventsEnter = 118,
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
    kDiagCompUsbRead = 172,
    kDiagCompBleRead = 173,
    kDiagHandleEnter = 174,
    kDiagRadioRxEnter = 177,
    kDiagRadioRxDone = 178,
    // Companion handshake / first-loop path (v2): pinpoint a hang around Hello, the USB CDC
    // replies, the first app Tx and the BLE TX drain.
    kDiagHelloEnter = 180,
    kDiagHelloAckSent = 181,
    kDiagHelloBootSent = 182,
    kDiagHelloCrumbSent = 183,
    kDiagHelloDone = 184,
    kDiagSendEnter = 185,
    kDiagSendUsb = 186,
    kDiagSendBle = 187,
    kDiagSendDone = 188,
    kDiagUsbTxEnter = 189,
    kDiagUsbTxDone = 190,
    kDiagBleBeginEnter = 191,
    kDiagBleBeginDone = 192,
    kDiagBleSvcConn = 193,
    kDiagBleSvcMtu = 194,
    kDiagBleSvcNotify = 195,
    kDiagBleSvcNext = 196,
    kDiagBleSvcEnter = 197,
    kDiagBleSvcState = 198,
    kDiagSetupDone = 999,
};

// Retained across warm resets (watchdog / HardFault / software) in the .noinit section of the
// linker script; not zeroed by the startup code and not part of the loaded image.
struct DiagRetained {
    uint32_t magic;       // kDiagMagic when this record is valid
    uint32_t canary;      // kDiagCanary; detects a partially overwritten record / stack overrun
    uint32_t stage;       // last stage ID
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
    // F17 v2c: fault context captured by the HardFault handler (all zero when no fault was
    // recorded). exc_return decides thread vs handler mode (0xFFFFFFF1 handler/MSP,
    // 0xFFFFFFF9 thread/MSP, 0xFFFFFFFD thread/PSP = a FreeRTOS task); frame_sp is the address of
    // the stacked exception frame (PSP for a task, MSP for an ISR), psp/msp are read inside the
    // handler, xpsr is the stacked xPSR (IPSR = exception number of the faulting context: 0 for a
    // task, an IRQ number for an ISR), task is the name of pxCurrentTCB at the fault ("" if none).
    uint32_t hf_exc_return;
    uint32_t hf_frame_sp;
    uint32_t hf_psp;
    uint32_t hf_msp;
    uint32_t hf_xpsr;
    uint32_t hf_tcb;
    char hf_task[8];
    // F17 v2c: per-task stack high-water mark (in WORDS, 0xFFFF = task not found) captured inside
    // the HardFault handler via uxTaskGetSystemState, in this order: loop, usbd, BLE, SOC,
    // Callbac(k), IDLE, Tmr Svc. Free bytes = value * 4.
    uint16_t hf_stack_free[7];
};

// GPREGRET2 marker layout written by diagStage()/diagWdtStart()/diagHardFault():
//   [31:28] magic 0xF   [27:16] stage (12 bits)   [15:8] boot counter (8 bits)
//   [7] hf   [6] wdt armed   [5:4] loop-observed BLE state (0 none, 1 disconnected, 2 connected)
//   [3:0] reserved 0
// Read by diagInit() before it writes the fresh marker; reported in the boot line and merged into
// the companion breadcrumb event when the .noinit record is lost.

// Early in setup(), right after Serial.begin(): snapshots the previous run's breadcrumb (the
// .noinit record and the GPREGRET2 marker), prints it as "[om] F17 breadcrumb ..." over USB CDC
// (the one line a soft-reset test with a serial reader captures), and starts a fresh record +
// marker for the current run. The record/marker are read BEFORE anything else can clobber them.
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
// Short breadcrumb string describing the PREVIOUS run, for the companion Event
// kind="breadcrumb" sent right after the boot event in the Hello handler:
//   st=<stage>(<name>) hf=<0|1> ble=<ble-task marker> c=<conn> d=<disc> b=<boot> rec=<0|1> g2=<0|1>
// hf/stage come from the .noinit record when it survived (rec=1), else from the GPREGRET2 marker;
// ble/c/d are only meaningful with rec=1 (0 otherwise); hf is record-only (hf=0 with rec=0 means
// unknown); b is the current boot counter (8-bit); rec=1 means the .noinit record survived;
// g2=1 means the GPREGRET2 marker read at boot was valid (survived the reset). "unclean" is
// rec|g2 and is printed in the USB boot line only (the 64-byte event detail has no room for it).
const char* diagBreadcrumbEvent();
// True when the previous run hit the HardFault handler: from the .noinit record only (hf is
// record-only since v2b; the GPREGRET2 marker cannot be written from the HardFault handler).
bool diagPrevHardfault();
// Re-prints the boot report near the end of setup() (after the SoftDevice/BLE bring-up, so the
// USB CDC is enumerated and a serial reader that opened the port after the reset is attached),
// including the per-task stack table. The line starts "[om] F17 bootreport"; the first report in
// diagInit ("[om] F17 breadcrumb") can be missed when the reader's tty node appears slightly
// after setup started.
void diagBootReport();
// Short "hardfault" event detail for the previous run:
//   pc=0x… lr=0x… cfsr=0x… hfsr=0x…            (record survived; decode pc with addr2line)
//   pc=? (record lost, hf from marker)          (never hf=1 since v2b; kept for completeness)
const char* diagHardfaultEvent();
// Fault-context events (follow kind="hardfault" when the record survived with hf=1):
//   kind="hfctx":  exc=0x… sp=0x… psp=0x… msp=0x…
//   kind="hftask": xpsr=0x… task=<name> tcb=0x…
const char* diagHardfaultCtxEvent();
const char* diagHardfaultTaskEvent();
// Free stack of every task in bytes (usStackHighWaterMark * 4, measured by the loop task via
// uxTaskGetSystemState): part 0 = loop/usbd/BLE/SOC, part 1 = Callback/IDLE/Tmr Svc. Sent as
// companion Events kind="stacks"/"stacks2" at every handshake so the per-task stack headroom is
// visible in the bridge log.
const char* diagStacksEvent(uint32_t part);
// The same table from the HardFault record (the wedged run's task stacks at the fault):
// part 0 = loop/usbd/BLE/SOC, part 1 = Callback/IDLE/Tmr Svc. Sent as kind="hfstacks"/"hfstacks2"
// right after kind="hftask" when the record survived with hf=1.
const char* diagHfStacksEvent(uint32_t part);
// Records a HardFault (stacked exception frame + EXC_RETURN) and spins until the watchdog resets
// the MCU. Called from the global f17_hardfault_c trampoline that HardFault_Handler branches to.
void diagHardFault(uint32_t* frame, uint32_t exc_return);

#endif  // OM_F17_ENABLED

}  // namespace hal
}  // namespace om

#endif  // OPENMESH_HAL_DIAG_H
