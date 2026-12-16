/* Linker script to configure memory regions.
 *
 * F17 v2 diagnostic copy of the Adafruit nRF52 framework's nrf52840_s140_v6.ld (S140 6.1.1
 * bootloader layout: FLASH origin 0x26000). Used only by the f17_rak4631 diagnostic env; the
 * default rak4631_solar env keeps the framework's script.
 *
 * Differences vs the framework script (all F17-diagnostic):
 *  - __StackLimit is lowered from 0x2003F800 to 0x2003E800, shrinking the heap by 4 KiB; the
 *    2 KiB stack-canary fill [__StackLimit, __StackLimit + __StackSize) = [0x2003E800, 0x2003F000)
 *    stays at the bottom of the stack region.
 *  - A fixed .noinit slot sits at 0x2003F000 (0x2003F000..0x2003F000+sizeof(DiagRetained)): above
 *    the stack guard, ~4 KiB below __StackTop, outside the heap and away from the bottom-of-RAM
 *    boundary. The v1 record at __bss_end__ was overwritten within the same boot.
 */

SEARCH_DIR(.)
GROUP(-lgcc -lc -lnosys)

MEMORY
{
  FLASH (rx)     : ORIGIN = 0x26000, LENGTH = 0xED000 - 0x26000

  /* SRAM required by Softdevice depend on
   * - Attribute Table Size (Number of Services and Characteristics)
   * - Vendor UUID count
   * - Max ATT MTU
   * - Concurrent connection peripheral + central + secure links
   * - Event Len, HVN queue, Write CMD queue
   */
  RAM (rwx) :  ORIGIN = 0x20006000, LENGTH = 0x20040000 - 0x20006000
}

/* F17 v2: heap ends here (default 0x2003F800). The 2 KiB stack-canary fill follows at
 * [__StackLimit, __StackLimit + 0x800) = [0x2003E800, 0x2003F000), then the retained
 * .noinit slot at 0x2003F000, then ~4 KiB of stack up to __StackTop (0x20040000).
 * __StackLimit is defined before INCLUDE so the common script's PROVIDE() keeps it. */
__StackLimit = 0x2003E800;

SECTIONS
{
  . = ALIGN(4);
  .svc_data :
  {
    PROVIDE(__start_svc_data = .);
    KEEP(*(.svc_data))
    PROVIDE(__stop_svc_data = .);
  } > RAM

  .fs_data :
  {
    PROVIDE(__start_fs_data = .);
    KEEP(*(.fs_data))
    PROVIDE(__stop_fs_data = .);
  } > RAM
} INSERT AFTER .data;

/* F17 v2 retained breadcrumb: fixed slot above the stack guard, after the (shrunk) heap. */
SECTIONS
{
  .noinit 0x2003F000 (NOLOAD) :
  {
    PROVIDE(__start_noinit = .);
    KEEP(*(.noinit*))
    PROVIDE(__stop_noinit = .);
  } > RAM
} INSERT AFTER .heap;

INCLUDE "nrf52_common.ld"
