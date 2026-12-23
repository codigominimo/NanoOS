# Nano OS - Phase 7 report

## 1. Objective

Phase 7 turned keyboard and mouse input into typed events routed to a visible
GUI, made ring-3 CPU faults recoverable, and anchored the wall clock at boot:

- Decode PS/2 keyboard scancodes into typed key events (make/release, extended,
  repeat, modifiers and character) and keep them in a waitable queue.
- Consume the existing PS/2 mouse queue into a drawn save-under pointer,
  window hit-testing, click/focus dispatch and a focused title-bar highlight.
- Terminate only the faulting ring-3 task on a CPU exception instead of halting
  the kernel, record diagnostics, publish a negative exit status and let the
  system continue.
- Latch the CMOS RTC once at boot together with the monotonic tick count and
  expose a correlated wall clock.
- Bump the system to 0.7.0, add the `[15/15]` self-test check, update the shell
  diagnostics and the acceptance matrix.

The two targets and boot paths remain independent:

| Image | Architecture | Firmware / boot protocol |
| --- | --- | --- |
| `NanoOS-Legacy.iso` | i686 | BIOS / Multiboot2 (Limine 12.11.3) |
| `NanoOS-Modern.iso` | x86-64 | BIOS and UEFI x64 / Limine protocol (revision 6) |

## 2. What was implemented

### 2.1 Typed keyboard events and repeat

- `kernel/core/src/keyboard.rs` now defines `KeyEvent`:

  | Field | Meaning |
  | --- | --- |
  | `code` | Scan-code set-1 code (`byte & 0x7F`) |
  | `extended` | Set for `0xE0`-prefixed keys |
  | `pressed` | `true` for make, `false` for release |
  | `repeat` | `true` for a make code repeated without an intervening release |
  | `character` | ASCII character for printable makes, else `None` |
  | `shift` / `ctrl` / `alt` / `caps` | Modifier snapshot applied to the event |

- `Decoder` now tracks the most recently held key (`held: Option<(u8, bool)>`)
  to flag repeat. Shift, ctrl and alt are derived from make/release of their
  make codes; caps toggles on make. `KeyEvent::modifier()` reports whether any
  modifier is active.
- Decoded events are pushed into a private 64-entry event queue alongside the
  existing 64-entry character ring. `try_read_event()`, `event_stats()` and
  `clear_diagnostics()` expose the queue and counters (`KeyEvent` makes,
  releases, queued, dropped).
- The `keyboard` self-test now checks repeat detection on a private decoder and
  the event queue round-trip in addition to scan-code decoding, modifiers and
  the character ring.
- **Shared-port fix:** the 8042 data port `0x60` is shared with the PS/2 mouse.
  `keyboard::on_irq` (used by IRQ1 and the timer poll) now stops when status bit
  5 (`AUX_DATA`) is set, leaving mouse bytes for the mouse handler. Without this
  check, a mouse movement byte such as `0x08` could be decoded as scancode
  `0x08` and injected as the character `'7'` into the shell line editor.

### 2.2 GUI pointer, clicks and focus

- `kernel/core/src/framebuffer.rs` gained a pointer state:

  ```text
  x, y, visible, drawn, focus, last_buttons,
  clicks_total, clicks[3], mouse_events, moves, key_events, last_key
  ```

- An 11x16 arrow shape is drawn with a white fill and dark outline. The pixels
  under every set shape cell are saved before drawing and restored by
  `pointer_erase`; `put` (console output) and `refresh` erase the pointer before
  repainting and redraw it afterwards. All screen repaint paths are serialised
  by the existing `DRAW_LOCK` spinlock.
- `framebuffer::poll_input` drains `mouse::try_read()` and
  `keyboard::try_read_event()`:
  - Mouse deltas move the pointer, clamped to the screen; PS/2 positive `dy`
    is inverted for screen coordinates.
  - A rising left-button edge calls `click_at`: the topmost window containing
    the pointer receives a click, click counters increment and focus moves to
    it.
  - `Alt+Left` / `Alt+Right` (extended codes `0x4B` / `0x4D`, non-repeat) cycle
    focus across the three windows.
  - Focus changes repaint the old and new title bars; the focused title bar
    uses a brighter background and text colour.
