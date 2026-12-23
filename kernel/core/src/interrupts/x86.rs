//! i686 GDT, TSS, IDT and interrupt entry stubs.

use core::mem::size_of;
use core::ptr;

const KERNEL_CODE: u16 = 0x08;
const KERNEL_DATA: u16 = 0x10;
const TSS_SELECTOR: u16 = 0x18;

#[repr(C, packed)]
struct Tss {
    previous_task: u32,
    esp0: u32,
    ss0: u32,
    esp1: u32,
    ss1: u32,
    esp2: u32,
    ss2: u32,
    cr3: u32,
    eip: u32,
    eflags: u32,
    eax: u32,
    ecx: u32,
    edx: u32,
    ebx: u32,
    esp: u32,
    ebp: u32,
    esi: u32,
    edi: u32,
    es: u32,
    cs: u32,
    ss: u32,
    ds: u32,
    fs: u32,
    gs: u32,
    ldt: u32,
    trap: u16,
    iomap_base: u16,
}

impl Tss {
    const fn new() -> Self {
        Self {
            previous_task: 0,
            esp0: 0,
            ss0: 0,
            esp1: 0,
            ss1: 0,
            esp2: 0,
            ss2: 0,
            cr3: 0,
            eip: 0,
            eflags: 0,
            eax: 0,
            ecx: 0,
            edx: 0,
            ebx: 0,
            esp: 0,
            ebp: 0,
            esi: 0,
            edi: 0,
            es: 0,
            cs: 0,
            ss: 0,
            ds: 0,
            fs: 0,
            gs: 0,
            ldt: 0,
            trap: 0,
            iomap_base: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    zero: u8,
    type_attributes: u8,
    offset_high: u16,
}

impl IdtEntry {
    const NULL: Self = Self {
        offset_low: 0,
        selector: 0,
        zero: 0,
        type_attributes: 0,
        offset_high: 0,
    };

    fn new(handler: usize, selector: u16, attributes: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector,
            zero: 0,
            type_attributes: attributes,
            offset_high: (handler >> 16) as u16,
        }
    }
}

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u32,
}

#[repr(C)]
pub struct InterruptFrame {
    ds: u32,
    edi: u32,
    esi: u32,
    ebp: u32,
    esp: u32,
    ebx: u32,
    edx: u32,
    ecx: u32,
    eax: u32,
    vector: u32,
    error: u32,
    eip: u32,
    cs: u32,
    eflags: u32,
    useresp: u32,
    ss: u32,
}

#[repr(align(16))]
struct Stack([u8; 16 * 1024]);

static mut TSS: Tss = Tss::new();
static mut TSS_STACK: Stack = Stack([0; 16 * 1024]);
static mut GDT: [u64; 6] = [0; 6];
static mut IDT: [IdtEntry; 256] = [IdtEntry::NULL; 256];

unsafe extern "C" {
    static ISR_TABLE: [unsafe extern "C" fn(); 48];
    fn isr_default();
    fn isr128();
    fn load_gdt(pointer: *const TablePointer);
    fn load_idt(pointer: *const TablePointer);
    fn load_tss(selector: u16);
}

pub(crate) fn set_kernel_stack(stack_top: u64) {
    unsafe {
        let tss = ptr::addr_of_mut!(TSS);
        (*tss).esp0 = stack_top as u32;
        (*tss).ss0 = KERNEL_DATA as u32;
    }
}

/// Whether the saved frame interrupted ring 3.
pub(crate) fn frame_from_user(frame_address: usize) -> bool {
    let frame = unsafe { &*(frame_address as *const InterruptFrame) };
    frame.cs & 3 == 3
}

/// Faulting linear address for a page fault (CR2).
pub(crate) fn fault_address() -> u64 {
    let value: u32;
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value as u64
}

pub(crate) fn on_syscall(frame_address: usize) {
    let frame = unsafe { &mut *(frame_address as *mut InterruptFrame) };
    let from_user = frame.cs & 3 == 3;
    let result = crate::user::syscall(
        frame.eax as u64,
        frame.ebx as u64,
        frame.ecx as u64,
        frame.edx as u64,
        frame_address,
        from_user,
    );
    frame.eax = result as u32;
    // 64-bit results (e.g. clock_ms) return the high half in edx.
    frame.edx = (result >> 32) as u32;
}

fn descriptor(base: u32, limit: u32, access: u8, flags: u8) -> u64 {
    let limit_low = (limit & 0xFFFF) as u64;
    let base_low = (base & 0x00FF_FFFF) as u64;
    limit_low
        | ((base_low & 0xFFFF) << 16)
        | (((base_low >> 16) & 0xFF) << 32)
        | ((access as u64) << 40)
        | (((limit >> 16) as u64 & 0x0F) << 48)
        | (((flags as u64) & 0x0F) << 52)
        | ((((base >> 24) & 0xFF) as u64) << 56)
}

