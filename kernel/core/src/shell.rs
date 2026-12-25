//! Minimal serial command shell shared by both kernels.

use crate::interrupts;
use crate::{console, print, println, test_exit, VERSION};

pub struct Hooks {
    pub cpu: fn(),
    pub memory: fn(),
    pub frames: fn(),
    pub allocate: fn(usize),
    pub selftest: fn() -> bool,
}

pub fn run(hooks: &Hooks) -> ! {
    let mut line = [0u8; 128];
    loop {
        print!("nano> ");
        let length = console::read_line(&mut line);
        let Ok(text) = core::str::from_utf8(&line[..length]) else {
            println!("  Invalid UTF-8 input.");
            continue;
        };

        let mut words = text.split_ascii_whitespace();
        let command = words.next().unwrap_or("");
        match command {
            "" => {}
            "help" | "?" => print_help(),
            "info" => print_info(),
            "cpu" => (hooks.cpu)(),
            "mem" => (hooks.memory)(),
            "frames" => (hooks.frames)(),
            "paging" => crate::paging::print_status(),
            "heap" => crate::heap::print_stats(),
            "tasks" => crate::task::print_tasks(),
            "display" => console::print_display_status(),
            "keyboard" => {
                if words.next() == Some("clear") {
                    crate::keyboard::clear();
                    crate::keyboard::clear_diagnostics();
                    println!("  Keyboard: buffers and counters cleared");
                } else {
                    crate::keyboard::print_status();
                }
            }
            "input" => {
                crate::input::print_status();
                let (received, dropped) = console::rx_counters();
                println!(
                    "  COM1 ring   : {} bytes received by IRQ4, {} dropped",
                    received, dropped
                );
                let tx = console::tx_stats();
                println!(
                    "  COM1 TX     : {} queued, {} sent by THRE IRQ, {} polled, {} THRE interrupts, {} pending, high water {}",
                    tx.queued,
                    tx.sent_irq,
                    tx.sent_polled,
                    tx.irqs,
                    tx.pending,
                    tx.high_water
                );
            }
            "mouse" => {
                crate::mouse::print_status();
                #[cfg(target_arch = "x86_64")]
                crate::desktop::print_pointer_status();
                #[cfg(target_arch = "x86")]
                println!("  GUI pointer : not available on the Legacy edition (VGA text)");
            }
            "clock" | "date" | "time" => {
                crate::rtc::print_status();
                let ticks = interrupts::ticks();
                let hz = interrupts::frequency_hz();
                println!(
                    "  Uptime      : {}.{:02} s ({} ticks at {} Hz)",
                    ticks / hz,
                    (ticks % hz) * 100 / hz,
                    ticks,
                    hz
                );
            }
            "ramfs" => crate::ramfs::print_status(),
            "tmpfs" => match words.next() {
                None | Some("status") => crate::tmpfs::print_status(),
                Some("write") => {
                    let path = words.next();
                    let content = words.next().unwrap_or("");
                    if path.is_none() || words.next().is_some() {
                        println!("  Usage: tmpfs write PATH TEXT (single word)");
                    } else if let Some(path) = path {
                        if let Some(handle) = crate::tmpfs::create_file(path) {
                            let bytes = content.as_bytes();
                            if bytes.is_empty() {
                                println!("  tmpfs file created: {} (0 bytes)", path);
                            } else if crate::tmpfs::write_at(handle, 0, bytes) == Some(bytes.len()) {
                                println!("  tmpfs file written: {} ({} bytes)", path, bytes.len());
                            } else {
                                println!("  tmpfs write failed: {}", path);
                            }
                        } else {
                            println!("  tmpfs create failed: {} (exists, parent missing or read-only)", path);
                        }
                    }
                }
                Some("read") => {
                    let path = words.next();
                    if path.is_none() || words.next().is_some() {
                        println!("  Usage: tmpfs read PATH");
                    } else if let Some(path) = path {
                        if let Some(handle) = crate::tmpfs::find_file(path) {
                            let data = crate::tmpfs::bytes(handle).unwrap_or(&[]);
                            match core::str::from_utf8(data) {
                                Ok(text) => println!("  tmpfs {} ({} bytes): {}", path, data.len(), text),
                                Err(_) => println!("  tmpfs {} ({} bytes): <binary>", path, data.len()),
                            }
                        } else {
                            println!("  tmpfs file not found: {}", path);
                        }
                    }
                }
                Some("rm") | Some("unlink") => {
                    let path = words.next();
                    if path.is_none() || words.next().is_some() {
                        println!("  Usage: tmpfs rm PATH");
                    } else if let Some(path) = path {
                        if crate::tmpfs::unlink(path) {
                            println!("  tmpfs file removed: {}", path);
                        } else {
                            println!("  tmpfs remove failed: {}", path);
                        }
                    }
                }
                _ => println!("  Usage: tmpfs [status|write PATH TEXT|read PATH|rm PATH]"),
            },
            "mounts" | "mount" => crate::tmpfs::print_mounts(),
            "hw" => crate::modules::print_hardware(),
            "modules" => crate::modules::print_modules(),
            "module" => crate::modules::command(words),
            "install" => crate::installer::command(words),
            #[cfg(target_arch = "x86_64")]
            "run" => crate::packages::run(words),
            "store" if !crate::modules::active("core.store") => {
                println!("  Store       : module core.store is not active (see 'modules')");
            }
            "store" => match words.next() {
                None | Some("status") => crate::store::print_status(),
                Some("list") => crate::store::print_list(),
                Some("format") => match crate::store::format() {
                    Ok(()) => println!("  Store formatted: 8 slots x 320 sectors, primary and backup superblocks written"),
                    Err(error) => println!("  Store format failed: {}", error.text()),
                },
                Some("save") => {
                    let name = words.next();
                    if name.is_none() || words.next().is_some() {
                        println!("  Usage: store save NAME");
                    } else if let Some(name) = name {
                        match crate::store::save(name) {
                            Ok(saved) => println!(
                                "  Snapshot '{}' saved: {} bytes, CRC32 {:#010x}, slot {}",
                                name, saved.length, saved.crc, saved.slot
                            ),
                            Err(error) => println!("  Store save '{}' failed: {}", name, error.text()),
                        }
                    }
                }
                Some("load") => {
                    let name = words.next();
                    if name.is_none() || words.next().is_some() {
                        println!("  Usage: store load NAME");
                    } else if let Some(name) = name {
                        match crate::store::load(name) {
                            Ok(loaded) => println!(
                                "  Snapshot '{}' loaded from slot {}: {} bytes, CRC32 {:#010x}; live tmpfs replaced",
                                name, loaded.slot, loaded.length, loaded.crc
                            ),
                            Err(error) => println!("  Store load '{}' failed: {}", name, error.text()),
                        }
                    }
                }
                Some("verify") => {
                    let name = words.next();
                    if name.is_none() || words.next().is_some() {
                        println!("  Usage: store verify NAME");
                    } else if let Some(name) = name {
                        match crate::store::verify(name) {
                            Ok(verified) => println!(
                                "  Snapshot '{}' verified: slot {}, {} bytes, CRC32 {:#010x}, saved {}",
                                name, verified.slot, verified.length, verified.crc, verified.saved_at
                            ),
                            Err(error) => println!("  Store verify '{}' failed: {}", name, error.text()),
                        }
                    }
                }
                Some("delete") | Some("rm") => {
                    let name = words.next();
                    if name.is_none() || words.next().is_some() {
                        println!("  Usage: store delete NAME");
                    } else if let Some(name) = name {
                        match crate::store::delete(name) {
                            Ok(slot) => println!("  Snapshot '{}' deleted from slot {}", name, slot),
                            Err(error) => println!("  Store delete '{}' failed: {}", name, error.text()),
                        }
                    }
                }
                _ => println!("  Usage: store [status|list|format|save NAME|load NAME|verify NAME|delete NAME]"),
            },
            "snapshot" => match words.next() {
                None | Some("status") => {
                    let snapshot = crate::tmpfs::snapshot_stats();
                    println!(
                        "  Snapshot    : {} ({} bytes), {} saved, {} restored, {} discarded; in-memory only",
                        if snapshot.saved { "present" } else { "none" },
                        snapshot.length,
                        snapshot.saves,
                        snapshot.restores,
                        snapshot.discards
                    );
                }
                Some("save") => match crate::tmpfs::snapshot_save() {
                    Some(length) => println!("  Snapshot saved: {} bytes serialized to kernel heap", length),
                    None => println!("  Snapshot save failed (empty/invalid tree or snapshot too large)"),
                },
                Some("restore") => {
                    if crate::tmpfs::snapshot_restore() {
                        println!("  Snapshot restored: live tmpfs tree replaced");
                    } else {
                        println!("  Snapshot restore failed (no snapshot or open tmpfs descriptors)");
                    }
                }
                Some("discard") => {
                    if crate::tmpfs::snapshot_discard() {
                        println!("  Snapshot discarded");
                    } else {
                        println!("  No snapshot to discard");
                    }
                }
                _ => println!("  Usage: snapshot [status|save|restore|discard]"),
            },
            "user" => {
                crate::user::print_status();
                crate::user::run_demo("user");
            }
            "uptime" => {
                let ticks = interrupts::ticks();
                let hz = interrupts::frequency_hz();
                println!(
                    "  Uptime      : {}.{:02} s ({} ticks at {} Hz)",
                    ticks / hz,
                    (ticks % hz) * 100 / hz,
                    ticks,
                    hz
                );
                println!("  Tick source : {}", interrupts::timer_name());
            }
            "gui" => {
                #[cfg(target_arch = "x86_64")]
                {
                    crate::desktop::refresh();
                    crate::desktop::print_status();
                }
                #[cfg(not(target_arch = "x86_64"))]
                {
                    println!("  GUI         : not available on the Legacy edition (VGA text)");
                }
            }
            "sleep" => {
                let count = words
                    .next()
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(5);
                if count == 0 {
                    println!("  Usage: sleep [1..1000]");
                } else {
                    let before = interrupts::ticks();
                    let woke = crate::task::sleep_ticks(count);
                    let elapsed = interrupts::ticks().wrapping_sub(before);
                    println!(
                        "  Slept: {} ticks requested, {} observed, {}",
                        count,
                        elapsed,
                        if woke { "awake" } else { "timeout" }
                    );
                }
            }
            "yield" => {
                let before = interrupts::ticks();
                let switches = crate::task::switch_count();
                let yielded = crate::task::yield_now();
                println!(
                    "  Yielded: {} ticks, {} context switches, task {}, {}",
                    interrupts::ticks().wrapping_sub(before),
                    crate::task::switch_count().wrapping_sub(switches),
                    crate::task::current_name(),
                    if yielded { "switched" } else { "no switch" }
                );
            }
            "ticks" => {
                let ticks = interrupts::ticks();
                let hz = interrupts::frequency_hz();
                println!("  Ticks: {} at {} Hz ({} s)", ticks, hz, ticks / hz);
            }
            "alloc" => {
                let count = words
                    .next()
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(4);
                if count == 0 || count > 64 {
                    println!("  Usage: alloc [1..64]");
                } else {
                    (hooks.allocate)(count);
                }
            }
            "selftest" => {
                if (hooks.selftest)() {
                    println!("PHASE30 SELFTEST PASS");
                } else {
                    println!("PHASE30 SELFTEST FAIL");
                }
            }
            "exit" | "quit" | "halt" => {
                println!("Halting. A headless QEMU run exits with code 33.");
                test_exit(0x10);
            }
            _ => println!("Unknown command '{}'. Type 'help'.", command),
        }
    }
}

