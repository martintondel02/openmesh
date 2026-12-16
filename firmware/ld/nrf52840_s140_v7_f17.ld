/* Linker script to configure memory regions.
 *
 * F17 v2 diagnostic copy of the T1000-E S140 v7 linker script (FLASH origin 0x27000), used only
 * by the f17_t1000e diagnostic env; the default t1000e env keeps ld/nrf52840_s140_v7.ld.
 * Same F17 v2 changes as ld/nrf52840_s140_v6.ld: __StackLimit = 0x2003E800 (heap shrunk 4 KiB)
 * and a fixed .noinit slot at 0x2003F000 above the stack guard.
 */


SEARCH_DIR(.)
GROUP(-lgcc -lc -lnosys)

MEMORY
{
  FLASH (rx)     : ORIGIN = 0x27000, LENGTH = 0xED000 - 0x27000

  /* SRAM required by Softdevice depend on
   * - Attribute Table Size (Number of Services and Characteristics)
   * - Vendor UUID count
   * - Max ATT MTU
   * - Concurrent connection peripheral + central + secure links
   * - Event Len, HVN queue, Write CMD queue
   */ 
  RAM (rwx) :  ORIGIN = 0x20006000, LENGTH = 0x20040000 - 0x20006000
}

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

/* F17 v2: heap ends here (default 0x2003F800). The 2 KiB stack-canary fill follows at
 * [__StackLimit, __StackLimit + 0x800) = [0x2003E800, 0x2003F000), then the retained
 * .noinit slot at 0x2003F000, then ~4 KiB of stack up to __StackTop (0x20040000).
 * __StackLimit is defined before INCLUDE so the common script's PROVIDE() keeps it. */
__StackLimit = 0x2003E800;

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