pub unsafe fn init() {
    let stack_top = ptr::addr_of_mut!(TSS_STACK.0) as usize + 16 * 1024;
    let tss = ptr::addr_of_mut!(TSS);
    (*tss).ss0 = KERNEL_DATA as u32;
    (*tss).esp0 = stack_top as u32;
    (*tss).iomap_base = size_of::<Tss>() as u16;

    let gdt = ptr::addr_of_mut!(GDT);
    (*gdt)[0] = 0;
    (*gdt)[1] = descriptor(0, 0x000F_FFFF, 0x9A, 0xC); // 32-bit code, 4 KiB granularity
    (*gdt)[2] = descriptor(0, 0x000F_FFFF, 0x92, 0xC); // 32-bit data
    (*gdt)[3] = descriptor(
        tss as u32,
        (size_of::<Tss>() - 1) as u32,
        0x89,
        0x0,
    );
    (*gdt)[4] = descriptor(0, 0x000F_FFFF, 0xFA, 0xC); // ring-3 32-bit code (0x23)
    (*gdt)[5] = descriptor(0, 0x000F_FFFF, 0xF2, 0xC); // ring-3 data (0x2B)

    let gdt_pointer = TablePointer {
        limit: (size_of::<[u64; 6]>() - 1) as u16,
        base: gdt as u32,
    };
    load_gdt(&gdt_pointer);
    load_tss(TSS_SELECTOR);

    let idt = ptr::addr_of_mut!(IDT);
    for entry in (*idt).iter_mut() {
        *entry = IdtEntry::new(isr_default as *const () as usize, KERNEL_CODE, 0x8E);
    }
    let handlers = &ISR_TABLE;
    for (index, handler) in handlers.iter().enumerate() {
        (*idt)[index] = IdtEntry::new(*handler as usize, KERNEL_CODE, 0x8E);
    }
    // System-call gate: present, DPL 3, 32-bit interrupt gate.
    (*idt)[0x80] = IdtEntry::new(isr128 as *const () as usize, KERNEL_CODE, 0xEE);

    let idt_pointer = TablePointer {
        limit: (size_of::<[IdtEntry; 256]>() - 1) as u16,
        base: idt as u32,
    };
    load_idt(&idt_pointer);
}

#[no_mangle]
extern "C" fn isr_dispatch_c(frame: *mut InterruptFrame) {
    let vector = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).vector)) };
    let error = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).error)) };
    let eip = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).eip)) };
    super::dispatch(frame as usize, vector, error, eip as u64);
}

core::arch::global_asm!(
    r#"
    .section .text
    .macro ISR_NO_ERR num
    .global isr\num
    isr\num:
        pushl $0
        pushl $\num
        jmp isr_common
    .endm

    .macro ISR_ERR num
    .global isr\num
    isr\num:
        pushl $\num
        jmp isr_common
    .endm

    ISR_NO_ERR 0
    ISR_NO_ERR 1
    ISR_NO_ERR 2
    ISR_NO_ERR 3
    ISR_NO_ERR 4
    ISR_NO_ERR 5
    ISR_NO_ERR 6
    ISR_NO_ERR 7
    ISR_ERR    8
    ISR_NO_ERR 9
    ISR_ERR    10
    ISR_ERR    11
    ISR_ERR    12
    ISR_ERR    13
    ISR_ERR    14
    ISR_NO_ERR 15
    ISR_NO_ERR 16
    ISR_ERR    17
    ISR_NO_ERR 18
    ISR_NO_ERR 19
    ISR_NO_ERR 20
    ISR_ERR    21
    ISR_NO_ERR 22
    ISR_NO_ERR 23
    ISR_NO_ERR 24
    ISR_NO_ERR 25
    ISR_NO_ERR 26
    ISR_NO_ERR 27
    ISR_NO_ERR 28
    ISR_NO_ERR 29
    ISR_NO_ERR 30
    ISR_NO_ERR 31
    ISR_NO_ERR 32
    ISR_NO_ERR 33
    ISR_NO_ERR 34
    ISR_NO_ERR 35
    ISR_NO_ERR 36
    ISR_NO_ERR 37
    ISR_NO_ERR 38
    ISR_NO_ERR 39
    ISR_NO_ERR 40
    ISR_NO_ERR 41
    ISR_NO_ERR 42
    ISR_NO_ERR 43
    ISR_NO_ERR 44
    ISR_NO_ERR 45
    ISR_NO_ERR 46
    ISR_NO_ERR 47
    ISR_NO_ERR 128

    .global isr_default
    isr_default:
        pushl $0
        pushl $255
        jmp isr_common

    isr_common:
        pusha
        movw %ds, %ax
        pushl %eax

        movw $0x10, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs

        movl %esp, %ebp
        andl $-16, %esp
        subl $16, %esp
        movl %ebp, (%esp)
        call isr_dispatch_c
        movl %ebp, %esp

        /* A task switch publishes the incoming frame pointer. */
        movl NANO_NEXT_STACK, %eax
        testl %eax, %eax
        jz 2f
        movl %eax, %esp
        movl $0, NANO_NEXT_STACK
    2:

        popl %eax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs

        popa
        addl $8, %esp
        iret

    .global nano_task_entry_stub
nano_task_entry_stub:
        andl $-16, %esp
        call nano_task_bootstrap
        ud2

    .global load_gdt
    load_gdt:
        movl 4(%esp), %eax
        lgdt (%eax)
        movw $0x10, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        ljmp $0x08, $1f
    1:
        ret

    .global load_idt
    load_idt:
        movl 4(%esp), %eax
        lidt (%eax)
        ret

    .global load_tss
    load_tss:
        movw 4(%esp), %ax
        ltr %ax
        ret

    .section .rodata
    .align 4
    .global ISR_TABLE
    ISR_TABLE:
        .long isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7
        .long isr8, isr9, isr10, isr11, isr12, isr13, isr14, isr15
        .long isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23
        .long isr24, isr25, isr26, isr27, isr28, isr29, isr30, isr31
        .long isr32, isr33, isr34, isr35, isr36, isr37, isr38, isr39
        .long isr40, isr41, isr42, isr43, isr44, isr45, isr46, isr47
    "#,
    options(att_syntax)
);