fn print_help() {
    println!("Commands:");
    println!("  help      show this list");
    println!("  info      kernel and build information");
    println!("  cpu       CPUID vendor, model and feature flags");
    println!("  hw        detected PCI and platform devices and their drivers");
    println!("  modules   module catalog with installed and active state");
    println!("  module    'module info|install|remove|start|stop NAME'");
    println!("  install   'install disk erase|update' from the installer medium, 'install status|rollback'");
    println!("  mem       physical memory map totals");
    println!("  frames    frame allocator statistics");
    println!("  paging    page-table mode and active address space");
    println!("  heap      kernel heap usage and request counts");
    println!("  tasks     kernel task table and scheduler state");
    println!("  display   text display (framebuffer or VGA) status");
    println!("  keyboard  PS/2 keyboard controller, typed key events and modifiers");
    println!("  input     merged input stream, wait queue and COM1 RX/TX ring counters");
    println!("  mouse     PS/2 mouse counters, GUI pointer, focus, clicks, key routes and editing");
    println!("  clock     resynced boot wall clock, correlated 64-bit/millisecond time and uptime");
    println!("  ramfs     read-only embedded initrd catalog (three ELFs and two text files)");
    println!("  tmpfs     heap-backed RAM overlay on the initrd; also 'tmpfs write|read|rm' for one-word files");
    println!("  mounts    mount policy table (type, rw/ro, exec/noexec, owner and creation modes)");
    println!("  snapshot  tmpfs snapshot status or 'snapshot save|restore|discard' (in-memory)");
    println!("  store     persistent named snapshots on an ATA PIO disk (status, list, format, save/load/verify/delete NAME)");
    println!("  user      run the embedded ring-3 ELFs (three initrd programs, argv/env, spawnv, tmpfs files, shared descriptors, heap allocator, protection checks)");
    println!("  uptime    seconds since boot and the active tick source");
    println!("  gui       refresh windows/pointer and print compositor state");
    println!("  ticks     timer tick counter and frequency");
    println!("  sleep [n] block this task for n ticks (default 5)");
    println!("  yield     give the CPU to another task for one tick");
    println!("  alloc [n] allocate, report and free n frames (1..64)");
    println!("  selftest  run timer, memory, wait/mutex, PID, input, display, user, protection, initrd, tmpfs mounts/policy/metadata, snapshot, process runtime, persistent disk store, shared descriptor, fork/exec, pipe/pipe2/resizable rings, poll/select and pooled epoll/pselect/ppoll/epoll_pwait readiness checks");
    println!("  exit      stop the kernel (QEMU exit code 33 when headless)");
}

