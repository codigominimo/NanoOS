# Boot a Nano OS ISO in QEMU.
#
# Interactive:
#   powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy
#   powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Firmware uefi
#   Serial input/output is attached to the current terminal (COM1).
#
# Headless (automation):
#   powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy -Headless
#   powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern -Headless `
#       -Commands selftest,exit
#   COM1 is exposed on a local TCP socket, the list of commands is typed into the
#   kernel shell, and the captured output is written to -SerialPath.  The kernel's
#   exit command writes to QEMU's isa-debug-exit device, which makes QEMU return 33.
#
# Keyboard (automation):
#   -SendKeys "sleep 5`r" types the text on the emulated PS/2 keyboard through
#   QEMU's monitor instead of COM1, exercising IRQ1, the scancode decoder and the
#   keyboard ring buffer.
#
# Mouse (automation):
#   -MouseTest moves the emulated PS/2 mouse and clicks its left button through
#   QEMU's monitor before the shell commands run, exercising IRQ12 and the
#   three-byte packet decoder.  Run a `mouse` command afterwards to inspect it.

param(
    [ValidateSet("legacy", "modern")]
    [string]$Edition = "legacy",

    [ValidateSet("bios", "uefi")]
    [string]$Firmware = "bios",

    [int]$Memory = 0,

    [switch]$Headless,

    [string]$SerialPath,

    [string]$DiskPath,

    # Boot the installer medium (modern only) instead of the normal ISO.
    [switch]$Installer,

    # Boot the installed system from -DiskPath with no CD (modern UEFI).
    [switch]$NoCdrom,

    [string[]]$Commands,

    [string]$SendKeys,

    [switch]$MouseTest,

    [int]$TimeoutSeconds = 90,

    [string]$QemuDir
)

$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$IsoName = $Edition.Substring(0,1).ToUpper() + $Edition.Substring(1)
if ($Installer) {
    if ($Edition -ne "modern") { throw "the installer is only built for the Modern edition" }
    $IsoName = "Installer"
}
$Iso = Join-Path $Root "dist\NanoOS-$IsoName.iso"
if ($NoCdrom -and (-not $DiskPath -or $Firmware -ne "uefi")) {
    throw "-NoCdrom needs -DiskPath and -Firmware uefi"
}

if ($Firmware -eq "uefi" -and $Edition -ne "modern") {
    throw "UEFI boot is only supported by the Modern edition"
}
if (-not (Test-Path $Iso)) {
    throw "missing ISO: $Iso (run scripts/build.ps1 first)"
}
if ($Memory -le 0) {
    $Memory = if ($Edition -eq "modern") { 256 } else { 64 }
}
if ($Commands) {
    # Accept both -Commands a,b and an explicit PowerShell array.
    $Commands = @($Commands | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
}
if ($Commands -and $Commands.Count -gt 0) {
    $Headless = $true
}
if ($Headless -and (-not $Commands -or $Commands.Count -eq 0)) {
    $Commands = @("exit")
}

function Find-QemuDir {
    param([string]$Explicit)

    $candidates = @()
    if ($Explicit) { $candidates += $Explicit }
    if ($env:QEMU_DIR) { $candidates += $env:QEMU_DIR }
    $candidates += (Join-Path $env:USERPROFILE "scoop\apps\qemu\current")
    $candidates += "C:\Program Files\qemu"

    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path (Join-Path $candidate "qemu-system-x86_64.exe"))) {
            return (Resolve-Path $candidate).Path
        }
    }

    $onPath = Get-Command "qemu-system-x86_64.exe" -ErrorAction SilentlyContinue
    if ($onPath) {
        return (Split-Path $onPath.Source)
    }

    throw "QEMU was not found. Pass -QemuDir or set QEMU_DIR."
}

$QemuRoot = Find-QemuDir $QemuDir
$QemuExe = if ($Edition -eq "modern") {
    Join-Path $QemuRoot "qemu-system-x86_64.exe"
} else {
    Join-Path $QemuRoot "qemu-system-i386.exe"
}
if (-not (Test-Path $QemuExe)) {
    throw "missing QEMU executable: $QemuExe"
}

