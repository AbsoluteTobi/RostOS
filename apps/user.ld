/* Programme (.rapp) liegen im Adressbereich ab USER_BASE (siehe kernel/src/memory.rs) */
ENTRY(_start)
SECTIONS
{
    . = 0x100000000000;
    .text : { *(.text .text.*) }
    . = ALIGN(4096);
    .rodata : { *(.rodata .rodata.*) }
    .got : { *(.got .got.*) }
    . = ALIGN(4096);
    .data : { *(.data .data.*) }
    .bss : { *(.bss .bss.*) *(COMMON) }
    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.gcc_except_table*) *(.interp) *(.dynamic) *(.dynsym) *(.dynstr) *(.hash) *(.gnu.hash) }
}
