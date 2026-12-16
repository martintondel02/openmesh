/* Linker script to configure memory regions.
 *
 * F17 diagnostic copy of the Adafruit nRF52 framework's nrf52840_s140_v6.ld (S140 6.1.1
 * bootloader layout: FLASH origin 0x26000). Identical to the framework script except for the
 * retained .noinit output section (placed between .bss and .heap, NOLOAD -> not zeroed by the
 * startup code and not part of the flashed image). Used only by the f17_rak4631 diagnostic env;
 * the default rak4631_solar env keeps the framework's script.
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

/* F17 diagnostic retained breadcrumb (noinit): between .bss and .heap, not zeroed at boot. */
SECTIONS
{
  .noinit (NOLOAD) :
  {
    PROVIDE(__start_noinit = .);
    KEEP(*(.noinit*))
    PROVIDE(__stop_noinit = .);
  } > RAM
} INSERT AFTER .bss;

INCLUDE "nrf52_common.ld"
