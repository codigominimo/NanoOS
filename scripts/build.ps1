# Build Nano OS Legacy and Modern kernels and their bootable ISOs.
#
# Usage (from the repository root or anywhere):
#   powershell -ExecutionPolicy Bypass -File scripts/build.ps1
#   powershell -ExecutionPolicy Bypass -File scripts/build.ps1 -Profile dev
#
# Requirements: the pinned toolchain in rust-toolchain.toml (rustup will
# install it on first use) and network access the first time the Rust standard
# library sources are fetched.

param(
    [ValidateSet("dev", "release")]
    [string]$Profile = "release"
)

$ErrorActionPreference = "Stop"

$Root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $Root
try {
    $cargoProfileArg = if ($Profile -eq "release") { "--release" } else { "" }
    $targetProfileDir = if ($Profile -eq "release") { "release" } else { "debug" }
    $exeSuffix = if ($env:OS -eq "Windows_NT") { ".exe" } else { "" }

    function Invoke-Cargo {
        param([string[]]$CargoArgs)
        Write-Host "> cargo $($CargoArgs -join ' ')"
        # Run through cmd so stderr is merged into stdout.  Windows PowerShell
        # 5.1 turns native stderr into error records, which would otherwise make
        # a successful build look like a failure under "Stop".
        $commandLine = "cargo " + ($CargoArgs -join " ") + " 2>&1"
        & cmd /c $commandLine | ForEach-Object { Write-Host $_ }
        if ($LASTEXITCODE -ne 0) {
            throw "cargo failed with exit code $LASTEXITCODE"
        }
    }

    $buildArgs = @(
        "-Z", "build-std=core,compiler_builtins",
        "-Z", "build-std-features=compiler-builtins-mem"
    )
    if ($cargoProfileArg) { $buildArgs += $cargoProfileArg }

    Write-Host "=== Nano OS build ($Profile) ==="

    # Build the ring-3 programs (nano-user, nano-helper and nano-cat) for each
    # target first so the kernels can embed all three ELFs in the read-only
    # initrd with include_bytes! via nano-core's build script.  The
    # plain RUSTFLAGS variable replaces the kernel linker flags from
    # .cargo/config.toml (target-scoped flags would be appended instead).
    $env:RUSTFLAGS = "-C linker=rust-lld -C link-arg=-nostdlib -C link-arg=-Tkernel/user/linker-x86.ld -C link-arg=-zmax-page-size=0x1000 -C relocation-model=static -C code-model=small -C target-cpu=i686"
    Invoke-Cargo (@("build", "-p", "nano-user", "--target", "i686-unknown-none") + $buildArgs)
    $env:RUSTFLAGS = "-C linker=rust-lld -C link-arg=-nostdlib -C link-arg=-Tkernel/user/linker-x86_64.ld -C link-arg=-zmax-page-size=0x1000 -C relocation-model=static -C code-model=small -C target-cpu=x86-64"
    Invoke-Cargo (@("build", "-p", "nano-user", "--target", "x86_64-unknown-none") + $buildArgs)
    # The loadable desktop module: position independent, packed later.
    $env:RUSTFLAGS = "-C linker=rust-lld -C link-arg=-nostdlib -C link-arg=-Tkernel/desktop/linker.ld -C link-arg=-pie -C link-arg=--no-dynamic-linker -C link-arg=-zmax-page-size=0x1000 -C link-arg=-znorelro -C relocation-model=pic -C code-model=small"
    Invoke-Cargo (@("build", "-p", "nano-desktop", "--target", "x86_64-unknown-none") + $buildArgs)
    Invoke-Cargo (@("build", "-p", "nano-tool-crc32", "--target", "x86_64-unknown-none") + $buildArgs)
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue

    Invoke-Cargo (@("build", "-p", "nano-image-builder") + $(if ($cargoProfileArg) { @($cargoProfileArg) } else { @() }))
    $imageBuilder = Join-Path $Root "target\$targetProfileDir\nano-image-builder$exeSuffix"

    # Development signing key, generated once and kept out of git.  Kernels
    # embed the public half and load only modules signed with this seed.
    $keyDir = Join-Path $Root "keys"
    $seedFile = Join-Path $keyDir "module-dev.seed"
    if (-not (Test-Path $seedFile)) {
        New-Item -ItemType Directory -Force -Path $keyDir | Out-Null
        $seed = New-Object byte[] 32
        $random = [Security.Cryptography.RandomNumberGenerator]::Create()
        $random.GetBytes($seed)
        $random.Dispose()
        [IO.File]::WriteAllBytes($seedFile, $seed)
        Write-Host "New module signing key: $seedFile"
    }
    $env:NANO_MODULE_KEY = Join-Path $keyDir "module-dev.pub"
    & $imageBuilder public-key $seedFile $env:NANO_MODULE_KEY
    if ($LASTEXITCODE -ne 0) { throw "cannot derive the module public key" }

    Invoke-Cargo (@("build", "-p", "nano-kernel-legacy", "--target", "i686-unknown-none") + $buildArgs)
    Invoke-Cargo (@("build", "-p", "nano-kernel-modern", "--target", "x86_64-unknown-none") + $buildArgs)
    Remove-Item Env:NANO_MODULE_KEY

    $legacyKernel = Join-Path $Root "target\i686-unknown-none\$targetProfileDir\nano-kernel-legacy"
    $modernKernel = Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-kernel-modern"
    $legacyUser = Join-Path $Root "target\i686-unknown-none\$targetProfileDir\nano-user"
    $legacyHelper = Join-Path $Root "target\i686-unknown-none\$targetProfileDir\nano-helper"
    $legacyCat = Join-Path $Root "target\i686-unknown-none\$targetProfileDir\nano-cat"
    $modernUser = Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-user"
    $modernHelper = Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-helper"
    $modernCat = Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-cat"
    $biosBoot = Join-Path $Root "boot\limine\limine-bios-cd.bin"

    foreach ($path in @($legacyKernel, $modernKernel, $legacyUser, $legacyHelper, $legacyCat, $modernUser, $modernHelper, $modernCat, $imageBuilder, $biosBoot)) {
        if (-not (Test-Path $path)) {
            throw "missing build input: $path"
        }
    }

    $buildRoot = Join-Path $Root "build"
    $distRoot = Join-Path $Root "dist"
    $legacyIsoRoot = Join-Path $buildRoot "legacy\iso"
    $modernIsoRoot = Join-Path $buildRoot "modern\iso"
    $modernEfiRoot = Join-Path $buildRoot "modern\efi"

    Remove-Item -Recurse -Force $legacyIsoRoot, $modernIsoRoot, $modernEfiRoot -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path `
        $legacyIsoRoot, $modernIsoRoot, $distRoot, `
        (Join-Path $modernEfiRoot "EFI\BOOT") | Out-Null

    $desktopModule = Join-Path $buildRoot "modern\DESKTOP.NKO"
    & $imageBuilder pack-module (Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-desktop") $desktopModule $seedFile
    if ($LASTEXITCODE -ne 0) { throw "module packing failed" }
    # Packages are not part of any image; they are copied to installed disks.
    $packageDir = Join-Path $distRoot "packages"
    New-Item -ItemType Directory -Force -Path $packageDir | Out-Null
    & $imageBuilder make-package (Join-Path $Root "modules\packages\tool.crc32.nmod") (Join-Path $Root "target\x86_64-unknown-none\$targetProfileDir\nano-tool-crc32") $seedFile (Join-Path $packageDir "tool.crc32.npk")
    if ($LASTEXITCODE -ne 0) { throw "packaging failed" }
    Copy-Item $desktopModule (Join-Path $modernIsoRoot "DESKTOP.NKO")
    Copy-Item $desktopModule (Join-Path $modernEfiRoot "DESKTOP.NKO")

    # Legacy: Multiboot2 kernel + config at the ISO root.  Limine's BIOS CD
    # stage 3 (limine-bios.sys) must be present in the root of the volume.
    Copy-Item (Join-Path $Root "boot\legacy\limine.conf") (Join-Path $legacyIsoRoot "LIMINE.CONF")
    Copy-Item $legacyKernel (Join-Path $legacyIsoRoot "NANOKL.ELF")
    Copy-Item (Join-Path $Root "boot\limine\limine-bios.sys") (Join-Path $legacyIsoRoot "LIMINE-BIOS.SYS")

    # Modern: native Limine kernel + config at the ISO root (BIOS boot).
    Copy-Item (Join-Path $Root "boot\modern\limine.conf") (Join-Path $modernIsoRoot "LIMINE.CONF")
    Copy-Item $modernKernel (Join-Path $modernIsoRoot "NANOKM.ELF")
    Copy-Item (Join-Path $Root "boot\limine\limine-bios.sys") (Join-Path $modernIsoRoot "LIMINE-BIOS.SYS")

    # Modern UEFI: BOOTX64.EFI + config + kernel in a FAT16 El Torito image.
    Copy-Item (Join-Path $Root "boot\modern\limine.conf") (Join-Path $modernEfiRoot "LIMINE.CONF")
    Copy-Item $modernKernel (Join-Path $modernEfiRoot "NANOKM.ELF")
    Copy-Item (Join-Path $Root "boot\limine\BOOTX64.EFI") (Join-Path $modernEfiRoot "EFI\BOOT\BOOTX64.EFI")

    $legacyIso = Join-Path $distRoot "NanoOS-Legacy.iso"
    $modernIso = Join-Path $distRoot "NanoOS-Modern.iso"

    & $imageBuilder --output $legacyIso --root $legacyIsoRoot --bios-boot $biosBoot --volume-id NANO_OS_LEGACY
    if ($LASTEXITCODE -ne 0) { throw "legacy image builder failed" }

    $espImage = Join-Path $buildRoot "modern\NANOESP.IMG"
    & $imageBuilder --output $modernIso --root $modernIsoRoot --efi-root $modernEfiRoot --bios-boot $biosBoot --volume-id NANO_OS_MODERN
    if ($LASTEXITCODE -ne 0) { throw "modern image builder failed" }

    # The system partition an installation writes: no module, the installed
    # kernel reads it from the data partition only when it is selected.
    $installedRoot = Join-Path $buildRoot "installed\efi"
    Remove-Item -Recurse -Force $installedRoot -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path (Split-Path $installedRoot) | Out-Null
    Copy-Item -Recurse $modernEfiRoot $installedRoot
    Remove-Item (Join-Path $installedRoot "DESKTOP.NKO")
    Copy-Item (Join-Path $Root "boot\installed\limine.conf") (Join-Path $installedRoot "LIMINE.CONF")
    & $imageBuilder --output (Join-Path $buildRoot "installed\esp.iso") --root $legacyIsoRoot --efi-root $installedRoot --efi-image-out $espImage --bios-boot $biosBoot
    if ($LASTEXITCODE -ne 0) { throw "system partition image failed" }

    # Installer: the modern system plus the system partition as a boot module.
    $installerIsoRoot = Join-Path $buildRoot "installer\iso"
    $installerEfiRoot = Join-Path $buildRoot "installer\efi"
    Remove-Item -Recurse -Force $installerIsoRoot, $installerEfiRoot -ErrorAction SilentlyContinue
    New-Item -ItemType Directory -Force -Path $installerIsoRoot | Out-Null
    Copy-Item (Join-Path $modernIsoRoot "*") $installerIsoRoot
    Copy-Item -Recurse $modernEfiRoot $installerEfiRoot
    foreach ($dir in @($installerIsoRoot, $installerEfiRoot)) {
        Copy-Item (Join-Path $Root "boot\installer\limine.conf") (Join-Path $dir "LIMINE.CONF")
        Copy-Item $espImage (Join-Path $dir "NANOESP.IMG")
    }
    $installerIso = Join-Path $distRoot "NanoOS-Installer.iso"
    & $imageBuilder --output $installerIso --root $installerIsoRoot --efi-root $installerEfiRoot --efi-sectors 32768 --bios-boot $biosBoot --volume-id NANO_OS_INSTALL
    if ($LASTEXITCODE -ne 0) { throw "installer image builder failed" }

    Write-Host ""
    Write-Host "=== Build complete ==="
    Get-Item $legacyIso, $modernIso, $installerIso | ForEach-Object {
        Write-Host ("  {0,-24} {1,10:N0} bytes" -f $_.Name, $_.Length)
    }
    Write-Host ""
    Write-Host "Run in QEMU:"
    Write-Host "  powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition legacy"
    Write-Host "  powershell -ExecutionPolicy Bypass -File scripts/run-qemu.ps1 -Edition modern"
}
finally {
    Pop-Location
}