- On Modern the GUI task was changed from a 10-tick refresh loop into:
  `sleep 1 tick`, `framebuffer::poll_input()`, and `refresh()` every tenth
  iteration. Without a framebuffer (Legacy, or Modern with no Limine
  framebuffer) `input::poll_devices` drains both event queues each timer tick so
  interrupts cannot overflow them.
- `framebuffer::print_pointer_status` (called by `display`, `gui` and the
  `mouse` command on Modern) prints pointer position, visibility, focused window
  title, event/move counts, per-window click counts, last buttons and the last
  routed key.
- The `display windows` self-test now also synthesises a click inside another
  window and requires focus and click accounting to change, then restores the
  pointer state; the damage measurement disables interrupts across the two
  refreshes so the GUI task cannot alter counters mid-check.
- Legacy keeps VGA text output and has no pointer; `display`/`mouse` report that
  the GUI pointer is not available.

### 2.3 Ring-3 fault termination and diagnostics

- `interrupts/x86.rs` and `interrupts/x86_64.rs` add
  `frame_from_user(frame_address)`, reading the saved `cs` selector from the
  architecture-specific `InterruptFrame` and testing CPL bits (`cs & 3 == 3`).
- `interrupts::dispatch` handles vectors `0..=31` as follows: if the saved
  frame came from ring 3 and the current task is a user task, call
  `task::terminate_user_fault(vector, error, instruction_pointer)`, otherwise
  print the existing `[EXCEPTION]` banner and halt the machine as before.
- `task::terminate_user_fault`:
  - disables interrupts and switches CR3 to the kernel root (`0`),
  - marks the current task `Finished` with exit status `-(vector + 1)` (so a
    `#PF` vector 14 records `-15`, distinct from ordinary `exit(1)`),
  - increments `USER_FAULTS` and stores the last vector, error code, 64-bit
    faulting IP and status,
  - prints
    `[FAULT] ring-3 task '<name>' terminated: vector N error 0x... ip 0x..., exit status -S`,
  - wakes `EXIT_QUEUE` so `task::join` returns, then parks in `sti; hlt; cli`
    until the timer schedules the next task. It never returns to ring 3.
- `task::fault_stats()` and the `User faults` line in `user::print_status()`
  expose the recorded fault. `shell`'s `user` command prints them.
- A new syscall `SYS_FAULT_PROBE = 7` returns `1` only for a task spawned with
  `fault_test = true` (the fault self-test task) and `0` otherwise. The embedded
  program calls it near the end; the dedicated task then reads address 0 in
  ring 3. No second ELF was required.
- Kernel-mode exceptions still print the vector, error and IP and halt; the
  fault path is only entered for ring-3 frames.
- The page-fault error code differs by paging layout: on Modern address 0 is
  non-present (`error 0x4`, user bit set), while on Legacy address 0 is a
  present supervisor 2 MiB identity mapping (`error 0x5`, user bit set). The
  self-test only requires vector 14, the user-access bit (`error & 4`), the IP
  inside the user window, status `-15` and one recorded fault.

### 2.4 RTC boot latch and correlated clock

- `rtc::init()` is called by both kernels right after `interrupts::init()`. It
  reads a valid RTC timestamp and stores it with the current tick count
  (`BOOT_TIME`, `BOOT_TICKS`, `BOOT_LATCHED`).
- `boot_time()`, `boot_ticks()`, `is_latched()` and `correlated_now()` expose
  the latch. `correlated_now()` adds `(ticks - boot_ticks) / frequency_hz` to the
  latched timestamp using civil-date conversion.
- `rtc::print_status()` now prints three clocks: the latched boot time, the
  correlated current time, and a fresh direct CMOS RTC read, plus uptime.
- The RTC self-test requires a valid direct read, a present boot latch and a
  correlated time that is not earlier than the boot time.

### 2.5 Version, self-test and shell

