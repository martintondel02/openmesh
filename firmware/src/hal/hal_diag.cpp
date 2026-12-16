// SPDX-License-Identifier: AGPL-3.0-or-later
// F17 diagnostic implementation for nRF52: watchdog + retained breadcrumb, BLE connect/disconnect
// markers (BLE task) and HardFault capture. See hal_diag.h. Compiled in only when OM_F17_DIAG=1
// (PIO envs f17_rak4631 / f17_t1000e); default builds are unchanged.
//
// F17 v2 (2026-12-16): the v1 .noinit record at the bottom of RAM (__bss_end__) was overwritten
// within the same boot, and RESETREAS is cleared by the UF2 bootloader. v2 therefore (a) moves the
// record to a fixed slot at 0x2003F000, below the stack guard and outside the heap (see the F17
// linker scripts), with magic + canary, (b) mirrors the current stage/hf/boot/armed/ble state into
// POWER->GPREGRET2 on every diagStage()/diagWdtStart()/diagHardFault() so the previous run's stage
// and HardFault flag survive even if the .noinit record is lost, and (c) infers "unclean" from
// those retained values instead of RESETREAS.
#include "hal_diag.h"

#if OM_F17_ENABLED

#include <Arduino.h>
#include <FreeRTOS.h>
#include <nrf.h>
#include <nrf_soc.h>
#include <task.h>

#include <cstdio>
#include <cstring>

extern "C" {
// FreeRTOS current TCB (tasks.c). Read directly in the HardFault handler: no locks, no critical
// sections, the pointer is a plain volatile word.
extern void* volatile pxCurrentTCB;
}