fn print_info() {
    println!("  Nano OS  : {}", VERSION);
    println!(
        "  Build    : {} / {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "  Target   : {}",
        if cfg!(target_arch = "x86_64") {
            "x86-64"
        } else {
            "i686"
        }
    );
    println!(
        "  Timer    : {} Hz, {} ticks",
        interrupts::frequency_hz(),
        interrupts::ticks()
    );
    println!(
        "  Display  : {}",
        if cfg!(target_arch = "x86_64") {
            "linear framebuffer window manager"
        } else {
            "VGA text mirror"
        }
    );
    println!(
        "  Input    : COM1 IRQ4 RX/TX + PS/2 keyboard IRQ1 (typed events) + PS/2 mouse IRQ12, wait queues"
    );
    println!(
        "  Sync     : spinlocks, FIFO wait queues with timeouts, sleeping mutex with lock_timeout, per-task exit queues"
    );
    println!(
        "  User     : ring 3 via iret, int 0x80 syscalls (argv/env startup stack, spawn/spawnv, tagged PID wait/wait_status/clock), per-process address spaces, W^X/rodata/NX pages, guard page, fault isolation"
    );
    println!(
        "  GUI      : 3 windows, focus/title highlight, save-under pointer, click dispatch, key line editing/routes"
    );
    println!(
        "  Clock    : CMOS RTC latched at boot, periodic resync, 64-bit monotonic + millisecond clock syscalls"
    );
    println!("  Task     : {}", crate::task::current_name());
}
