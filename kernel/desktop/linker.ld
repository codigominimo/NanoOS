/* A loadable Nano OS module: position independent, linked at zero.  Code
 * first and page aligned so the loader can map it read-only; then data. */
ENTRY(nmod_entry)

SECTIONS
{
    . = 0;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) }

    . = ALIGN(0x1000);
    .rodata : { *(.rodata .rodata.*) }
    .data : { *(.data .data.*) *(.data.rel.ro .data.rel.ro.*) *(.got .got.*) }
    .rela.dyn : { *(.rela .rela.*) }
    .bss : { *(.bss .bss.*) *(COMMON) }

    /DISCARD/ : { *(.eh_frame .comment .note .note.* .dynamic .dynsym .dynstr .hash .gnu.hash .interp) }
}