if (-not $SerialPath) {
    $SerialPath = Join-Path $Root "dist\serial-$Edition-$(if ($Firmware -eq 'uefi') { 'uefi' } else { 'bios' }).txt"
}
$SerialDir = Split-Path $SerialPath -Parent
if ($SerialDir) {
    New-Item -ItemType Directory -Force -Path $SerialDir | Out-Null
}
Remove-Item $SerialPath -ErrorAction SilentlyContinue

$arguments = @("-m", "$Memory", "-no-reboot")
if (-not $NoCdrom) {
    $arguments = @("-cdrom", $Iso) + $arguments
}

if ($Headless) {
    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()

    $listener = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $monitorPort = ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    $listener.Stop()

    $arguments += @("-display", "none")
    $arguments += @("-serial", "tcp:127.0.0.1:$port,server=on,wait=on")
    $arguments += @("-monitor", "tcp:127.0.0.1:$monitorPort,server=on,wait=off")
    $arguments += @("-device", "isa-debug-exit,iobase=0xf4,iosize=0x04")
} else {
    $arguments += @("-serial", "stdio")
}

$varsCopy = $null
if ($DiskPath) {
    if (-not (Test-Path -LiteralPath $DiskPath)) {
        throw "missing disk image: $DiskPath (create a raw image first)"
    }
    $DiskPath = (Resolve-Path -LiteralPath $DiskPath).Path
    if ((Get-Item -LiteralPath $DiskPath).Length -lt 512) {
        throw "disk image is too small: $DiskPath"
    }
}
if ($Firmware -eq "uefi") {
    $share = Join-Path $QemuRoot "share"
    $code = Join-Path $share "edk2-x86_64-code.fd"
    $varsTemplate = Join-Path $share "edk2-x86_64-vars.fd"
    if (-not (Test-Path $varsTemplate)) {
        $varsTemplate = Join-Path $share "edk2-i386-vars.fd"
    }
    if (-not (Test-Path $code) -or -not (Test-Path $varsTemplate)) {
        throw "OVMF firmware not found under $share"
    }

    $varsCopy = Join-Path ([System.IO.Path]::GetTempPath()) "nano-os-vars-$PID.fd"
    Copy-Item $varsTemplate $varsCopy -Force

    $arguments = @(
        "-machine", "q35",
        "-drive", "if=pflash,format=raw,readonly=on,file=$code",
        "-drive", "if=pflash,format=raw,file=$varsCopy"
    ) + $arguments
    if ($DiskPath) {
        $arguments += @(
            "-device", "piix3-ide,id=ide",
            "-drive", "file=$DiskPath,format=raw,if=none,id=d0",
            "-device", "ide-hd,drive=d0,bus=ide.0"
        )
    }
} elseif ($DiskPath) {
    $arguments += @("-drive", "file=$DiskPath,format=raw,if=ide,index=0,media=disk")
}
if ($DiskPath -and -not $NoCdrom) {
    # Boot the ISO first even if the disk carries an installed system.
    $arguments += @("-boot", "order=d")
}

Write-Host "Nano OS QEMU"
Write-Host "  Edition  : $Edition"
Write-Host "  Firmware : $Firmware"
Write-Host "  ISO      : $(if ($NoCdrom) { 'none (booting the disk)' } else { $Iso })"
if ($DiskPath) {
    Write-Host "  Disk     : $DiskPath (IDE primary master, raw, ATA PIO)"
}
Write-Host "  Memory   : $Memory MiB"
Write-Host "  QEMU     : $QemuExe"
if ($Headless) {
    Write-Host "  Serial   : $SerialPath (TCP port $port)"
    Write-Host "  Commands : $($Commands -join ', ')"
} else {
    Write-Host "  Serial   : stdio (type shell commands in this terminal)"
}
Write-Host ""

