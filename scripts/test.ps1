# Phase 30 acceptance test (all Phase 29 cases plus disk updates).
#
# Builds both kernels, the three embedded ring-3 user programs (nano-user,
# nano-helper and nano-cat) and both ISOs, boots each target/firmware
# combination headless in QEMU with a raw ATA disk image, types shell commands
# over COM1, drives the emulated PS/2 keyboard and mouse through QEMU's monitor
# and validates captured COM1 output plus QEMU's isa-debug-exit code (33).
# Extra cases reuse one disk image across reboots to prove named snapshot
# persistence, payload CRC rejection and backup superblock recovery.
#
# Usage:
#   powershell -ExecutionPolicy Bypass -File scripts/test.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/test.ps1 -SkipBuild

param(
    [switch]$SkipBuild,
    [string]$QemuDir,
    [int]$TimeoutSeconds = 120
)

$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$script:failures = 0

function New-TestDisk {
    param([string]$Tag, [int]$MiB = 2)

    $path = Join-Path $env:TEMP ("nano-os-phase30-{0}-{1}.img" -f $Tag, [guid]::NewGuid().ToString('N').Substring(0, 6))
    $stream = [System.IO.File]::Create($path)
    try {
        $stream.SetLength($MiB * 1024 * 1024)
    }
    finally {
        $stream.Close()
    }
    return $path
}

function Flip-DiskByte {
    param(
        [string]$Path,
        [long]$Offset
    )

    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite)
    try {
        $stream.Position = $Offset
        $value = $stream.ReadByte()
        if ($value -lt 0) {
            throw "disk offset $Offset is past the end of $Path"
        }
        $stream.Position = $Offset
        $stream.WriteByte([byte]($value -bxor 0xFF))
        $stream.Flush()
    }
    finally {
        $stream.Close()
    }
}

# Flip one byte of the module stored at $Base and recompute its checksum, as
# an attacker would: only the signature can then tell.
function Edit-DiskModule {
    param([string]$Path, [long]$Base)
    $bytes = [IO.File]::ReadAllBytes($Path)
    $length = 32 + [BitConverter]::ToUInt32($bytes, $Base + 12) + 4 * [BitConverter]::ToUInt32($bytes, $Base + 24)
    $bytes[$Base + 100] = $bytes[$Base + 100] -bxor 1
    [uint64]$hash = 2166136261
    for ($i = 32; $i -lt $length; $i++) {
        $hash = (($hash -bxor $bytes[$Base + $i]) * 16777619) % 4294967296
    }
    [BitConverter]::GetBytes([uint32]$hash).CopyTo($bytes, $Base + 28)
    [IO.File]::WriteAllBytes($Path, $bytes)
}

# Mark the boot configuration of the system partition at sector $Start, so the
# kernel command line tells which slot the firmware booted.
function Edit-SlotConfig {
    param([string]$Path, [long]$Start)
    $bytes = [IO.File]::ReadAllBytes($Path)
    $text = [Text.Encoding]::GetEncoding(28591).GetString($bytes, $Start * 512, 16384 * 512)
    $at = $text.IndexOf("nano.macros=desktop")
    if ($at -lt 0) { throw "no boot configuration at sector $Start" }
    while ($at -ge 0) {
        $bytes[$Start * 512 + $at + 18] = [byte][char]'q'
        $at = $text.IndexOf("nano.macros=desktop", $at + 1)
    }
    [IO.File]::WriteAllBytes($Path, $bytes)
}

function Clear-DiskSectors {
    param(
        [string]$Path,
        [long]$Offset,
        [int]$Count
    )

    $zeros = New-Object byte[] $Count
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite)
    try {
        $stream.Position = $Offset
        $stream.Write($zeros, 0, $Count)
        $stream.Flush()
    }
    finally {
        $stream.Close()
    }
}

function Test-StoreSuperblocksRepaired {
    param([string]$Path)

    $primary = New-Object byte[] 512
    $backup = New-Object byte[] 512
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read)
    try {
        [void]$stream.Read($primary, 0, 512)
        $stream.Position = 512
        [void]$stream.Read($backup, 0, 512)
    }
    finally {
        $stream.Close()
    }
    if ([System.Text.Encoding]::ASCII.GetString($primary, 0, 8) -ne "N17STORE") {
        return $false
    }
    for ($index = 0; $index -lt 512; $index++) {
        if ($primary[$index] -ne $backup[$index]) {
            return $false
        }
    }
    return $true
}