- Version 0.7.0 updated in `Cargo.toml`, `nano-core` `VERSION`, both kernel
  banners, framebuffer header, Console window title (`Console - Nano Core
  0.7.0`) and the boot phase line:
  `Phase 7 - typed input, GUI pointer/focus and ring-3 fault isolation`.
  Both kernels print `Nano OS Phase 7 ready`.
- `selftest` grew from 14 to 15 checks; check 15 is `user fault handling`.
  Existing labels were renumbered `/14` to `/15` across the self-tests
  (paging, frames, heap, task, console, mouse, user, etc.).
- `shell` prints the new phase success string `PHASE7 SELFTEST PASS/FAIL`, and
  its help text now describes typed key events, GUI pointer/focus, latched clock
  and the updated `mouse`/`clock`/`selftest` descriptions.
- `input::poll_devices` drains typed-key and mouse queues when no framebuffer
  consumer exists (Legacy always, Modern without framebuffer).

## 3. Files touched

- Modified: `kernel/core/src/keyboard.rs`, `kernel/core/src/framebuffer.rs`,
  `kernel/core/src/interrupts/mod.rs`, `kernel/core/src/interrupts/x86.rs`,
  `kernel/core/src/interrupts/x86_64.rs`, `kernel/core/src/task/mod.rs`,
  `kernel/core/src/user.rs`, `kernel/core/src/rtc.rs`,
  `kernel/core/src/input.rs`, `kernel/core/src/shell.rs`,
  `kernel/core/src/selftest.rs`, `kernel/core/src/lib.rs`,
  `kernel/core/src/boot.rs`, `kernel/user/src/main.rs`,
  `kernel/legacy/src/main.rs`, `kernel/modern/src/main.rs`, `Cargo.toml`,
  `scripts/test.ps1`, `README.md`.
- Self-test numbering updated in `kernel/core/src/paging/x86.rs`,
  `kernel/core/src/paging/x86_64.rs`, `kernel/core/src/console.rs`,
  `kernel/core/src/frames.rs`, `kernel/core/src/heap.rs`,
  `kernel/core/src/mouse.rs` and `kernel/core/src/user.rs`.
- New: `docs/phase7-report.md`.
- Regenerated: both ISOs in `dist/` and the three `dist/serial-*.txt` logs.
  No change was needed in `scripts/build.ps1` or `scripts/run-qemu.ps1`.

## 4. Verification

### 4.1 Build and unit tests

`powershell -ExecutionPolicy Bypass -File scripts/build.ps1` completed and
produced both ISOs. The only Cargo message is the usual future-incompatibility
note for `core` built through `-Z build-std`.

`cargo test -p nano-image-builder --release` passed all 9 unit tests
(exit code 0).

### 4.2 Acceptance matrix

`powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild` ran six
QEMU cases and reported `=== All Phase 7 tests passed ===` (6/6):

| Case | Edition / firmware | Input under test | Result |
| --- | --- | --- | --- |
| 1 | Legacy / BIOS | COM1 command sequence | PASS, exit 33 |
| 2 | Modern / BIOS | COM1 command sequence | PASS, exit 33 |
| 3 | Modern / UEFI x64 | COM1 command sequence | PASS, exit 33 |
| 4 | Legacy / BIOS | PS/2 keyboard via monitor `sendkey` | PASS, exit 33 |
| 5 | Modern / BIOS | PS/2 keyboard via monitor `sendkey`, then `mouse` | PASS, exit 33 |
| 6 | Modern / BIOS | PS/2 mouse moves/click via monitor, then `mouse` | PASS, exit 33 |

The first three cases sent `selftest`, `display`, `keyboard`, `input`, `mouse`,
`clock`, `user`, `uptime`, `tasks`, `yield`, `sleep` and `exit`, and required all
fifteen self-test check lines, the `[FAULT]` line, `PHASE7 SELFTEST PASS`, the
embedded user program output, user/fault stats, `Boot wall`, `Correlated`,
`GUI pointer`/`GUI clicks` on Modern, the task table and no `SELFTEST FAIL`.

Additional repeated runs during verification:

- Modern/BIOS `selftest` three times in a single boot passed all 15 checks each
  time, confirming re-spawning and reaping the fault-test slot is repeatable.
