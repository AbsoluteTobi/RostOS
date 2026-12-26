ENTRY(_start)
SECTIONS
{
    . = 0x100000;
    .text : { KEEP(*(.text.start)) *(.text .text.*) }
    .rodata : { *(.rodata .rodata.*) }
    __data_start = .;
    .data : { *(.data .data.*) }
    __data_end = .;
    .bss : {
        __bss_start = .;
        *(.bss .bss.*) *(COMMON)
        __bss_end = .;
    }
    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) *(.gcc_except_table*) }
}
