//! x86-64 GDT, TSS, IDT and interrupt entry stubs.

use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

const KERNEL_CODE: u16 = 0x08;
const TSS_SELECTOR: u16 = 0x18;

static APIC_SUPPORTED: AtomicBool = AtomicBool::new(false);

/// Whether CPUID advertised a local APIC before [`init`] disabled it.  QEMU
/// clears the CPUID APIC bit when `IA32_APIC_BASE` is disabled, so the answer
/// must be captured first.
pub fn apic_supported() -> bool {
    APIC_SUPPORTED.load(Ordering::Relaxed)
}

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

impl Tss {
    const fn new() -> Self {
        Self {
            reserved0: 0,
            rsp0: 0,
            rsp1: 0,
            rsp2: 0,
            reserved1: 0,
            ist: [0; 7],
            reserved2: 0,
            reserved3: 0,
            iomap_base: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attributes: u8,
    offset_middle: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    const NULL: Self = Self {
        offset_low: 0,
        selector: 0,
        ist: 0,
        type_attributes: 0,
        offset_middle: 0,
        offset_high: 0,
        zero: 0,
    };

    fn new(handler: usize, selector: u16, ist: u8, attributes: u8) -> Self {
        Self {
            offset_low: handler as u16,
            selector,
            ist,
            type_attributes: attributes,
            offset_middle: (handler >> 16) as u16,
            offset_high: (handler >> 32) as u32,
            zero: 0,
        }
    }
}

#[repr(C, packed)]
struct TablePointer {
    limit: u16,
    base: u64,
}

#[repr(C)]
pub struct InterruptFrame {
    rax: u64,
    rbx: u64,
    rcx: u64,
    rdx: u64,
    rsi: u64,
    rdi: u64,
    rbp: u64,
    r8: u64,
    r9: u64,
    r10: u64,
    r11: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

#[repr(align(16))]
struct Stack([u8; 16 * 1024]);

static mut TSS: Tss = Tss::new();
static mut TSS_STACK: Stack = Stack([0; 16 * 1024]);
static mut DOUBLE_FAULT_STACK: Stack = Stack([0; 16 * 1024]);
static mut GDT: [u64; 7] = [0; 7];
static mut IDT: [IdtEntry; 256] = [IdtEntry::NULL; 256];

unsafe extern "C" {
    static ISR_TABLE: [unsafe extern "C" fn(); 48];
    fn isr_default();
    fn isr128();
    fn load_gdt(pointer: *const TablePointer);
    fn load_idt(pointer: *const TablePointer);
    fn load_tss(selector: u16);
}

/// Pointer to the TSS so the scheduler can update the ring-0 stack.
pub(crate) fn set_kernel_stack(stack_top: u64) {
    unsafe {
        let tss = ptr::addr_of_mut!(TSS);
        (*tss).rsp0 = stack_top;
    }
}

/// Whether the saved frame interrupted ring 3.
pub(crate) fn frame_from_user(frame_address: usize) -> bool {
    let frame = unsafe { &*(frame_address as *const InterruptFrame) };
    frame.cs & 3 == 3
}

/// Faulting linear address for a page fault (CR2).
pub(crate) fn fault_address() -> u64 {
    let value: u64;
    unsafe {
        core::arch::asm!("mov {}, cr2", out(reg) value, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Dispatch a system call from the saved interrupt frame.
pub(crate) fn on_syscall(frame_address: usize) {
    let frame = unsafe { &mut *(frame_address as *mut InterruptFrame) };
    let from_user = frame.cs & 3 == 3;
    let result = crate::user::syscall(
        frame.rax,
        frame.rdi,
        frame.rsi,
        frame.rdx,
        frame_address,
        from_user,
    );
    frame.rax = result as u64;
}

fn descriptor(base: u64, limit: u32, access: u8, flags: u8) -> u64 {
    let limit_low = (limit & 0xFFFF) as u64;
    (limit_low)
        | ((base & 0xFFFF) << 16)
        | (((base >> 16) & 0xFF) << 32)
        | ((access as u64) << 40)
        | (((limit >> 16) as u64 & 0x0F) << 48)
        | (((flags as u64) & 0x0F) << 52)
        | (((base >> 24) & 0xFF) << 56)
}

unsafe fn disable_local_apic() {
    const IA32_APIC_BASE: u32 = 0x1B;

    let leaf = core::arch::x86_64::__cpuid_count(1, 0);
    APIC_SUPPORTED.store(leaf.edx & (1 << 9) != 0, Ordering::Relaxed);

    let low: u32;
    let high: u32;
    core::arch::asm!(
        "rdmsr",
        in("ecx") IA32_APIC_BASE,
        out("eax") low,
        out("edx") high,
        options(nomem, nostack)
    );
    let mut value = ((high as u64) << 32) | low as u64;
    value &= !(1u64 << 10); // x2APIC enable
    value &= !(1u64 << 11); // global APIC enable
    core::arch::asm!(
        "wrmsr",
        in("ecx") IA32_APIC_BASE,
        in("eax") value as u32,
        in("edx") (value >> 32) as u32,
        options(nomem, nostack)
    );
}

pub unsafe fn init() {
    // Phase 2 uses the legacy 8259 pair; make sure Limine's local APIC cannot
    // intercept the PIC's INTR line.
    disable_local_apic();

    let stack_top = ptr::addr_of_mut!(TSS_STACK.0) as usize + 16 * 1024;
    let ist_top = ptr::addr_of_mut!(DOUBLE_FAULT_STACK.0) as usize + 16 * 1024;
    let tss = ptr::addr_of_mut!(TSS);
    (*tss).rsp0 = stack_top as u64;
    (*tss).ist[0] = ist_top as u64;
    (*tss).iomap_base = size_of::<Tss>() as u16;

    let gdt = ptr::addr_of_mut!(GDT);
    (*gdt)[0] = 0;
    (*gdt)[1] = descriptor(0, 0x000F_FFFF, 0x9A, 0xA); // 64-bit code
    (*gdt)[2] = descriptor(0, 0x000F_FFFF, 0x92, 0xC); // data
    let tss_low = descriptor(
        tss as u64,
        (size_of::<Tss>() - 1) as u32,
        0x89,
        0x0,
    );
    (*gdt)[3] = tss_low;
    (*gdt)[4] = (tss as u64) >> 32; // upper half of the TSS base address
    (*gdt)[5] = descriptor(0, 0x000F_FFFF, 0xFA, 0xA); // ring-3 64-bit code (0x2B)
    (*gdt)[6] = descriptor(0, 0x000F_FFFF, 0xF2, 0xC); // ring-3 data (0x33)

    let gdt_pointer = TablePointer {
        limit: (size_of::<[u64; 7]>() - 1) as u16,
        base: gdt as u64,
    };
    load_gdt(&gdt_pointer);
    load_tss(TSS_SELECTOR);

    let idt = ptr::addr_of_mut!(IDT);
    for entry in (*idt).iter_mut() {
        *entry = IdtEntry::new(isr_default as *const () as usize, KERNEL_CODE, 0, 0x8E);
    }
    let handlers = &ISR_TABLE;
    for (index, handler) in handlers.iter().enumerate() {
        (*idt)[index] = IdtEntry::new(*handler as usize, KERNEL_CODE, 0, 0x8E);
    }
    // #DF runs on IST1 so a broken kernel stack cannot escalate to a triple fault.
    (*idt)[8] = IdtEntry::new(ISR_TABLE[8] as *const () as usize, KERNEL_CODE, 1, 0x8E);
    // System-call gate: present, DPL 3, 64-bit interrupt gate (clears IF).
    (*idt)[0x80] = IdtEntry::new(isr128 as *const () as usize, KERNEL_CODE, 0, 0xEE);

    let idt_pointer = TablePointer {
        limit: (size_of::<[IdtEntry; 256]>() - 1) as u16,
        base: idt as u64,
    };
    load_idt(&idt_pointer);
}

#[no_mangle]
extern "C" fn isr_dispatch_c(frame: *mut InterruptFrame) {
    let vector = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).vector)) as u32 };
    let error = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).error)) as u32 };
    let rip = unsafe { ptr::read_volatile(ptr::addr_of!((*frame).rip)) };
    super::dispatch(frame as usize, vector, error, rip);
}

