// SPDX-License-Identifier: AGPL-3.0-or-later
// F17 diagnostic implementation for nRF52: watchdog + retained (.noinit) breadcrumb, BLE
// connect/disconnect markers (BLE task) and HardFault capture. See hal_diag.h. Compiled in only
// when OM_F17_DIAG=1 (PIO envs f17_rak4631 / f17_t1000e); default builds are unchanged.
#include "hal_diag.h"

#if OM_F17_ENABLED

#include <Arduino.h>
#include <nrf.h>

#include <cstdio>
#include <cstring>

namespace om {
namespace hal {

namespace {

// 'F17R' — validates the retained record across resets.
constexpr uint32_t kDiagMagic = 0x46313752u;

// Not zeroed by the startup code (outside __bss_start__..__bss_end__), not loaded from flash
// (NOLOAD) and not touched by the heap (the linker places it between .bss and .heap). Retained
// across watchdog, HardFault-then-watchdog and software resets; lost only on power-on/brown-out.
__attribute__((section(".noinit"), used)) DiagRetained g_ret;

// Snapshot of the previous run's record, taken by diagInit() before the record is reset.
DiagRetained g_prev;
bool g_prev_valid = false;
// Reset reason that started the current boot (POWER->RESETREAS, cleared after reading).
uint32_t g_boot_reset = 0;
bool g_wdt_started = false;

const char* resetReasonName(uint32_t r) {
    if (r & 0x2u) return "watchdog";
    if (r & 0x1u) return "pin";
    if (r & 0x4u) return "soft";
    if (r & 0x8u) return "lockup";
    if (r & 0x10000u) return "off";
    if (r & 0x20000u) return "lpcomp";
    if (r & 0x40000u) return "dif";
    if (r & 0x80000u) return "nfc";
    if (r & 0x100000u) return "vbus";
    if (r == 0x0u) return "none";
    return "other";
}

const char* bleTaskName(uint32_t v) {
    switch (v) {
        case 1: return "connected";
        case 2: return "disconnected";
        default: return "none";
    }
}

}  // namespace

// Stacked exception frame: r0,r1,r2,r3,r12,lr,pc,xpsr. Called from the naked HardFault wrapper
// (global C symbol f17_hardfault_c at the bottom of this file).
void diagHardFault(uint32_t* frame) {
    g_ret.hf = 1;
    if (frame != nullptr) {
        g_ret.hf_lr = frame[5];
        g_ret.hf_pc = frame[6];
    }
    g_ret.hf_cfsr = SCB->CFSR;
    g_ret.hf_hfsr = SCB->HFSR;
    g_ret.hf_bfar = SCB->BFAR;
    g_ret.hf_mmfar = SCB->MMFAR;
    // Do not call into the RTOS/timer here: the fault may have come from that path. The watchdog
    // (started at the end of setup) resets the MCU after kDiagWdtSeconds; this loop keeps the
    // faulting frame in place so the next boot reports hf=1 + the stacked PC.
    for (;;) {
        __NOP();
    }
}

void diagInit() {
    // Reset reason (retained register; writing 1s clears the observed bits).
    const uint32_t rst = NRF_POWER->RESETREAS;
    NRF_POWER->RESETREAS = rst;
    g_boot_reset = rst;

    const bool valid = (g_ret.magic == kDiagMagic);
    if (valid) {
        g_prev = g_ret;
    } else {
        std::memset(&g_prev, 0, sizeof(g_prev));
    }
    g_prev_valid = valid;

    const uint32_t boot = valid ? (g_ret.boot + 1u) : 1u;
    std::memset(&g_ret, 0, sizeof(g_ret));
    g_ret.magic = kDiagMagic;
    g_ret.boot = boot;
    g_ret.stage = kDiagStageNone;
    g_ret.last_ms = (uint32_t)millis();

    // Boot report over USB CDC. The same information (the previous run's record + this boot's
    // reset reason) is sent to the companion after the next handshake as Event "breadcrumb".
    Serial.printf(
        "[om] F17 breadcrumb boot=%lu reset=0x%08lX(%s) prev=%u prev_stage=%lu(%s) prev_hf=%lu "
        "ble_task=%lu(%s) ble_conn=%lu ble_disc=%lu loop_ble=%lu loop_disc=%lu prev_loops=%lu "
        "prev_ms=%lu wdt_s=%lu\n",
        (unsigned long)g_ret.boot, (unsigned long)g_boot_reset, resetReasonName(g_boot_reset),
        g_prev_valid ? 1u : 0u, (unsigned long)g_prev.stage, diagStageName(g_prev.stage),
        (unsigned long)g_prev.hf, (unsigned long)g_prev.ble_task, bleTaskName(g_prev.ble_task),
        (unsigned long)g_prev.ble_conn, (unsigned long)g_prev.ble_disc,
        (unsigned long)g_prev.loop_ble, (unsigned long)g_prev.loop_disc,
        (unsigned long)g_prev.loops, (unsigned long)g_prev.last_ms,
        (unsigned long)kDiagWdtSeconds);
    if (g_prev_valid && g_prev.hf) {
        Serial.printf(
            "[om] F17 hardfault prev: pc=0x%08lX lr=0x%08lX cfsr=0x%08lX hfsr=0x%08lX "
            "bfar=0x%08lX mmfar=0x%08lX stage=%lu(%s) ms=%lu\n",
            (unsigned long)g_prev.hf_pc, (unsigned long)g_prev.hf_lr,
            (unsigned long)g_prev.hf_cfsr, (unsigned long)g_prev.hf_hfsr,
            (unsigned long)g_prev.hf_bfar, (unsigned long)g_prev.hf_mmfar,
            (unsigned long)g_prev.stage, diagStageName(g_prev.stage),
            (unsigned long)g_prev.last_ms);
    }
    Serial.flush();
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
    Serial.printf("[om] F17 wdt started timeout_s=%lu\n", (unsigned long)kDiagWdtSeconds);
    Serial.flush();
}

void diagWdtFeed() { NRF_WDT->RR[0] = WDT_RR_RR_Reload; }

void diagLoopTick() { g_ret.loops = g_ret.loops + 1u; }

void diagStage(uint32_t stage) {
    g_ret.stage = stage;
    g_ret.last_ms = (uint32_t)millis();
}

void diagBleEvent(bool connected) {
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
    g_ret.last_ms = (uint32_t)millis();
    s_last = connected;
}

const char* diagStageName(uint32_t stage) {
    // Keep names <= 18 characters: the companion Event detail buffer is 64 bytes and the event
    // also carries hf/ble/counts/boot/reset.
    switch (stage) {
        case kDiagStageNone: return "none";
        case kDiagLoopTop: return "loop:top";
        case kDiagPollRadioEnter: return "pollRadio:enter";
        case kDiagPollRadioDone: return "pollRadio:done";
        case kDiagPollHealthEnter: return "pollHealth:enter";
        case kDiagPollHealthDone: return "pollHealth:done";
        case kDiagRadioEvent: return "radioEvent";
        case kDiagPollCompanionEnter: return "pollCompanion:enter";
        case kDiagPollCompanionDone: return "pollCompanion:done";
        case kDiagBleServiceEnter: return "bleService:enter";
        case kDiagBleServiceDone: return "bleService:done";
        case kDiagCompanionLinkDone: return "companionLink";
        case kDiagRadioConfigDone: return "radioConfig";
        case kDiagEngineTickEnter: return "engineTick:enter";
        case kDiagEngineTickDone: return "engineTick:done";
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
        case kDiagDrainOutboxPreTx: return "drainOutbox:preTx";
        case kDiagDrainOutboxPostTx: return "drainOutbox:postTx";
        case kDiagDrainOutboxPostStartRx: return "drainOutbox:startRx";
        case kDiagTxHandlerEnter: return "txHandler:enter";
        case kDiagTxHandlerDone: return "txHandler:done";
        case kDiagRadioTxEnter: return "radio:tx:enter";
        case kDiagRadioTxExit: return "radio:tx:exit";
        case kDiagRadioTxPostArm: return "radio:tx:postArm";
        case kDiagArmReceiverEnter: return "armReceiver:enter";
        case kDiagArmReceiverDone: return "armReceiver:done";
        case kDiagSetupDone: return "setup:done";
        default: return "unknown";
    }
}

const char* diagBreadcrumbEvent() {
    static char buf[64];
    std::snprintf(buf, sizeof(buf), "st=%lu(%s) hf=%lu ble=%lu c=%lu d=%lu b=%lu rst=0x%lX",
                  (unsigned long)g_prev.stage, diagStageName(g_prev.stage),
                  (unsigned long)g_prev.hf, (unsigned long)g_prev.ble_task,
                  (unsigned long)g_prev.ble_conn, (unsigned long)g_prev.ble_disc,
                  (unsigned long)g_ret.boot, (unsigned long)g_boot_reset);
    return buf;
}

}  // namespace hal
}  // namespace om

// Overrides the weak HardFault_Handler from the startup file. A naked wrapper passes the stacked
// exception frame (PSP for thread mode, MSP for handler mode) to f17_hardfault_c, which records
// the fault and spins until the watchdog resets the MCU (a WDT reset avoids calling any
// SoftDevice/SVC reset path from a fault handler).
extern "C" void f17_hardfault_c(uint32_t* frame) { om::hal::diagHardFault(frame); }

extern "C" __attribute__((naked)) void HardFault_Handler(void) {
    __asm volatile(
        "tst lr, #4\n"
        "ite eq\n"
        "mrseq r0, msp\n"
        "mrsne r0, psp\n"
        "b f17_hardfault_c\n");
}

#endif  // OM_F17_ENABLED