namespace om {
namespace hal {

// hal.h (defined in hal_platform.cpp): true once the SoftDevice has been enabled.
bool softDeviceEnabled();

namespace {

// 'F17R' — validates the retained record across resets.
constexpr uint32_t kDiagMagic = 0x46313752u;
// Canary word: detects a partially overwritten record (e.g. a stack overrun into the slot).
constexpr uint32_t kDiagCanary = 0xC0FFEE17u;

// GPREGRET2 marker layout. Bits [3:0] are never written by the firmware (left for the
// bootloader/SoftDevice); see kMarkerMask.
constexpr uint32_t kMarkerMagic = 0xFu;        // [31:28]
constexpr uint32_t kMarkerHfBit = 0x80u;       // [7]
constexpr uint32_t kMarkerArmedBit = 0x40u;    // [6]
constexpr uint32_t kMarkerBleShift = 4u;       // [5:4]: 0 none, 1 disconnected, 2 connected
constexpr uint32_t kMarkerMask = 0xFFFFFFF0u;  // bits owned by the marker

// Last marker value written (mirror of the register's marker bits). Needed because the register
// must not be written (or read back) directly once the SoftDevice is enabled; the boot report
// prints this instead of reading the register after setup.
uint32_t g_marker_value = 0;

// Fixed retained slot: below the stack guard (__StackLimit 0x2003E800; 2 KiB canary fill
// [0x2003E800, 0x2003F000)), ~2 KiB above the guard and ~4 KiB below __StackTop, outside the heap.
// Not zeroed by the startup code, not part of the loaded image and not touched by the heap.
__attribute__((section(".noinit"), used)) DiagRetained g_ret;

// Snapshot of the previous run's record, taken by diagInit() before the record is reset.
DiagRetained g_prev;
bool g_prev_valid = false;
bool g_prev_canary_ok = false;
// Previous GPREGRET2 marker (unpacked).
uint32_t g_prev_g2 = 0;
bool g_prev_g2_valid = false;
uint32_t g_prev_g2_stage = 0;
uint32_t g_prev_g2_boot = 0;
uint32_t g_prev_g2_hf = 0;
uint32_t g_prev_g2_armed = 0;
uint32_t g_prev_g2_ble = 0;
// Current-run state mirrored into GPREGRET2.
uint32_t g_boot = 1;
uint32_t g_unclean = 0;
uint32_t g_boot_reset = 0;   // raw RESETREAS for information only (bootloader clears it)
uint32_t g_loop_ble_state = 1;  // 0 none, 1 disconnected, 2 connected (loop-observed)
bool g_wdt_started = false;

// POWER->GPREGRET2 is a SoftDevice-protected peripheral register once the SoftDevice is enabled:
// a direct write from the application faults (NRF_FAULT_ID_APP_MEMACC on a PREGION[0] sub-range,
// nrf_sdm.h), Bluefruit's fault callback returns without resetting (CFG_DEBUG=0) and the
// SoftDevice then calls NVIC_SystemReset() -> silent boot loop. That is exactly what made the
// first v2 build loop: the first diagStage() after beginSoftDevice() is Radio::armReceiver()'s
// kDiagArmReceiverEnter inside g_radio.begin(). So:
//  - before the SoftDevice is enabled (diagInit, before beginSoftDevice): direct register access;
//  - after it: the sd_power_gpregret_set/clr SVCs (gpregret_id 1 = GPREGRET2), diffed against
//    the shadow so only changed bits are written, and bits [3:0] are never touched.
void writeMarker(uint32_t stage) {
    const uint32_t m = ((kMarkerMagic << 28) | ((stage & 0xFFFu) << 16) |
                        ((g_boot & 0xFFu) << 8) | (g_ret.hf ? kMarkerHfBit : 0u) |
                        (g_wdt_started ? kMarkerArmedBit : 0u) |
                        ((g_loop_ble_state & 0x3u) << kMarkerBleShift)) &
                       kMarkerMask;
    const uint32_t old = g_marker_value;
    if (!softDeviceEnabled()) {
        // Pre-SoftDevice: the direct write is the only option; keep bits [3:0] as they are.
        NRF_POWER->GPREGRET2 = (m & kMarkerMask) | (NRF_POWER->GPREGRET2 & ~kMarkerMask);
    } else if (m != old) {
        const uint32_t clr_bits = old & ~m;
        const uint32_t set_bits = m & ~old;
        if (clr_bits != 0u) (void)sd_power_gpregret_clr(1u, clr_bits);
        if (set_bits != 0u) (void)sd_power_gpregret_set(1u, set_bits);
    }
    g_marker_value = m;
}

const char* bleTaskName(uint32_t v) {
    switch (v) {
        case 1: return "connected";
        case 2: return "disconnected";
        default: return "none";
    }
}

const char* loopBleName(uint32_t v) {
    switch (v) {
        case 1: return "disconnected";
        case 2: return "connected";
        default: return "none";
    }
}

unsigned long hfFree(uint16_t words) {
    return (words == 0xFFFFu) ? 0xFFFFFFFFul : (unsigned long)words * 4ul;
}

void printHardfaultPrev() {
    if (g_prev_valid && g_prev.hf) {
        Serial.printf(
            "[om] F17 hardfault prev: pc=0x%08lX lr=0x%08lX cfsr=0x%08lX hfsr=0x%08lX "
            "bfar=0x%08lX mmfar=0x%08lX stage=%lu(%s) ms=%lu\n",
            (unsigned long)g_prev.hf_pc, (unsigned long)g_prev.hf_lr,
            (unsigned long)g_prev.hf_cfsr, (unsigned long)g_prev.hf_hfsr,
            (unsigned long)g_prev.hf_bfar, (unsigned long)g_prev.hf_mmfar,
            (unsigned long)g_prev.stage, diagStageName(g_prev.stage),
            (unsigned long)g_prev.last_ms);
        Serial.printf(
            "[om] F17 hfctx: exc=0x%08lX sp=0x%08lX psp=0x%08lX msp=0x%08lX xpsr=0x%08lX "
            "task=%s tcb=0x%08lX\n",
            (unsigned long)g_prev.hf_exc_return, (unsigned long)g_prev.hf_frame_sp,
            (unsigned long)g_prev.hf_psp, (unsigned long)g_prev.hf_msp,
            (unsigned long)g_prev.hf_xpsr, g_prev.hf_task[0] ? g_prev.hf_task : "?",
            (unsigned long)g_prev.hf_tcb);
        Serial.printf(
            "[om] F17 hfstacks (free bytes at fault): loop=%lu usbd=%lu BLE=%lu SOC=%lu "
            "Callbac=%lu IDLE=%lu Tmr_Svc=%lu\n",
            hfFree(g_prev.hf_stack_free[0]), hfFree(g_prev.hf_stack_free[1]),
            hfFree(g_prev.hf_stack_free[2]), hfFree(g_prev.hf_stack_free[3]),
            hfFree(g_prev.hf_stack_free[4]), hfFree(g_prev.hf_stack_free[5]),
            hfFree(g_prev.hf_stack_free[6]));
    } else if (!g_prev_valid && g_prev_g2_valid && g_prev_g2_hf) {
        Serial.printf(
            "[om] F17 hardfault marker: hf=1 stage=%lu(%s) (no PC: .noinit record lost, "
            "canary_ok=%u)\n",
            (unsigned long)g_prev_g2_stage, diagStageName(g_prev_g2_stage),
            g_prev_canary_ok ? 1u : 0u);
    }
}

// Prints the free stack of every task in bytes (usStackHighWaterMark * 4). Loop-task context
// only (uxTaskGetSystemState suspends the scheduler briefly); names are truncated to 8 chars
// with spaces replaced by '_'.
void printTaskStacks(bool event_format) {
    TaskStatus_t tasks[10];
    uint32_t run_time = 0;
    const UBaseType_t count = uxTaskGetSystemState(tasks, 10, &run_time);
    char line[160];
    size_t used = 0;
    line[0] = 0;
    for (UBaseType_t i = 0; i < count && i < 10; ++i) {
        char nm[10];
        const char* src = tasks[i].pcTaskName != nullptr ? tasks[i].pcTaskName : "?";
        size_t j = 0;
        for (; j < 8 && src[j] != 0; ++j) nm[j] = (src[j] == ' ') ? '_' : src[j];
        nm[j] = 0;
        const char* sep = (i == 0) ? "" : " ";
        const int w = std::snprintf(line + used, sizeof(line) - used, "%s%s=%lu", sep, nm,
                                    (unsigned long)tasks[i].usStackHighWaterMark * 4ul);
        if (w > 0 && used + (size_t)w < sizeof(line)) used += (size_t)w;
    }
    if (event_format) {
        Serial.printf("[om] F17 tasks: %s\n", line);
    } else {
        Serial.printf("[om] F17 taskstacks: %s\n", line);
    }
    Serial.flush();
}

void printBootReport(bool repeat) {
    const bool have = g_prev_valid;
    const uint32_t stage = have ? g_prev.stage : (g_prev_g2_valid ? g_prev_g2_stage : 0u);
    const uint32_t hf = have ? g_prev.hf : (g_prev_g2_valid ? g_prev_g2_hf : 0u);
    Serial.printf(
        "[om] F17 %s boot=%lu prev_g2=0x%08lX now_g2=0x%08lX unc=%lu rec=%u canary_ok=%u "
        "stage=%lu(%s) hf=%lu ble=%lu(%s) c=%lu d=%lu lb=%lu ld=%lu loops=%lu ms=%lu "
        "rst_raw=0x%08lX wdt_s=%lu\n",
        repeat ? "bootreport" : "breadcrumb", (unsigned long)g_boot,
        (unsigned long)g_prev_g2, (unsigned long)g_marker_value,
        (unsigned long)g_unclean, g_prev_valid ? 1u : 0u, g_prev_canary_ok ? 1u : 0u,
        (unsigned long)stage, diagStageName(stage), (unsigned long)hf,
        have ? (unsigned long)g_prev.ble_task : 0ul,
        bleTaskName(have ? g_prev.ble_task : 0u),
        have ? (unsigned long)g_prev.ble_conn : 0ul,
        have ? (unsigned long)g_prev.ble_disc : 0ul,
        have ? (unsigned long)g_prev.loop_ble : 0ul,
        have ? (unsigned long)g_prev.loop_disc : 0ul,
        have ? (unsigned long)g_prev.loops : 0ul,
        have ? (unsigned long)g_prev.last_ms : 0ul,
        (unsigned long)g_boot_reset, (unsigned long)kDiagWdtSeconds);
    printHardfaultPrev();
    printTaskStacks(false);
    Serial.flush();
}

}  // namespace

// Stacked exception frame: r0,r1,r2,r3,r12,lr,pc,xpsr. exc_return is the LR at handler entry:
// 0xFFFFFFF1 = handler mode / MSP (fault inside an ISR), 0xFFFFFFF9 = thread mode / MSP,
// 0xFFFFFFFD = thread mode / PSP (fault inside a FreeRTOS task). Called from the naked HardFault
// wrapper (global C symbol f17_hardfault_c at the bottom of this file).
void diagHardFault(uint32_t* frame, uint32_t exc_return) {
    g_ret.hf = 1;
    g_ret.hf_exc_return = exc_return;
    g_ret.hf_psp = (uint32_t)__get_PSP();
    g_ret.hf_msp = (uint32_t)__get_MSP();
    g_ret.hf_frame_sp = (uint32_t)(uintptr_t)frame;
    if (frame != nullptr) {
        g_ret.hf_lr = frame[5];
        g_ret.hf_pc = frame[6];
        g_ret.hf_xpsr = frame[7];
    }
    g_ret.hf_cfsr = SCB->CFSR;
    g_ret.hf_hfsr = SCB->HFSR;
    g_ret.hf_bfar = SCB->BFAR;
    g_ret.hf_mmfar = SCB->MMFAR;
    // Which task was current at the fault (best effort, no locks): pxCurrentTCB + its name.
    // pcTaskGetName(handle) with a non-NULL handle is a plain TCB field read. For a fault inside
    // an ISR this is the task that was interrupted; for a task fault (exc_return 0xFFFFFFFD) it is
    // the faulting task.
    void* tcb = pxCurrentTCB;
    g_ret.hf_tcb = (uint32_t)(uintptr_t)tcb;
    g_ret.hf_task[0] = 0;
    // Only dereference a TCB that is a plausible app-RAM pointer (the TCB/pxCurrentTCB may itself
    // be corrupted in the failure we are chasing; a bad read here would lock up the handler
    // before the record is complete — the WDT would still reset, but the name would be lost).
    if ((uintptr_t)tcb >= 0x20000000u && (uintptr_t)tcb < 0x20040000u) {
        const char* nm = pcTaskGetName((TaskHandle_t)tcb);
        if (nm != nullptr) {
            size_t i = 0;
            for (; i + 1 < sizeof(g_ret.hf_task) && nm[i] != 0; ++i) g_ret.hf_task[i] = nm[i];
            g_ret.hf_task[i] = 0;
        }
    }
    // Per-task free stack (words) at the fault, best effort: uxTaskGetSystemState walks the task
    // lists (no interrupts are disabled); if the scheduler data is corrupted this may fault, but
    // the record fields above are already written and the WDT still resets the MCU.
    {
        TaskStatus_t ts[8];
        uint32_t rt = 0;
        const UBaseType_t cnt = uxTaskGetSystemState(ts, 8, &rt);
        static const char* const keys[7] = {"loop", "usbd", "BLE", "SOC", "Call", "IDLE", "Tmr"};
        for (int k = 0; k < 7; ++k) {
            g_ret.hf_stack_free[k] = 0xFFFFu;
            for (UBaseType_t i = 0; i < cnt && i < 8; ++i) {
                if (ts[i].pcTaskName != nullptr &&
                    std::strncmp(ts[i].pcTaskName, keys[k], std::strlen(keys[k])) == 0) {
                    g_ret.hf_stack_free[k] = ts[i].usStackHighWaterMark;
                    break;
                }
            }
        }
    }
    // The hf flag is only stored in the .noinit record: POWER->GPREGRET2 cannot be written from
    // here (direct access faults once the SoftDevice is enabled, and an SVC cannot be issued in
    // HardFault context), so the marker keeps the last stage the loop set before the fault but
    // its hf bit stays 0. A lost record therefore gives hf=0 (unknown) + the marker stage.
    // Do not call into the RTOS/timer here: the fault may have come from that path. The watchdog
    // (started at the end of setup) resets the MCU after kDiagWdtSeconds; this loop keeps the
    // faulting frame in place so the next boot reports hf=1 + the stacked PC.
    for (;;) {
        __NOP();
    }
}

void diagInit() {
    // Reset reason: informational only. Every reset goes through the UF2 bootloader (the app is at
    // 0x26000), which clears POWER->RESETREAS before the app runs, so this is 0x0 on flash, WDT
    // and soft resets alike. "unclean" below is the usable signal.
    const uint32_t rst = NRF_POWER->RESETREAS;
    NRF_POWER->RESETREAS = rst;
    g_boot_reset = rst;

    // Previous GPREGRET2 marker (read FIRST, before anything can change it).
    const uint32_t g2 = NRF_POWER->GPREGRET2;
    g_prev_g2 = g2;
    g_prev_g2_valid = ((g2 >> 28) == kMarkerMagic);
    g_prev_g2_stage = (g2 >> 16) & 0xFFFu;
    g_prev_g2_boot = (g2 >> 8) & 0xFFu;
    g_prev_g2_hf = (g2 >> 7) & 1u;
    g_prev_g2_armed = (g2 >> 6) & 1u;
    g_prev_g2_ble = (g2 >> 4) & 0x3u;

    // Previous .noinit record (magic + canary).
    const bool magic_ok = (g_ret.magic == kDiagMagic);
    g_prev_canary_ok = (g_ret.canary == kDiagCanary);
    const bool prev_valid = magic_ok && g_prev_canary_ok;
    if (prev_valid) {
        g_prev = g_ret;
    } else {
        std::memset(&g_prev, 0, sizeof(g_prev));
    }
    g_prev_valid = prev_valid;

    // Boot counter: .noinit record first, else the GPREGRET2 copy (so it keeps counting even when
    // the .noinit record was lost), else 1 (power-on / first F17 boot).
    g_boot = prev_valid ? (g_ret.boot + 1u)
                        : (g_prev_g2_valid ? (g_prev_g2_boot + 1u) : 1u);
    // unclean=1: a previous F17 run was active when this reset happened (WDT, HardFault, pin or
    // soft reset). RESETREAS cannot tell which (bootloader clears it).
    g_unclean = (prev_valid || g_prev_g2_valid) ? 1u : 0u;

    std::memset(&g_ret, 0, sizeof(g_ret));
    g_ret.magic = kDiagMagic;
    g_ret.canary = kDiagCanary;
    g_ret.boot = g_boot;
    g_ret.stage = kDiagStageNone;
    g_ret.last_ms = (uint32_t)millis();
    g_loop_ble_state = 1;  // no central at boot
    writeMarker(kDiagStageNone);

    // Boot report over USB CDC: the line a soft-reset test with a serial reader captures (plus a
    // repeat near the end of setup, see diagBootReport()).
    printBootReport(false);
}

void diagWdtStart() {
    if (g_wdt_started) return;
    // Timeout = (CRV + 1) / 32768 s; keep the watchdog running while the CPU sleeps (the main
    // loop sleeps ~4 ms between iterations and the FreeRTOS port may idle) and pause only while a
    // debugger halts the core. No WDT interrupt is used: only the reset is wanted.
    NRF_WDT->CONFIG = (WDT_CONFIG_SLEEP_Run << WDT_CONFIG_SLEEP_Pos) |
                      (WDT_CONFIG_HALT_Pause << WDT_CONFIG_HALT_Pos);
    NRF_WDT->CRV = kDiagWdtSeconds * 32768u - 1u;
    NRF_WDT->RREN = (WDT_RREN_RR0_Enabled << WDT_RREN_RR0_Pos);
    NRF_WDT->TASKS_START = 1;
    __DSB();
    g_wdt_started = true;
    writeMarker(g_ret.stage);  // set the armed bit for the next boot's marker
    Serial.printf("[om] F17 wdt started timeout_s=%lu\n", (unsigned long)kDiagWdtSeconds);
    Serial.flush();
}

void diagWdtFeed() { NRF_WDT->RR[0] = WDT_RR_RR_Reload; }

void diagLoopTick() { g_ret.loops = g_ret.loops + 1u; }

void diagStage(uint32_t stage) {
    g_ret.stage = stage;
    g_ret.last_ms = (uint32_t)millis();
    // Mirror into the retained marker: one POWER-register write, no SPI/flash cost. This is what
    // survives even when the .noinit slot is clobbered (the v1 failure mode).
    writeMarker(stage);
}

void diagBleEvent(bool connected) {
    // Runs in the BLE task (event callback at the end of AdafruitBluefruit::_ble_handler). Only
    // the .noinit record is touched here; the GPREGRET2 marker is loop-task-owned (no cross-task
    // read-modify-write). A fault inside the BLE task before the callback leaves the marker at
    // the previous event, which is itself informative.
    if (connected) {
        g_ret.ble_task = 1;
        g_ret.ble_conn = g_ret.ble_conn + 1u;
    } else {
        g_ret.ble_task = 2;
        g_ret.ble_disc = g_ret.ble_disc + 1u;
    }
    g_ret.last_ms = (uint32_t)millis();
}

void diagLoopBle(bool connected) {
    static bool s_last = false;
    if (connected == s_last) return;
    if (s_last && !connected) g_ret.loop_disc = g_ret.loop_disc + 1u;
    g_ret.loop_ble = connected ? 1u : 0u;
    g_loop_ble_state = connected ? 2u : 1u;
    g_ret.last_ms = (uint32_t)millis();
    writeMarker(g_ret.stage);
    s_last = connected;
}

const char* diagStageName(uint32_t stage) {
    // Keep names <= 18 characters: the companion Event detail buffer is 64 bytes and the event
    // also carries hf/ble/counts/boot/unc/rec.
    switch (stage) {
        case kDiagStageNone: return "none";
        case kDiagLoopTop: return "loop:top";
        case kDiagPollRadioEnter: return "pollRadio:enter";
        case kDiagPollRadioDone: return "pollRadio:done";
        case kDiagPollHealthEnter: return "pollHealth:enter";
        case kDiagPollHealthDone: return "pollHealth:done";
        case kDiagRadioEvent: return "radioEvent";
        case kDiagPollCompanionEnter: return "pollCompanion";
        case kDiagPollCompanionDone: return "pollCompanionDone";
        case kDiagBleServiceEnter: return "bleService:enter";
        case kDiagBleServiceDone: return "bleService:done";
        case kDiagCompanionLinkDone: return "companionLink";
        case kDiagRadioConfigDone: return "radioConfig";
        case kDiagEngineTickEnter: return "engineTick:enter";
        case kDiagEngineTickDone: return "engineTick:done";
        case kDiagDrainEventsEnter: return "drainEvents:enter";
        case kDiagDrainEventsDone: return "drainEvents:done";
        case kDiagDrainOutboxEnter: return "drainOutbox:enter";
        case kDiagDrainOutboxDone: return "drainOutbox:done";
        case kDiagLoopPostEngine: return "loop:postEngine";
        case kDiagBatteryEnter: return "battery:enter";
        case kDiagBatteryReadDone: return "battery:read";
        case kDiagBatteryDone: return "battery:done";
        case kDiagGpsEnter: return "gps:enter";
        case kDiagGpsDone: return "gps:done";
        case kDiagButtonDone: return "button:done";
        case kDiagStoreSaveDone: return "storeSave:done";
        case kDiagLoopSleep: return "loop:sleep";
        case kDiagDrainOutboxPreTx: return "outbox:preTx";
        case kDiagDrainOutboxPostTx: return "outbox:postTx";
        case kDiagDrainOutboxPostStartRx: return "outbox:startRx";
        case kDiagTxHandlerEnter: return "txHandler:enter";
        case kDiagTxHandlerDone: return "txHandler:done";
        case kDiagRadioTxEnter: return "radio:tx:enter";
        case kDiagRadioTxExit: return "radio:tx:exit";
        case kDiagRadioTxPostArm: return "radio:tx:postArm";
        case kDiagArmReceiverEnter: return "armReceiver:enter";
        case kDiagArmReceiverDone: return "armReceiver:done";
        case kDiagCompUsbRead: return "comp:usbRead";
        case kDiagCompBleRead: return "comp:bleRead";
        case kDiagHandleEnter: return "handle:enter";
        case kDiagRadioRxEnter: return "radio:rx:enter";
        case kDiagRadioRxDone: return "radio:rx:done";
        case kDiagHelloEnter: return "hello:enter";
        case kDiagHelloAckSent: return "hello:ack";
        case kDiagHelloBootSent: return "hello:bootEv";
        case kDiagHelloCrumbSent: return "hello:crumb";
        case kDiagHelloDone: return "hello:done";
        case kDiagSendEnter: return "send:enter";
        case kDiagSendUsb: return "send:usb";
        case kDiagSendBle: return "send:ble";
        case kDiagSendDone: return "send:done";
        case kDiagUsbTxEnter: return "usbTx:enter";
        case kDiagUsbTxDone: return "usbTx:done";
        case kDiagBleBeginEnter: return "bleBegin:enter";
        case kDiagBleBeginDone: return "bleBegin:done";
        case kDiagBleSvcEnter: return "bleSvc:enter";
        case kDiagBleSvcState: return "bleSvc:state";
        case kDiagBleSvcConn: return "bleSvc:conn";
        case kDiagBleSvcMtu: return "bleSvc:mtu";
        case kDiagBleSvcNotify: return "bleSvc:notify";
        case kDiagBleSvcNext: return "bleSvc:next";
        case kDiagSetupDone: return "setup:done";
        default: return "unknown";
    }
}

const char* diagBreadcrumbEvent() {
    static char buf[64];
    // Previous-run stage/hf: the .noinit record when it survived, else the GPREGRET2 marker.
    // ble/c/d (BLE-task markers) only exist in the .noinit record; they are 0 when rec=0.
    const bool have = g_prev_valid;
    const uint32_t stage = have ? g_prev.stage : (g_prev_g2_valid ? g_prev_g2_stage : 0u);
    const uint32_t hf = have ? g_prev.hf : (g_prev_g2_valid ? g_prev_g2_hf : 0u);
    std::snprintf(buf, sizeof(buf),
                  "st=%lu(%s) hf=%lu ble=%lu c=%lu d=%lu b=%lu rec=%lu g2=%lu",
                  (unsigned long)stage, diagStageName(stage), (unsigned long)hf,
                  have ? (unsigned long)g_prev.ble_task : 0ul,
                  have ? (unsigned long)g_prev.ble_conn : 0ul,
                  have ? (unsigned long)g_prev.ble_disc : 0ul,
                  (unsigned long)(g_boot & 0xFFu), g_prev_valid ? 1u : 0u,
                  g_prev_g2_valid ? 1u : 0u);
    return buf;
}

void diagBootReport() { printBootReport(true); }

const char* diagHardfaultCtxEvent() {
    static char buf[64];
    if (!g_prev_valid || !g_prev.hf) {
        std::snprintf(buf, sizeof(buf), "exc=? sp=? psp=? msp=? (no fault record)");
        return buf;
    }
    std::snprintf(buf, sizeof(buf), "exc=0x%08lX sp=0x%08lX psp=0x%08lX msp=0x%08lX",
                  (unsigned long)g_prev.hf_exc_return, (unsigned long)g_prev.hf_frame_sp,
                  (unsigned long)g_prev.hf_psp, (unsigned long)g_prev.hf_msp);
    return buf;
}

const char* diagHardfaultTaskEvent() {
    static char buf[64];
    if (!g_prev_valid || !g_prev.hf) {
        std::snprintf(buf, sizeof(buf), "xpsr=? task=? tcb=? (no fault record)");
        return buf;
    }
    std::snprintf(buf, sizeof(buf), "xpsr=0x%08lX task=%s tcb=0x%08lX",
                  (unsigned long)g_prev.hf_xpsr,
                  g_prev.hf_task[0] ? g_prev.hf_task : "?", (unsigned long)g_prev.hf_tcb);
    return buf;
}

// Free stack of the interesting tasks in bytes, two events to stay inside the 64-byte detail:
// part 0 = loop/usbd/BLE/SOC, part 1 = Callback/IDLE/Tmr Svc. Loop-task context only.
const char* diagStacksEvent(uint32_t part) {
    static char buf[64];
    static const char* const kPart0[4] = {"loop", "usbd", "BLE", "SOC"};
    static const char* const kPart1[3] = {"Call", "IDLE", "Tmr"};
    const char* const* keys = (part == 0) ? kPart0 : kPart1;
    const size_t key_count = (part == 0) ? 4u : 3u;
    TaskStatus_t tasks[10];
    uint32_t run_time = 0;
    const UBaseType_t count = uxTaskGetSystemState(tasks, 10, &run_time);
    size_t used = 0;
    buf[0] = 0;
    for (size_t k = 0; k < key_count; ++k) {
        const char* nm = "?";
        unsigned long free_bytes = 0;
        for (UBaseType_t i = 0; i < count && i < 10; ++i) {
            if (tasks[i].pcTaskName != nullptr &&
                std::strncmp(tasks[i].pcTaskName, keys[k], std::strlen(keys[k])) == 0) {
                nm = tasks[i].pcTaskName;
                free_bytes = (unsigned long)tasks[i].usStackHighWaterMark * 4ul;
                break;
            }
        }
        char clean[10];
        size_t j = 0;
        for (; j < 8 && nm[j] != 0; ++j) clean[j] = (nm[j] == ' ') ? '_' : nm[j];
        clean[j] = 0;
        const int w = std::snprintf(buf + used, sizeof(buf) - used, "%s%s=%lu", k ? " " : "",
                                    clean, free_bytes);
        if (w > 0 && used + (size_t)w < sizeof(buf)) used += (size_t)w;
    }
    return buf;
}

const char* diagHfStacksEvent(uint32_t part) {
    static char buf[64];
    static const char* const kLabels0[4] = {"loop", "usbd", "BLE", "SOC"};
    static const char* const kLabels1[3] = {"Callbac", "IDLE", "Tmr_Svc"};
    const char* const* labels = (part == 0) ? kLabels0 : kLabels1;
    const size_t count = (part == 0) ? 4u : 3u;
    const size_t base = (part == 0) ? 0u : 4u;
    buf[0] = 0;
    if (!g_prev_valid || !g_prev.hf) {
        std::snprintf(buf, sizeof(buf), "no fault record");
        return buf;
    }
    size_t used = 0;
    for (size_t k = 0; k < count; ++k) {
        const unsigned long b = hfFree(g_prev.hf_stack_free[base + k]);
        const int w = std::snprintf(buf + used, sizeof(buf) - used, "%s%s=%lu", k ? " " : "",
                                    labels[k], b);
        if (w > 0 && used + (size_t)w < sizeof(buf)) used += (size_t)w;
    }
    return buf;
}

bool diagPrevHardfault() {
    if (g_prev_valid) return g_prev.hf != 0u;
    return g_prev_g2_valid && g_prev_g2_hf != 0u;
}

const char* diagHardfaultEvent() {
    static char buf[64];
    if (g_prev_valid && g_prev.hf) {
        // Fits the 64-byte Event detail: pc/lr/cfsr/hfsr + stage id (the stage name is in the
        // breadcrumb event; bfar/mmfar are in the USB boot line).
        std::snprintf(buf, sizeof(buf), "pc=0x%08lX lr=0x%08lX cfsr=0x%08lX hfsr=0x%08lX st=%lu",
                      (unsigned long)g_prev.hf_pc, (unsigned long)g_prev.hf_lr,
                      (unsigned long)g_prev.hf_cfsr, (unsigned long)g_prev.hf_hfsr,
                      (unsigned long)g_prev.stage);
    } else {
        std::snprintf(buf, sizeof(buf), "pc=? (record lost, hf from marker) st=%lu",
                      (unsigned long)g_prev_g2_stage);
    }
    return buf;
}

}  // namespace hal
}  // namespace om

// Overrides the weak HardFault_Handler from the startup file. A naked wrapper passes the stacked
// exception frame (PSP for thread mode, MSP for handler mode) to f17_hardfault_c, which records
// the fault and spins until the watchdog resets the MCU (a WDT reset avoids calling any
// SoftDevice/SVC reset path from a fault handler).
extern "C" void f17_hardfault_c(uint32_t* frame, uint32_t exc_return) {
    om::hal::diagHardFault(frame, exc_return);
}

extern "C" __attribute__((naked)) void HardFault_Handler(void) {
    __asm volatile(
        "tst lr, #4\n"
        "ite eq\n"
        "mrseq r0, msp\n"
        "mrsne r0, psp\n"
        "mov r1, lr\n"  // EXC_RETURN: handler vs thread mode, MSP vs PSP
        "b f17_hardfault_c\n");
}

#endif  // OM_F17_ENABLED