core::arch::global_asm!(
    r#"
    .section .text
    .macro ISR_NO_ERR num
    .global isr\num
    isr\num:
        push 0
        push \num
        jmp isr_common
    .endm

    .macro ISR_ERR num
    .global isr\num
    isr\num:
        push \num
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
        push 0
        push 255
        jmp isr_common

    isr_common:
        push r15
        push r14
        push r13
        push r12
        push r11
        push r10
        push r9
        push r8
        push rbp
        push rdi
        push rsi
        push rdx
        push rcx
        push rbx
        push rax

        mov rdi, rsp
        mov rbp, rsp
        and rsp, -16
        call isr_dispatch_c
        mov rsp, rbp

        /* A task switch publishes the incoming frame pointer. */
        mov rax, qword ptr [rip + NANO_NEXT_STACK]
        test rax, rax
        jz 2f
        mov rsp, rax
        mov qword ptr [rip + NANO_NEXT_STACK], 0
    2:

        pop rax
        pop rbx
        pop rcx
        pop rdx
        pop rsi
        pop rdi
        pop rbp
        pop r8
        pop r9
        pop r10
        pop r11
        pop r12
        pop r13
        pop r14
        pop r15
        add rsp, 16
        iretq

    .global nano_task_entry_stub
nano_task_entry_stub:
        and rsp, -16
        call nano_task_bootstrap
        ud2

    .global load_gdt
    load_gdt:
        lgdt [rdi]
        push 0x08
        lea rax, [rip + 1f]
        push rax
        retfq
    1:
        mov ax, 0x10
        mov ds, ax
        mov es, ax
        mov fs, ax
        mov gs, ax
        mov ss, ax
        ret

    .global load_idt
    load_idt:
        lidt [rdi]
        ret

    .global load_tss
    load_tss:
        mov ax, di
        ltr ax
        ret

    .section .rodata
    .align 8
    .global ISR_TABLE
    ISR_TABLE:
        .quad isr0, isr1, isr2, isr3, isr4, isr5, isr6, isr7
        .quad isr8, isr9, isr10, isr11, isr12, isr13, isr14, isr15
        .quad isr16, isr17, isr18, isr19, isr20, isr21, isr22, isr23
        .quad isr24, isr25, isr26, isr27, isr28, isr29, isr30, isr31
        .quad isr32, isr33, isr34, isr35, isr36, isr37, isr38, isr39
        .quad isr40, isr41, isr42, isr43, isr44, isr45, isr46, isr47
    "#
);