- QEMU monitor mouse case (Modern/BIOS) was run four times in a row after the
  AUX-bit fix; all four boots showed `Pointer : dx 50 dy -20`, 4 packets, 4
  queue entries, 0 drops, 2 button changes, GUI pointer `690,420` visible,
  `4 mouse events (2 moves)` and `1 total (console 1, system 0, tasks 0)` click.

### 4.3 Self-test results

Both targets printed `PHASE7 SELFTEST PASS` with 15 checks. Representative
results from `dist/serial-*.txt`:

- Legacy / BIOS:
  - `[9/15] keyboard input : PASS (scancode decode, modifiers, repeat, 1
    make/release events, ring ok)`
  - `[10/15] display console : PASS (VGA text 80x25, cell ok)`
  - `[12/15] user mode : PASS (ring 3 ELF, int 0x80, exit 0, 9 writes, 6
    syscalls, 3 rejected, slept 20 ticks, reaped)`
  - `[13/15] mouse input : PASS (3-byte decode, buttons, overflow, queue ok)`
  - `[14/15] wall clock : PASS (2026-12-17 13:04:37 CMOS RTC, boot latch correlated)`
  - `[FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x5 ip
    0x2000035d, exit status -15`
  - `[15/15] user fault handling : PASS (ring-3 #PF vector 14, error 0x5, ip
    0x2000035d, status -15, user access, reaped)`
- Modern / BIOS:
  - `[10/15] display windows : PASS (1280x800 @ 32 bpp, 3 windows, 116x45
    console, 4 then 0 redraws, pixel ok, pointer/focus ok)`
  - `[FAULT] ring-3 task 'user-fault' terminated: vector 14 error 0x4 ip
    0x2000043b, exit status -15`
  - `[15/15] user fault handling : PASS (ring-3 #PF vector 14, error 0x4, ip
    0x2000043b, status -15, user access, reaped)`
- Modern / UEFI: same 15 checks with `Firmware : UEFI 64-bit`; the display check
  measured `7 then 0 redraws`.

The embedded program printed its own lines on both editions for the normal run
and the fault-test run; the fault-test run then printed
`[user] fault test: dereferencing address 0 in ring 3` before the `[FAULT]`
line.

### 4.4 Real keyboard and mouse routing proof

Case 5 typed `help<CR>` on the emulated PS/2 keyboard and then ran `mouse` on
Modern/BIOS. The serial log showed the shell echoed and executed the command
(`nano> help`, `Commands:`), and the GUI had consumed ten typed events:

```text
  GUI pointer : 640,400 visible  focus Console - Nano Core 0.7.0 [0]  0 mouse events (0 moves), 10 key events
  GUI keys    : last code 0x1c release, repeat false, alt off ctrl off shift off
```

Case 6 sent `mouse_move 40 25`, `mouse_move 10 -5`, `mouse_button 1`,
`mouse_button 0` through QEMU's monitor before running `mouse`. The serial log
showed:

```text
  Mouse       : present, streaming (PS/2 auxiliary, IRQ12, 3-byte packets)
  Pointer     : dx 50 dy -20, buttons 0b000, last dx 0 dy 0 button 0b000
  Packets     : 4 decoded from 12 bytes, 4 queued, 0 dropped, 2 button changes
  GUI pointer : 690,420 visible  focus Console - Nano Core 0.7.0 [0]  4 mouse events (2 moves), 0 key events
  GUI clicks  : 1 total (console 1, system 0, tasks 0), last buttons 0b000
```

The click landed at `(690,420)` inside the Console window, so focus remained on
Console and the console click counter became 1. The synthetic display self-test
additionally clicks another window to verify focus transfer.

On Legacy/BIOS, QEMU's `qemu-system-i386` default still reports
`Mouse : not detected` (PS/2 auxiliary IRQ12 delivery is not exercised there);
Legacy's decoder, queue and fault path pass synthetically.

### 4.5 Measured consumption and timing

Artifacts from the verified release build:

| Artifact | Size |
| --- | --- |
| `dist/NanoOS-Legacy.iso` | 825,344 bytes |
| `dist/NanoOS-Modern.iso` | 9,234,432 bytes |
| `nano-kernel-legacy` ELF | 82,620 bytes |
| `nano-kernel-modern` ELF | 104,128 bytes |
| `nano-user` i686 ELF | 8,944 bytes |
| `nano-user` x86-64 ELF | 9,040 bytes |

Headless QEMU wall time on this host (single samples, including QEMU startup
and shutdown):

| Configuration | Boot + `exit` | Boot + full command sequence |
| --- | --- | --- |
| Legacy / BIOS | 2.25 s | 4.15 s |
| Modern / BIOS | 2.95 s | 5.30 s |
| Modern / UEFI | 6.54 s | 8.84 s |

The full sequence is `selftest, display, keyboard, input, mouse, clock, user,
uptime, tasks, yield, sleep, exit`. It executes the embedded program three
times (user-mode check, fault-test check and `user` command), each sleeping 20+
ticks, so it is longer than Phase 6's sequence and is not a like-for-like
kernel performance benchmark.

Additional measured counters:

- GUI refresh after the command sequence: Modern BIOS `7 frames, 44 row
  redraws, 110 rows skipped`; Modern UEFI `7 frames, 45 row redraws, 107 rows
  skipped`.
- Serial input (Modern BIOS): `32 serial bytes, 0 keyboard bytes`, wait queue
  `4 blocks, 4 wakeups (0 from timer polls)`, COM1 ring `32 bytes received by
  IRQ4, 0 dropped`.
- User lifecycle: normal run 9 write calls (180 bytes), 1 each of
  `exit`/`getpid`/`yield`/`sleep`/`fault_probe`, 2 `uptime`, 3 rejected invalid
  calls, 20+ ticks slept, exit status 0, slot reaped. Cumulative stats after
  the fault run report 19 writes (416 bytes), 2 `getpid`, 2 `yield`, 2 `sleep`,
  4 `uptime`, 6 invalid calls and 1 terminated fault (`status -15`).
- RTC: boot latch at tick 0 on all three configurations; the correlated clock
  was two seconds ahead of the latch at the `clock` command and matched the
  direct RTC read on the sampled logs (Modern BIOS/UEFI `13:04:46`/`13:05:02`;
  Legacy `13:04:37` vs direct `13:04:38`).

## 5. Defects found during bring-up

1. **Keyboard poll stole mouse bytes from port `0x60`.** During the mouse test
   the shell once received `7mouse`, making the command unknown. The keyboard
   handler only checked "output buffer full" and read any byte, including
   auxiliary mouse bytes. A mouse delta byte `0x08` was decoded as the `'7'`
   key. Fixed by checking the 8042 AUX status bit in `keyboard::on_irq` (and
   therefore its poll path) so AUX bytes are left for the mouse handler.
   Four consecutive real mouse boots then passed with identical results.
2. **Display damage self-test was preemptible.** The second refresh could
   repaint 4 rows instead of the expected ≤3 when the GUI task refreshed or
   the timer advanced counters between the two measurement refreshes. The
   measurement now runs with interrupts disabled across the before/mid/after
   snapshots, restoring the previous interrupt state afterwards; the second
   refresh consistently repaints 0 rows.
3. **Repeated self-tests reused the same user slot.** The user-mode check
   originally treated "last PID changed" as success; a second selftest in one
   boot reused the reaped slot and produced the same PID, causing a false FAIL.
   Fixed to require the recorded PID to be non-zero while keeping the per-run
   syscall deltas.
4. **PowerShell wildcard in the test expectation.** `test.ps1` uses `-like`
   with wildcards, so the expected string `[FAULT] ring-3 task ...` was treated
   as a character class and never matched. Changed the expected substring to
   `FAULT] ring-3 task ...` (matching the existing style for bracketed output
   lines).
5. **Self-test label renumbering.** All existing check labels were updated from
   `/14` to `/15` so the new fault check appears as `[15/15]` after the RTC
   check `[14/15]`.

## 6. Known limitations