if (-not $Headless) {
    try {
        & $QemuExe @arguments
        exit $LASTEXITCODE
    }
    finally {
        if ($varsCopy -and (Test-Path $varsCopy)) {
            Remove-Item $varsCopy -Force -ErrorAction SilentlyContinue
        }
    }
}

$argumentLine = ($arguments | ForEach-Object {
    if ($_ -match '\s') { '"' + $_ + '"' } else { $_ }
}) -join ' '
$startInfo = New-Object System.Diagnostics.ProcessStartInfo
$startInfo.FileName = $QemuExe
$startInfo.Arguments = $argumentLine
$startInfo.UseShellExecute = $false
$startInfo.CreateNoWindow = $true
$process = New-Object System.Diagnostics.Process
$process.StartInfo = $startInfo
$bootClock = [System.Diagnostics.Stopwatch]::StartNew()
[void]$process.Start()

$client = $null
$connectDeadline = [DateTime]::UtcNow.AddSeconds(30)
while ([DateTime]::UtcNow -lt $connectDeadline) {
    if ($process.HasExited) { break }
    $candidate = $null
    try {
        $candidate = New-Object System.Net.Sockets.TcpClient
        $candidate.Connect("127.0.0.1", $port)
        $client = $candidate
        break
    }
    catch {
        if ($candidate) { $candidate.Dispose() }
        Start-Sleep -Milliseconds 100
    }
}

if (-not $client) {
    if (-not $process.HasExited) {
        try { $process.Kill() } catch {}
    }
    Write-Host "FAIL: could not connect to the QEMU serial socket" -ForegroundColor Red
    exit 1
}

$stream = $client.GetStream()
$log = New-Object System.Text.StringBuilder

function Read-Pending {
    while ($stream.DataAvailable) {
        $buffer = New-Object byte[] 4096
        $read = $stream.Read($buffer, 0, $buffer.Length)
        if ($read -le 0) { break }
        [void]$log.Append([System.Text.Encoding]::ASCII.GetString($buffer, 0, $read))
    }
}

function Wait-Marker {
    param([int]$From, [string]$Marker, [int]$Seconds)

    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        Read-Pending
        if ($log.Length -gt $From) {
            $tail = $log.ToString($From, $log.Length - $From)
            if ($tail.Contains($Marker)) { return $true }
        }
        if ($process.HasExited) { return $false }
        Start-Sleep -Milliseconds 50
    }
    return $false
}

$ok = $true
if (-not (Wait-Marker -From 0 -Marker "nano> " -Seconds $TimeoutSeconds)) {
    Write-Host "FAIL: shell prompt did not appear" -ForegroundColor Red
    $ok = $false
} else {
    # QEMU launch to shell prompt: firmware, bootloader and kernel together.
    Write-Host "  Prompt   : $($bootClock.ElapsedMilliseconds) ms after QEMU start"
}