function Invoke-Case {
    param(
        [string]$Name,
        [string]$Edition,
        [string]$Firmware,
        [string[]]$Commands,
        [string]$SendKeys,
        [switch]$MouseTest,
        [string]$DiskPath,
        [switch]$Installer,
        [switch]$NoCdrom,
        [string[]]$Expected
    )

    Write-Host ""
    Write-Host "=== $Name ==="

    $serial = Join-Path $env:TEMP "nano-os-phase30-$Edition-$Firmware-$([guid]::NewGuid().ToString('N').Substring(0,6)).txt"
    Remove-Item $serial -ErrorAction SilentlyContinue

    if (-not $Commands -or $Commands.Count -eq 0) {
        $Commands = @("exit")
    }

    $arguments = @(
        "-ExecutionPolicy", "Bypass",
        "-File", (Join-Path $Root "scripts\run-qemu.ps1"),
        "-Edition", $Edition,
        "-Firmware", $Firmware,
        "-Headless",
        "-SerialPath", $serial,
        "-Commands", ($Commands -join ","),
        "-TimeoutSeconds", "$TimeoutSeconds"
    )
    if ($SendKeys) { $arguments += @("-SendKeys", $SendKeys) }
    if ($MouseTest) { $arguments += "-MouseTest" }
    if ($DiskPath) { $arguments += @("-DiskPath", $DiskPath) }
    if ($Installer) { $arguments += "-Installer" }
    if ($NoCdrom) { $arguments += "-NoCdrom" }
    if ($QemuDir) { $arguments += @("-QemuDir", $QemuDir) }

    & powershell @arguments | Out-Host
    $exitCode = $LASTEXITCODE

    if ($exitCode -ne 33) {
        Write-Host "FAIL: expected QEMU exit code 33, got $exitCode" -ForegroundColor Red
        $script:failures++
        return
    }

    if (-not (Test-Path $serial)) {
        Write-Host "FAIL: no serial log at $serial" -ForegroundColor Red
        $script:failures++
        return
    }

    $log = Get-Content $serial -Raw
    $missing = @()
    foreach ($text in $Expected) {
        if (-not $log.Contains($text)) {
            $missing += $text
        }
    }

    if ($missing.Count -gt 0) {
        Write-Host "FAIL: serial log is missing expected text:" -ForegroundColor Red
        foreach ($text in $missing) {
            Write-Host "  - $text" -ForegroundColor Red
        }
        $script:failures++
        return
    }

    if ($log -like "*SELFTEST FAIL*") {
        Write-Host "FAIL: kernel reported a failed self-test" -ForegroundColor Red
        $script:failures++
        return
    }

    Write-Host "PASS: exit code 33 and expected output verified." -ForegroundColor Green
}

