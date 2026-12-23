/* Nano OS Legacy (i686) linker script.
 *
 * The kernel is loaded by a Multiboot2 loader at 1 MiB.  The header must be
 * present in the first 32 KiB of the file, so it is the first allocated
 * section after the ELF headers.  A 16 KiB stack lives at the end of .bss.
 */
ENTRY(_start)

SECTIONS
{
    . = 0x00100000;
    __kernel_start = .;

    .multiboot_header : ALIGN(8)
    {
        KEEP(*(.multiboot_header))
    }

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