# Type on the emulated PS/2 keyboard through QEMU's monitor.  This is a real
# IRQ1/IOAPIC path test: the kernel must decode the scancodes, ring-buffer the
# characters and echo them back on the serial console.
if ($ok -and $SendKeys) {
    $keyNames = @{
        "`r" = "ret"; "`n" = "ret"; " " = "spc"; "-" = "minus"; "=" = "equal"
        "." = "dot"; "," = "comma"; "/" = "slash"; "\" = "backslash"
        ";" = "semicolon"; "'" = "apostrophe"; "[" = "bracket_left"
        "]" = "bracket_right"; "``" = "grave_accent"; "`t" = "tab"
    }

    $monitor = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $monitor = New-Object System.Net.Sockets.TcpClient
            $monitor.Connect("127.0.0.1", $monitorPort)
            break
        }
        catch {
            if ($monitor) { $monitor.Dispose() }
            $monitor = $null
            Start-Sleep -Milliseconds 100
        }
    }

    if (-not $monitor) {
        Write-Host "FAIL: could not connect to the QEMU monitor" -ForegroundColor Red
        $ok = $false
    } else {
        $monitorStream = $monitor.GetStream()
        $before = $log.Length
        foreach ($character in $SendKeys.ToCharArray()) {
            $name = [string]$character
            if ($keyNames.ContainsKey($name)) {
                $name = $keyNames[$name]
            } elseif ($character -cmatch '^[A-Z]$') {
                $name = "shift-" + $name.ToLowerInvariant()
            }
            $line = [System.Text.Encoding]::ASCII.GetBytes("sendkey $name`n")
            $monitorStream.Write($line, 0, $line.Length)
            $monitorStream.Flush()
            Start-Sleep -Milliseconds 60
        }
        # Let QEMU consume the last key before the monitor socket closes.
        Start-Sleep -Milliseconds 300
        if (-not (Wait-Marker -From $before -Marker "nano> " -Seconds $TimeoutSeconds)) {
            Write-Host "FAIL: keyboard input was not accepted" -ForegroundColor Red
            $ok = $false
        } else {
            Write-Host "  Keyboard : sent '$($SendKeys -replace "`r", '\r' -replace "`n", '\n')' via PS/2" -ForegroundColor Green
        }
        try { $monitor.Close() } catch {}
    }
}

# Move the emulated PS/2 mouse and click its left button through QEMU's
# monitor, then leave time for the IRQ12 handler to drain the packets.
if ($ok -and $MouseTest) {
    $monitor = $null
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ([DateTime]::UtcNow -lt $deadline) {
        try {
            $monitor = New-Object System.Net.Sockets.TcpClient
            $monitor.Connect("127.0.0.1", $monitorPort)
            break
        }
        catch {
            if ($monitor) { $monitor.Dispose() }
            $monitor = $null
            Start-Sleep -Milliseconds 100
        }
    }

    if (-not $monitor) {
        Write-Host "FAIL: could not connect to the QEMU monitor for the mouse test" -ForegroundColor Red
        $ok = $false
    } else {
        $monitorStream = $monitor.GetStream()
        foreach ($mouseCommand in @("mouse_move 40 25", "mouse_move 10 -5", "mouse_button 1", "mouse_button 0")) {
            $line = [System.Text.Encoding]::ASCII.GetBytes("$mouseCommand`n")
            $monitorStream.Write($line, 0, $line.Length)
            $monitorStream.Flush()
            Start-Sleep -Milliseconds 100
        }
        Start-Sleep -Milliseconds 300
        Write-Host "  Mouse    : sent two moves and a left click via PS/2" -ForegroundColor Green
        try { $monitor.Close() } catch {}
    }
}

if ($ok) {
    foreach ($command in $Commands) {
        $before = $log.Length
        $bytes = [System.Text.Encoding]::ASCII.GetBytes("$command`r")
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush()

        if ($command -match '^(exit|quit|halt)$') {
            break
        }

        if (-not (Wait-Marker -From $before -Marker "nano> " -Seconds $TimeoutSeconds)) {
            Write-Host "WARN: no prompt after command '$command'" -ForegroundColor Yellow
            break
        }
    }
}

$exitDeadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
while (-not $process.HasExited -and [DateTime]::UtcNow -lt $exitDeadline) {
    Read-Pending
    Start-Sleep -Milliseconds 50
}

if (-not $process.HasExited) {
    try { $process.Kill() } catch {}
    Read-Pending
    $exitCode = 124
    Write-Host "TIMEOUT after $TimeoutSeconds s" -ForegroundColor Red
} else {
    Read-Pending
    $process.WaitForExit()
    $exitCode = $process.ExitCode
}

try { $client.Close() } catch {}
Set-Content -Path $SerialPath -Value $log.ToString() -Encoding ASCII -NoNewline
if ($varsCopy -and (Test-Path $varsCopy)) {
    Remove-Item $varsCopy -Force -ErrorAction SilentlyContinue
}

Write-Host "QEMU exit code: $exitCode"
if ($exitCode -eq 33) {
    Write-Host "Kernel reported a successful boot."
}
exit $exitCode