Push-Location $Root
try {
    if (-not $SkipBuild) {
        & powershell -ExecutionPolicy Bypass -File (Join-Path $Root "scripts\build.ps1")
        if ($LASTEXITCODE -ne 0) {
            throw "build failed with exit code $LASTEXITCODE"
        }
    }

    Write-Host ""
    Write-Host "=== Host unit tests (nano-module, nano-image-builder) ==="
    & cmd /c "cargo test -p nano-module -p nano-image-builder --release 2>&1" | Out-Host
    if ($LASTEXITCODE -ne 0) {
        Write-Host "FAIL: host unit tests" -ForegroundColor Red
        $script:failures++
    }

    $commands = @("selftest", "ramfs", "tmpfs", "store", "store list", "mounts", "snapshot", "display", "keyboard", "input", "mouse", "clock", "user", "uptime", "tasks", "yield", "sleep", "exit")

    $common = @(
        "Nano OS 0.30.0",
        "Phase 30 - A/B updates of an installed disk",
        "GDT / TSS",
        "IDT",
        "PIC",
        "PIT",
        "Frame allocator",
        "Virtual memory and heap",
        "Paging      : enabled",
        "Heap        :",
        "Requests    :",
        "Kernel tasks",
        "Scheduler   : round-robin",
        "Blocking    : yield, sleep-until-tick, FIFO/timed wait queues, per-task join, sleeping/timed-lock mutex, orphan reaper, reap, idle task",
        "Keyboard    : controller ready",
        "nano> ",
        "IDT breakpoint      : PASS",
        "frame allocator     : PASS",
        "paging              : PASS",
        "heap allocator      : PASS",
        "context switch      : PASS",
        "sleep/wakeup        : PASS",
        "wait queue          : PASS",
        "per-task join, sleeping mutex ok",
        "FIFO ok",
        "timeout ok",
        "lock timeout ok",
        "generation ok",
        "reparent ok",
        "keyboard input      : PASS",
        "multi-key repeat",
        "user mode           : PASS",
        "helper+child wait 7",
        "wait_status non-reaping ok",
        "orphan reaped",
        "[helper] ring-3 helper program (id 1), rodata/data ok",
        "user] helper pid=",
        "status=3",
        "user] child entered: arg=1",
        "user protections    : PASS",
        "rodata write blocked",
        "guard page 0x201fa000 blocked",
        "mouse input        : PASS",
        "wall clock          : PASS",
        "resync ok",
        "clock_ms syscall 12",
        "COM1 TX     :",
        "serial console     : PASS",
        "user fault handling  : PASS",
        "user] invalid pointers/syscall rejected: yes",
        "user] fault test: dereferencing address 0x20200000 in ring 3",
        "user] clock service: seconds since 2000 =",
        "user] child pid=",
        "wait status=7",
        "user] wait_status before reap=7",
        "user] wait_status after reap=-1",
        "child wait 7",
        "clock ok",
        "orphan parent: spawning child and exiting without wait",
        "orphan parent: child pid=",
        "FAULT] ring-3 task 'user-fault' terminated: vector 14",
        "addr 0x20200000",
        "user access, address ok",
        "11/27] serial console",
        "PHASE30 SELFTEST PASS",
        "[cat] fds: shared descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok",
        "21/27] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, forkexec]",
        "[helper] exec probe: pid, arg, startup vectors, cloexec close and shared kept offset ok",
        "[cat] forkexec: deep-copied address spaces, shared descriptors, failed-exec rollback, exec replacement and cloexec ok",
        "[22/27] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, pipes]",
        "[cat] pipes: blocking/nonblocking ring, fork/spawn transfers, EOF/broken wakeups, cloexec and fcntl ok",
        "[23/27] anonymous pipes    : PASS (ring-3 probe exit 11, 11 pipe, 16 read/17 write calls, 3775 B read/5823 B written",
        "3 EOF reads, 2 broken writes, 2 would-block, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, poll]",
        "[cat] poll: pipes/files readiness, blocking fork wakeups, timeout, EOF/HUP, ERR and NVAL ok",
        "[24/27] poll readiness      : PASS (ring-3 probe exit 12, 15 poll, 3 blocked, 1 timeout, 14 ready fds, 2 nval, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, epoll]",
        "[cat] epoll: create/ctl/wait, cookies and order, blocking fork wakeups, HUP/ERR, timeout and cleanup ok",
        "[25/27] epoll readiness     : PASS (ring-3 probe exit 13, 2 create1, 19 ctl, 19 events, 2 blocked, 1 timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, select]",
        "[cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok",
        "[26/27] select & epoll modes : PASS (ring-3 probe exit 14, 19 select, 2 blocked, 1 timeout, 17 ready bits, 1 create1, 4 ctl, 6 epoll events, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
        "[cat] startup: argc=2 argv=[/bin/nano-cat, io]",
        "[cat] io: pipe2, nonblock partial writes, 1..4 KiB ring resizes, full blocking wrap write, shared epoll pool and pselect/ppoll/epoll_pwait aliases ok",
        "[27/27] pipes, pselect aliases: PASS (ring-3 probe exit 15, 3 pipe, 2 pipe2, 3 resize, 10 read (7354 B)/11 write (7354 B), 2 blocked writes, 1 would-block, 5 ppoll, 1 poll timeout, 3 pselect, 1 select timeout, 6 create1, 132 ctl, 19 epoll events, 2 wait/4 pwait, 1 epoll timeout, epolls 0/8 active, interests 0/128 active, pipes 0/8 active, descriptors 0/0 active, peak 38 of 64, tmpfs empty, reaped)"
        "19/27] process runtime",
        "argv/env stack, spawnv 1, last argc 4",
        "5 pages mapped/5 released, 6 rejected, reaped",
        "User launch :",
        "spawnv (last argc 4)",
        "User faults :",
        "User pages  :",
        "three embedded program images",
        "User initrd :",
        "named spawn",
        "heap 5 pages/5 released",
        "heap 9 pages",
        "Initrd ramfs (read-only embedded files)",
        "Writable tmpfs (heap-backed overlay; read-only initrd stays immutable)",
        "Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes, 0 B capacity",
        "Limits      : path <= 256 B, component <= 64 B, file <= 65536 B, mode mask 0777, ids <= 65534",
        "Mounts      : 3 active policy entries, longest-prefix matching (run 'mounts')",
        "Snapshot    : none (0 bytes), 3 saved, 10 restored, 3 discarded; in-memory only",
        "Mount table (policy above the immutable initrd; longest prefix wins)",
        "overlay  rw,exec      1000:1000  0644  0755",
        "tmpfs    rw,noexec    1000:1000  0666  0777",
        "initrd   ro,exec      0000:0000  0555  0755",
        "Total: 3 mount(s), 8 slot(s); new nodes inherit owner/mode from the matching policy",
        "Total: 5 files, 3 executables",
        "/bin/nano-cat",
        "user] /etc/motd: Nano OS 0.30.0 initrd",
        "user] heap: grew 3 pages at",
        "user] spawn_path /bin/nano-helper: status=3 reaped",
        "[cat] /etc/motd: Nano OS 0.30.0 initrd",
        "[cat] tmpfs: dirs, rename, atomic replace, open-unlinked fds, 64 KiB growth ok",
        "[cat] policy: metadata, mounts, permissions, 64/256 limits, snapshot ok",
        "[cat] store: ATA PIO, CRC32 + structure, 2 named snapshots saved/verified/loaded, missing rejected, deletes ok, format denied",
        "[cat] heap: grew 3 pages at 0x20100000",
        "[cat] allocator: first-fit, coalesce, realloc, 64-block stress ok",
        "[cat] startup: argc=3 argv=[/bin/nano-cat, procs, alpha]",
        "[cat] env: OS=Nano OS VERSION=0.30.0 PATH=/bin ARCH=",
        "[helper] argv: argc=4 /bin/nano-helper run one two",
        "[helper] env: OS=Nano OS VERSION=0.30.0 PATH=/bin ARCH=",
        "[cat] spawnv: /bin/nano-helper argc=4 status=3 reaped",
        "17/27] initrd ramfs",
        "named spawn exit 5",
        "file open/read/close 33/24/33",
        "18/27] writable tmpfs     : PASS",
        "create 18, mkdir 12, rmdir 12, rename 4, truncate 1, writes 26/90 B, seek 27, unlink 17, stat 19, chmod 11, chown 0, utimens 3, mount 0, mount_get 5, snapshot 1/2/1, heap released 9 pages, overlay empty, exit cleanup freed, reaped",
        "19/27] process runtime    : PASS",
        "20/27] persistent store     : PASS",
        "CRC32 0xcbf43926, ATA 4096 sectors, slots 8, snapshots 63/106 B, verify ok, restore a/b ok, corrupt payload rejected, backup recovered, ring-3 probe exit 7, save 6 load 4 verify 5 delete 4 status 2, format denied, store 4 save/4 load, tmpfs empty",
        "User tmpfs  : 0 live nodes (0 dirs, 0 files, 0 unlinked-open, 0 B stored, 0 B capacity, 64 KiB cap), 55 create, 26 mkdir, 26 rmdir, 8 rename, 3 truncate, 72 file writes (268 bytes), 70 seek, 52 unlink",
        "User meta   : 42 stat, 22 chmod, 0 chown, 6 utimens; paths <= 256 B, components <= 64 B, owner/mode from mount policy",
        "User mounts : 3 active policy entries, 0 mount changes, 10 mount_get; longest-prefix match, ro/noexec enforced",
        "User snap   : none (0 B), 2 save, 4 restore, 2 discard; in-memory only",
        "User store  : formatted (9), 0/8 slots, 6 save, 4 load, 5 verify, 4 delete, 2 status, 1 format denied (syscalls 34-39)",
        "User fds    : 0 open fds, 0 active shared descriptions (peak 38 of 64), 5 dup, 2 dup2, 67 fcntl, 5 inherited, 3 close-on-spawn skipped; fds 3..10",
        "User fork   : 11 fork, 1 exec, 2 failed exec, 19 descriptors inherited by fork, 1 close-on-exec closed; deep-copied address spaces keep PIDs across exec",
        "User pipes  : 0 active of 8 (rings 1024..4096 B), 28 pipe, 2 pipe2, 41 read (13201 B), 41 write (17301 B), 3 resizes, 2 blocked reads, 4 blocked writes, 4 EOF reads, 2 broken writes, 3 would-block",
        "User poll   : 15 poll, 5 ppoll, 4 blocked, 2 timed out, 18 ready fds, 2 nval; POLLIN/POLLOUT on files and pipes",
        "User epoll  : 9 create1, 155 ctl successes, 44 ready events, 37 epoll_wait, 4 epoll_pwait, 3 blocked, 2 timed out; 0 epolls and 0 interests active of 8/128",
        "User select : 19 select, 3 pselect, 3 blocked, 2 timed out, 19 ready fds; three 64-bit fd-set bitmaps (nfds 0..64)",
        "Persistent named snapshots (CRC32 protected, ATA PIO primary master)",
        "Total: 0 of 8 slots used, 0 B; generation 9, primary+backup superblocks valid",
        "Counters    : 1 format, 4 save, 4 load, 6 verify, 4 delete, 2 corrupt, 0 I/O errors, 1 backup recoveries",
        "Integrity   : CRC32 superblocks (LBA 0 primary + LBA 1 backup), CRC32 payload, full structure check on verify/load",
        "Limits      : 8 slots x 320 sectors, payload <= 163840 B, name <= 32 chars",
        "Store       : unformatted (run 'store format' to create the superblock)",
        "Store       : formatted, generation 9, 0/8 named snapshots, 0 B stored; recovered from backup superblock",
        "Persistent snapshot store (ATA PIO primary master, CRC32)",
        "Disk        : ATA primary master, 4096 sectors (2048 KiB), LBA28 PIO",
        "wait_status (last 42)",
        "idle",
        "Yielded:",
        "Slept:",
        "User ABI    :",
        "User ELF    :",
        "User task   :",
        "Boot wall   :",
        "Correlated  :",
        "Wall clock  :",
        "Wall time   :",
        "Subsecond   :",
        "Resync      :",
        "Uptime      :"
    )

    $disk = New-TestDisk "legacy-bios"
    Invoke-Case -Name "Legacy / BIOS + ATA disk (i686, Multiboot2, store selftest)" -Edition "legacy" -Firmware "bios" `
        -DiskPath $disk -Commands $commands -Expected ($common + @(
            "Legacy / i686 (32-bit)",
            "Arch        : i686 / x86 (32-bit)",
            "PIC/PIT timer       : PASS",
            "display console     : PASS",
            "PAE, 4 GiB identity",
            "Display     : VGA text 80x25, mirrored",
            "Routing     : PS/2 IRQ1 -> vector 0x21 via PIC",
            "Serial      : COM1 IRQ4 -> vector 0x24 via PIC, RX + THRE TX interrupts on",
            "NX data not advertised (skipped)",
            "User pages  : NX not advertised"
        ))
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "modern-bios"
    Invoke-Case -Name "Modern / BIOS + ATA disk (x86-64, Limine, store selftest)" -Edition "modern" -Firmware "bios" `
        -DiskPath $disk -Commands $commands -Expected ($common + @(
            "Modern / x86-64 (64-bit)",
            "Firmware    : x86 BIOS (legacy)",
            "APIC timer          : PASS",
            "Local APIC",
            "IOAPIC",
            "Tick source : APIC timer",
            "Display     : framebuffer",
            "Windows     : 3",
            "display windows    : PASS",
            "key edit ok",
            "GUI pointer :",
            "GUI edit    :",
            "row damage",
            "Routing     : PS/2 IRQ1 -> vector 0x21 via IOAPIC",
            "Serial      : COM1 IRQ4 -> vector 0x24 via IOAPIC",
            "Mouse       : present, streaming",
            "Routing     : PS/2 mouse IRQ12 -> vector 0x2C via IOAPIC",
            "NX data blocked",
            "User pages  : NX enabled"
        ))
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "modern-uefi"
    Invoke-Case -Name "Modern / UEFI + ATA disk (x86-64, Limine, store selftest)" -Edition "modern" -Firmware "uefi" `
        -DiskPath $disk -Commands $commands -Expected ($common + @(
            "Modern / x86-64 (64-bit)",
            "Firmware    : UEFI 64-bit",
            "APIC timer          : PASS",
            "Local APIC",
            "IOAPIC",
            "Tick source : APIC timer",
            "Display     : framebuffer",
            "Windows     : 3",
            "display windows    : PASS",
            "NX data blocked",
            "User pages  : NX enabled"
        ))
    Remove-Item $disk -ErrorAction SilentlyContinue

    Invoke-Case -Name "Legacy / BIOS + selftest without ATA disk (safe no-disk path)" -Edition "legacy" -Firmware "bios" `
        -Commands @("selftest", "tmpfs", "store", "user", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Disk        : none detected on the primary IDE channel",
            "Store       : unavailable; tmpfs snapshots remain in-memory only",
            "[cat] store: no ATA disk, save/load/verify/delete rejected, format denied",
            "[20/27] persistent store     : PASS (CRC32 0xcbf43926, no ATA disk: kernel ops skipped, ring-3 probe exit 7, save 2 load 1 verify 1 delete 1 status 1, format denied, tmpfs empty)",
            "[cat] fds: shared descriptions, dup/dup2/fcntl, spawn inheritance, cloexec, 8-fd limit ok",
            "[21/27] shared descriptors  : PASS (ring-3 probe exit 9, fds 3..10, 5 dup, 2 dup2, 16 fcntl, 3 inherited, 1 close-on-spawn skipped, descriptors 0/0 active, peak 8 of 64, tmpfs empty, reaped)",
            "[cat] forkexec: deep-copied address spaces, shared descriptors, failed-exec rollback, exec replacement and cloexec ok",
            "[22/27] fork and exec        : PASS (ring-3 probe exit 10, 3 fork, 1 exec, 2 failed exec rolled back, 3 fds inherited by fork, 1 cloexec closed on exec, descriptors 0/0 active, tmpfs empty, reaped)",
            "[23/27] anonymous pipes    : PASS",
            "[24/27] poll readiness      : PASS",
            "[25/27] epoll readiness     : PASS",
            "[cat] select: bitmaps, masking, timeouts, blocking fork wakeups, EOF/ERR and epoll ET/ONESHOT modes ok",
            "[26/27] select & epoll modes : PASS",
            "[27/27] pipes, pselect aliases: PASS",
            "PHASE30 SELFTEST PASS",
            "Snapshot    : none (0 bytes), 3 saved, 6 restored, 3 discarded",
            "User store  : no ATA disk (0), 0/8 slots, 2 save, 1 load, 1 verify, 1 delete, 1 status, 1 format denied (syscalls 34-39)"
        )

    Invoke-Case -Name "Legacy / BIOS + PS/2 keyboard (IRQ1 via PIC, no disk)" -Edition "legacy" -Firmware "bios" `
        -SendKeys "help`r" -Commands @("exit") -Expected @(
            "Nano OS 0.30.0",
            "Disk        : none detected on the primary IDE channel",
            "Store       : unavailable; tmpfs snapshots remain in-memory only",
            "nano> help",
            "Commands:",
            "selftest  run timer, memory, wait/mutex, PID, input, display, user, protection, initrd, tmpfs mounts/policy/metadata, snapshot, process runtime, persistent disk store, shared descriptor, fork/exec, pipe/pipe2/resizable rings, poll/select and pooled epoll/pselect/ppoll/epoll_pwait readiness checks",
            "ramfs     read-only embedded initrd catalog (three ELFs and two text files)",
            "tmpfs     heap-backed RAM overlay on the initrd; also 'tmpfs write|read|rm' for one-word files",
            "mounts    mount policy table (type, rw/ro, exec/noexec, owner and creation modes)",
            "snapshot  tmpfs snapshot status or 'snapshot save|restore|discard' (in-memory)",
            "store     persistent named snapshots on an ATA PIO disk (status, list, format, save/load/verify/delete NAME)",
            "keyboard  PS/2 keyboard controller, typed key events and modifiers",
            "mouse     PS/2 mouse counters, GUI pointer, focus, clicks, key routes and editing",
            "clock     resynced boot wall clock, correlated 64-bit/millisecond time and uptime"
        )

    Invoke-Case -Name "Modern / BIOS + PS/2 keyboard (IRQ1 via IOAPIC, typed events)" -Edition "modern" -Firmware "bios" `
        -SendKeys "help`r" -Commands @("mouse", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Disk        : none detected on the primary IDE channel",
            "nano> help",
            "Commands:",
            "GUI pointer :",
            "10 key events",
            "GUI keys    : last code 0x1c release",
            "GUI routes  : console 5, system 0, tasks 0 keys; last 0x0d",
            "GUI edit    : focus 0 line 0/32 cursor 0, 0 edits, 1 committed, 0 consumed, last submit 4 bytes"
        )

    Invoke-Case -Name "Modern / BIOS + PS/2 mouse (IRQ12 via IOAPIC, pointer + click)" -Edition "modern" -Firmware "bios" `
        -MouseTest -Commands @("mouse", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Mouse       : present, streaming",
            "Routing     : PS/2 mouse IRQ12 -> vector 0x2C via IOAPIC",
            "Pointer     : dx 50 dy -20",
            "Packets     : 4 decoded from 12 bytes, 4 queued, 0 dropped, 2 button changes",
            "GUI pointer : 690,420 visible",
            "4 mouse events (2 moves)",
            "GUI clicks  : 1 total (console 1, system 0, tasks 0)"
        )

    # Module management: detection, the desktop macromodule, shared and pinned
    # components, refused unsafe operations and a regression run afterwards.
    $disk = New-TestDisk "modules"
    Invoke-Case -Name "Modern / BIOS + modules (detect, remove/install desktop, refusals)" -Edition "modern" -Firmware "bios" `
        -DiskPath $disk -Commands @("hw", "modules", "frames", "module remove desktop", "display", "frames", "modules", "module install desktop", "frames", "module stop drv.ata-pio", "module remove drv.ata-pio", "module remove core.store", "store", "module install core.store", "module stop drv.ps2-input", "store format", "selftest", "exit") -Expected @(
            "PCI         : 6 functions",
            "Modules     : 5 of 7 selected for this machine",
            "Profile     : desktop (2 modules)",
            "Modules     : 7 installed, 7 active",
            "00:01.1 8086:7010 0101 IDE controller         drv.ata-pio",
            "00:03.0 8086:100e 0200 network controller     unsupported",
            "desktop.windows  0.1.0   service active     dependency",
            "module remove desktop: ok",
            "text console only",
            "desktop.windows  0.1.0   service available  -",
            "desktop.windows loaded, 40 KiB",
            "Total: 7 in catalog, 5 installed, 5 active",
            "module install desktop: ok",
            "module stop drv.ata-pio: refused: 'drv.ata-pio' is in use by 'core.store'",
            "module remove drv.ata-pio: refused: 'drv.ata-pio' is pinned by hardware selection",
            "module remove core.store: ok",
            "Store       : module core.store is not active",
            "module install core.store: ok",
            "module stop drv.ps2-input: refused: 'drv.ps2-input' is in use by 'desktop.windows'",
            "Store formatted: 8 slots x 320 sectors",
            "PHASE30 SELFTEST PASS"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    Invoke-Case -Name "Legacy / BIOS + modules (desktop refused on i686)" -Edition "legacy" -Firmware "bios" `
        -Commands @("modules", "module install desktop", "module info core.store", "exit") -Expected @(
            "Total: 7 in catalog, 5 installed, 5 active",
            "module install desktop: refused: 'desktop' does not support this architecture",
            "Requires    : cap:block@1"
        )

    Invoke-Case -Name "Modern / UEFI without IDE (storage not installed, AHCI reported)" -Edition "modern" -Firmware "uefi" `
        -Commands @("hw", "modules", "module install core.store", "store", "exit") -Expected @(
            "SATA/AHCI controller   unsupported",
            "Recovery    : a storage controller has no driver",
            "drv.ata-pio      0.1.0   driver  available  -",
            "core.store       0.1.0   core    available  -",
            "module install core.store: refused: 'core.store' needs block@1, which nothing provides",
            "Store       : module core.store is not active"
        )

    # Reboot persistence: format, save, verify and list on boot 1; on boot 2
    # the same disk is attached, keep1 is verified, loaded over the empty live
    # tmpfs, its restored file read back, then the snapshot is deleted.
    $disk = New-TestDisk "persist"
    Invoke-Case -Name "Legacy / BIOS + persistent snapshot store (boot 1: format/save/verify)" -Edition "legacy" -Firmware "bios" `
        -DiskPath $disk -Commands @("store format", "tmpfs write /persist phase24", "store save keep1", "store verify keep1", "store list", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Phase 30 - A/B updates of an installed disk",
            "Store       : unformatted (run 'store format' to create the superblock)",
            "Store formatted: 8 slots x 320 sectors, primary and backup superblocks written",
            "tmpfs file written: /persist (7 bytes)",
            "Snapshot 'keep1' saved: 62 bytes, CRC32 0x",
            "slot 0",
            "Snapshot 'keep1' verified: slot 0, 62 bytes, CRC32 0x",
            "Persistent named snapshots (CRC32 protected, ATA PIO primary master)",
            "Total: 1 of 8 slots used, 62 B; generation 2, primary+backup superblocks valid"
        )
    Invoke-Case -Name "Legacy / BIOS + persistent snapshot store (boot 2: same disk, reload/delete)" -Edition "legacy" -Firmware "bios" `
        -DiskPath $disk -Commands @("store list", "tmpfs", "store verify keep1", "store load keep1", "tmpfs", "tmpfs read /persist", "store delete keep1", "store list", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Store       : formatted, generation 2, 1/8 named snapshots, 62 B stored",
            "Total: 1 of 8 slots used, 62 B; generation 2, primary+backup superblocks valid",
            "Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes, 0 B capacity",
            "Snapshot 'keep1' verified: slot 0, 62 bytes, CRC32 0x",
            "Snapshot 'keep1' loaded from slot 0: 62 bytes, CRC32 0x",
            "live tmpfs replaced",
            "tmpfs /persist (7 bytes): phase24",
            "Total: 1 entries (0 dirs, 1 files, 0 unlinked-open), 7 bytes; heap 1 nodes, 7 B capacity",
            "Snapshot    : none (0 bytes), 0 saved, 1 restored, 0 discarded",
            "Snapshot 'keep1' deleted from slot 0",
            "(no snapshots)",
            "Total: 0 of 8 slots used, 0 B; generation 3, primary+backup superblocks valid"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    # Corruption recovery on Modern/UEFI: boot 1 saves two named snapshots;
    # boot 2 runs with a flipped payload byte in slot 0 (verify/load reject it
    # via CRC32 while slot 1 still verifies); boot 3 runs after the primary
    # superblock at LBA 0 is zeroed and recovers from the backup at LBA 1.
    $disk = New-TestDisk "corrupt-uefi"
    Invoke-Case -Name "Modern / UEFI + persistent store (boot 1: two named snapshots)" -Edition "modern" -Firmware "uefi" `
        -DiskPath $disk -Commands @("store format", "tmpfs write /persist phase24", "store save keep1", "tmpfs rm /persist", "tmpfs write /fresh safe", "store save keep2", "store list", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Firmware    : UEFI 64-bit",
            "Store formatted: 8 slots x 320 sectors, primary and backup superblocks written",
            "Snapshot 'keep1' saved: 62 bytes, CRC32 0x",
            "tmpfs file removed: /persist",
            "tmpfs file written: /fresh (4 bytes)",
            "Snapshot 'keep2' saved: 57 bytes, CRC32 0x",
            "Total: 2 of 8 slots used, 119 B; generation 3, primary+backup superblocks valid"
        )
    Flip-DiskByte -Path $disk -Offset (32 * 512 + 20)
    Invoke-Case -Name "Modern / UEFI + persistent store (boot 2: corrupt slot 0 payload rejected)" -Edition "modern" -Firmware "uefi" `
        -DiskPath $disk -Commands @("store list", "store verify keep1", "store verify keep2", "store load keep1", "tmpfs", "store delete keep1", "store list", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Store       : formatted, generation 3, 2/8 named snapshots, 119 B stored",
            "Store verify 'keep1' failed: integrity check failed (CRC32 or snapshot structure)",
            "Snapshot 'keep2' verified: slot 1, 57 bytes, CRC32 0x",
            "Store load 'keep1' failed: integrity check failed (CRC32 or snapshot structure)",
            "Total: 0 entries (0 dirs, 0 files, 0 unlinked-open), 0 bytes; heap 0 nodes, 0 B capacity",
            "Snapshot 'keep1' deleted from slot 0",
            "Total: 1 of 8 slots used, 57 B; generation 4, primary+backup superblocks valid"
        )
    Clear-DiskSectors -Path $disk -Offset 0 -Count 512
    Invoke-Case -Name "Modern / UEFI + persistent store (boot 3: primary superblock recovered from backup)" -Edition "modern" -Firmware "uefi" `
        -DiskPath $disk -Commands @("store", "store verify keep2", "store list", "store delete keep2", "store list", "exit") -Expected @(
            "Nano OS 0.30.0",
            "Store       : formatted, generation 4, 1/8 named snapshots, 57 B stored; recovered from backup superblock",
            "Counters    : 0 format, 0 save, 0 load, 0 verify, 0 delete, 0 corrupt, 0 I/O errors, 1 backup recoveries",
            "Snapshot 'keep2' verified: slot 1, 57 bytes, CRC32 0x",
            "Total: 1 of 8 slots used, 57 B; generation 4, primary+backup superblocks valid",
            "Snapshot 'keep2' deleted from slot 1",
            "(no snapshots)",
            "Total: 0 of 8 slots used, 0 B; generation 5, primary+backup superblocks valid"
        )
    if (Test-StoreSuperblocksRepaired -Path $disk) {
        Write-Host "PASS: primary superblock at LBA 0 was repaired to match backup LBA 1." -ForegroundColor Green
    }
    else {
        Write-Host "FAIL: primary superblock at LBA 0 was not repaired from LBA 1" -ForegroundColor Red
        $script:failures++
    }
    Remove-Item $disk -ErrorAction SilentlyContinue

    # Installation: the installer medium writes a blank disk, which then boots
    # under UEFI without any CD and keeps the module selection across reboots.
    $disk = New-TestDisk "install" -MiB 32
    Invoke-Case -Name "Installer / BIOS (install to a blank disk, remove desktop)" -Edition "modern" -Firmware "bios" -Installer `
        -DiskPath $disk -Commands @("install disk", "install disk erase", "module remove desktop", "exit") -Expected @(
            "Usage: install disk erase",
            "install: ok, the disk boots without this medium (UEFI)",
            "Selection saved to disk"
        )
    Invoke-Case -Name "Installed disk / UEFI, no CD (selection kept, store on the data partition)" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("modules", "store format", "selftest", "module install desktop", "install disk erase", "exit") -Expected @(
            "Selection   : saved on disk",
            "desktop          0.1.0   macro   available  -",
            "console only, desktop not loaded",
            "desktop.windows loaded, 40 KiB",
            "Store formatted: 8 slots x 320 sectors",
            "PHASE30 SELFTEST PASS",
            "Selection saved to disk",
            "install: failed: not booted from the installer medium"
        )
    Invoke-Case -Name "Installed disk / UEFI, second boot (desktop and store persisted)" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("store", "modules", "exit") -Expected @(
            "Selection   : saved on disk",
            "desktop.windows loaded, 40 KiB",
            "Profile     : desktop (2 modules)",
            "Modules     : 7 installed, 7 active",
            "Store       : formatted, generation"
        )
    # One flipped byte in the module area: data partition at sector 18432,
    # module 2600 sectors into it.
    Flip-DiskByte -Path $disk -Offset ((18432 + 2600) * 512 + 100)
    Invoke-Case -Name "Installed disk / UEFI, damaged desktop module refused" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("display", "selftest", "exit") -Expected @(
            "module checksum mismatch",
            "text console only",
            "console only, desktop not loaded",
            "PHASE30 SELFTEST PASS"
        )
    # Undo the damage, then forge: change a byte and fix up the checksum.
    Flip-DiskByte -Path $disk -Offset ((18432 + 2600) * 512 + 100)
    Edit-DiskModule -Path $disk -Base ((18432 + 2600) * 512)
    Invoke-Case -Name "Installed disk / UEFI, forged desktop module refused" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("display", "exit") -Expected @(
            "module signature is not valid",
            "text console only"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "package" -MiB 32
    Invoke-Case -Name "Installer / UEFI (disk for a local package)" -Edition "modern" -Firmware "uefi" -Installer `
        -DiskPath $disk -Commands @("install disk erase", "exit") -Expected @(
            "install: ok, the disk boots without this medium (UEFI)"
        )
    $builder = Join-Path $Root "target\release\nano-image-builder.exe"
    & $builder add-package $disk (Join-Path $Root "dist\packages\tool.crc32.npk") | Out-Host
    Invoke-Case -Name "Installed disk / UEFI, install and run a package" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("run tool.crc32 123456789", "module install tool.crc32", "run tool.crc32 123456789", "exit") -Expected @(
            "run tool.crc32: not an active package module",
            "tool.crc32 loaded",
            "crc32 0xcbf43926 (9 bytes)",
            "Selection saved to disk"
        )
    Invoke-Case -Name "Installed disk / UEFI, package kept and removed" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("run tool.crc32 123456789", "module remove tool.crc32", "run tool.crc32 123456789", "exit") -Expected @(
            "crc32 0xcbf43926 (9 bytes)",
            "module remove tool.crc32: ok",
            "run tool.crc32: not an active package module"
        )
    # One altered byte of the package: (data start + package area) * 512.
    Flip-DiskByte -Path $disk -Offset ((18432 + 3112) * 512 + 40)
    Invoke-Case -Name "Installed disk / UEFI, altered package refused" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("module install tool.crc32", "exit") -Expected @(
            "package signature is not valid",
            "module install tool.crc32: no such module"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "update" -MiB 32
    Invoke-Case -Name "Installer / UEFI (disk to be updated)" -Edition "modern" -Firmware "uefi" -Installer `
        -DiskPath $disk -Commands @("install disk update", "install disk erase", "exit") -Expected @(
            "update: failed: the disk has no installed system",
            "install: ok, the disk boots without this medium (UEFI)"
        )
    Invoke-Case -Name "Installed disk / UEFI, data written before the update" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("install status", "install rollback", "store format", "tmpfs write /persist before", "store save kept", "exit") -Expected @(
            "slot A active, previous system none",
            "rollback: failed: there is no previous system",
            "Snapshot 'kept' saved"
        )
    Invoke-Case -Name "Installer / UEFI (update keeps the data)" -Edition "modern" -Firmware "uefi" -Installer `
        -DiskPath $disk -Commands @("install disk update", "exit") -Expected @(
            "update: ok, data kept",
            "slot B active, previous system kept"
        )
    Edit-SlotConfig -Path $disk -Start 2048
    Invoke-Case -Name "Installed disk / UEFI, updated system boots, then rollback" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("install status", "store verify kept", "install rollback", "exit") -Expected @(
            "nano.macros=desktop",
            "desktop.windows loaded",
            "slot B active, previous system kept",
            "Snapshot 'kept' verified",
            "rollback: ok, reboot to use it"
        )
    Invoke-Case -Name "Installed disk / UEFI, previous system boots after rollback" -Edition "modern" -Firmware "uefi" -NoCdrom `
        -DiskPath $disk -Commands @("install status", "store verify kept", "exit") -Expected @(
            "nano.macros=desktoq",
            "slot A active, previous system kept",
            "Snapshot 'kept' verified"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "install-uefi" -MiB 32
    Invoke-Case -Name "Installer / UEFI (install to a blank disk)" -Edition "modern" -Firmware "uefi" -Installer `
        -DiskPath $disk -Commands @("install disk erase", "exit") -Expected @(
            "install: ok, the disk boots without this medium (UEFI)"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    $disk = New-TestDisk "install-small"
    Invoke-Case -Name "Installer / BIOS (disk too small is refused)" -Edition "modern" -Firmware "bios" -Installer `
        -DiskPath $disk -Commands @("install disk erase", "exit") -Expected @(
            "install: failed: the disk is too small"
        )
    Remove-Item $disk -ErrorAction SilentlyContinue

    Write-Host ""
    if ($script:failures -eq 0) {
        Write-Host "=== All Phase 30 tests passed ==="
        exit 0
    }

    Write-Host "=== $($script:failures) Phase 30 test(s) failed ===" -ForegroundColor Red
    exit 1
}
finally {
    Pop-Location
}
