/* Nano OS Modern (x86-64) linker script.
 *
 * Limine loads the executable in the higher half at 0xffffffff80000000.
 * Requests are placed in a writable section because Limine fills in their
 * response pointers at boot.  A 16 KiB stack lives at the end of .bss.
 */
ENTRY(_start)

SECTIONS
{
    . = 0xffffffff80000000;
    __kernel_start = .;

    .text : ALIGN(0x1000)
    {
        KEEP(*(.text.entry))
        *(.text .text.*)
    }

    .rodata : ALIGN(0x1000)
    {
        *(.rodata .rodata.*)
    }

    .data : ALIGN(0x1000)
    {
        *(.data .data.*)
        *(.data.rel.ro .data.rel.ro.*)
        *(.got .got.*)

        . = ALIGN(8);
        KEEP(*(.limine_requests_start))
        . = ALIGN(8);
        KEEP(*(.limine_requests))
        . = ALIGN(8);
        KEEP(*(.limine_requests_end))
    }

    .bss (NOLOAD) : ALIGN(0x1000)
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;

        . = ALIGN(16);
        . += 0x4000;
        __stack_top = .;
    }

    . = ALIGN(0x1000);
    __kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame)
        *(.comment)
        *(.note .note.*)
    }
}
