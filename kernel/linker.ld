ENTRY(_start)
SECTIONS
{
    . = 0x100000;
    .text : { KEEP(*(.text.start)) *(.text .text.*) }
    . = ALIGN(4096);
    __rodata_start = .;
    .rodata : { *(.rodata .rodata.*) }
    . = ALIGN(4096);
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