- Ring-3 faults now kill only the current task, but kernel-mode faults still
  halt the machine and `#DF` handling on Legacy lacks an IST. Fault diagnostics
  record the saved faulting IP, not CR2 (the faulting linear address), and only
  the embedded read of address 0 is tested.
- User mode remains one fixed 2 MiB window at `0x2000_0000..0x2020_0000`, a
  four-page user stack, one embedded ELF per target, six program syscalls plus
  `fault_probe`, no `fork`/`exec`/`waitpid`/filesystem/dynamic linker, no NX and
  no per-page user/supervisor read/write permission beyond the window mapping
  check. Legacy identity-maps address 0 as a supervisor page, so faulting there
  is a protection fault (`error 0x5`) rather than non-present (`0x4`).
- The key-event queue is drained by the GUI task only for focus cycling and
  diagnostics; no application receives key events, and there are no widgets or
  per-window event queues. Repeat detection tracks only the most recently held
  key, so alternating held keys are not marked repeat. The shell still consumes
  the character ring, and COM1 bytes are preferred over keyboard bytes.
- The pointer is a fixed 11x16 save-under software arrow: no hardware cursor,
  clipping regions, dragging, double-click, right/middle-button semantics or
  hover state. Focus follows clicks on the topmost fixed window and
  `Alt+Left`/`Alt+Right`; only title bars change appearance.
- The GUI remains three fixed, non-overlapping text windows with row-damage
  tracking for the two status windows and no back buffer; 32 bpp was tested,
  24 bpp is supported but untested, 16 bpp/palette modes are rejected. Legacy
  has no GUI windows and remains VGA text 80x25.
- The RTC is latched at boot and correlated with timer ticks but has no
  periodic resynchronisation, timezone/DST handling, NTP, or wall-clock syscall
  for user programs; `uptime` stays tick-based. The century register is assumed
  present or falls back to 20xx. The boot latch is only as accurate as the tick
  frequency and the initial RTC read.
- Legacy headless QEMU reports `Mouse : not detected`, so Legacy real IRQ12
  packets and pointer movement are unverified; only the synthetic decoder and
  GUI self-test run there. Real PS/2 IRQ1 key events, IRQ12 mouse events and
  clicks are verified on Modern/BIOS via QEMU's monitor. QEMU's emulated 8042
  and 16550 are not physical hardware.
- Single CPU only, no SMP, ACPI MADT parsing, per-CPU data, USB or PCI
  enumeration; timers/IRQs are PIT+PIC on Legacy and LAPIC timer+IOAPIC on
  Modern (PIC/PIT fallback on Modern untested). Frame allocator covers 4 GiB.
  Heap is one global 4 MiB-capped free list.
- Task table has eight slots with 16 KiB kernel stacks; `join` uses a shared
  exit queue (spurious wakeups are possible and re-checked); `WaitQueue` wakes
  lowest task slot, not FIFO; `SpinLock` is non-sleeping.
- Tested only under QEMU TCG with Legacy/BIOS, Modern/BIOS and Modern/UEFI x64.
  Real hardware, KVM/Hyper-V, Secure Boot and physical input devices are
  untested. The ISO writer remains flat-directory, 8.3/single-level only.

## 7. Recommended next task: Phase 8

1. **Process model:** include CR2 in fault diagnostics, add per-task user
   segments and page permissions/NX where available, expose a `waitpid`-style
   status query, and support more than one embedded user program or a minimal
   ramfs loader.
2. **Clock services:** expose the latched/correlated wall clock to ring-3
   programs through `int 0x80`, and resynchronise the latch periodically against
   the RTC while preserving monotonic uptime.
3. **GUI:** route typed key events to the focused window, implement a back
   buffer with rectangular damage regions and movable/overlapping windows, then
   add focusable widgets.
4. **Input and synchronisation:** track repeat for multiple held keys, move
   serial transmit off the polling path, add per-target join queues and a
   sleeping mutex built on the wait-queue bitmask.

See [README.md](../README.md) for the updated build and test instructions, and
[docs/phase6-report.md](phase6-report.md) for the preceding milestone.
