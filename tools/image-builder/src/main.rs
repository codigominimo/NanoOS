//! Nano OS image builder.
//!
//! The image builder uses a deliberately small toolchain: this host program writes a
//! BIOS/UEFI hybrid ISO directly, without xorriso or mkisofs.  It accepts a
//! flat ISO root directory (the kernel and Limine config) and an
//! optional UEFI root directory that is packed into a FAT16 El Torito image.

mod fat16;
mod iso9660;
mod pack;
mod package;

use std::fs;
use std::path::{Path, PathBuf};

const USAGE: &str = "\
nano-image-builder - build Nano OS El Torito ISO images

Usage:
  nano-image-builder --output <file.iso> --root <dir> --bios-boot <limine-bios-cd.bin>
                     [--efi-root <dir>] [--efi-sectors <n>] [--efi-image-out <path>]
                     [--volume-id <id>]

Options:
  --output <path>       Output ISO path.
  --root <dir>          Flat directory containing ISO root files (kernel, limine.conf).
  --bios-boot <path>    limine-bios-cd.bin from the Limine binary release.
  --efi-root <dir>      Directory packed into a FAT16 El Torito EFI image.
  --efi-sectors <n>     Size of the FAT16 image in 512-byte sectors (default: 16384).
  --efi-image-out <p>   Also write the FAT16 image to this file.
  --volume-id <id>      ISO volume identifier (default: NANO_OS).
  -h, --help            Show this help.
";

struct Args {
    output: PathBuf,
    root: PathBuf,
    bios_boot: PathBuf,
    efi_root: Option<PathBuf>,
    efi_sectors: usize,
    efi_image_out: Option<PathBuf>,
    volume_id: String,
}

fn parse_args() -> Result<Args, String> {
    let mut output = None;
    let mut root = None;
    let mut bios_boot = None;
    let mut efi_root = None;
    let mut efi_sectors = fat16::DEFAULT_SECTORS;
    let mut efi_image_out = None;
    let mut volume_id = String::from("NANO_OS");

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{}", USAGE);
                std::process::exit(0);
            }
            "--output" => output = Some(PathBuf::from(expect_value(&mut args, "--output")?)),
            "--root" => root = Some(PathBuf::from(expect_value(&mut args, "--root")?)),
            "--bios-boot" => {
                bios_boot = Some(PathBuf::from(expect_value(&mut args, "--bios-boot")?))
            }
            "--efi-root" => efi_root = Some(PathBuf::from(expect_value(&mut args, "--efi-root")?)),
            "--efi-sectors" => {
                efi_sectors = expect_value(&mut args, "--efi-sectors")?
                    .parse()
                    .map_err(|_| "--efi-sectors needs a number")?
            }
            "--efi-image-out" => {
                efi_image_out = Some(PathBuf::from(expect_value(&mut args, "--efi-image-out")?))
            }
            "--volume-id" => volume_id = expect_value(&mut args, "--volume-id")?,
            other => return Err(format!("unknown argument '{}'", other)),
        }
    }

    Ok(Args {
        output: output.ok_or("missing --output")?,
        root: root.ok_or("missing --root")?,
        bios_boot: bios_boot.ok_or("missing --bios-boot")?,
        efi_root,
        efi_sectors,
        efi_image_out,
        volume_id,
    })
}

fn expect_value(args: &mut impl Iterator<Item = String>, option: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("option {} requires a value", option))
}

fn read_flat_root(root: &Path) -> Result<Vec<iso9660::RootFile>, String> {
    let mut files = Vec::new();
    let entries = fs::read_dir(root)
        .map_err(|error| format!("cannot read ISO root '{}': {}", root.display(), error))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read ISO root entry: {}", error))?;
        let path = entry.path();
        let metadata = entry
            .metadata()
            .map_err(|error| format!("cannot stat '{}': {}", path.display(), error))?;
        if metadata.is_dir() {
            return Err(format!(
                "ISO root must be flat; found directory '{}'",
                path.display()
            ));
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let data = fs::read(&path)
            .map_err(|error| format!("cannot read '{}': {}", path.display(), error))?;
        files.push(iso9660::RootFile { name, data });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

fn read_tree(
    current: &Path,
    prefix: &str,
    files: &mut Vec<fat16::FatInputFile>,
) -> Result<(), String> {
    let entries = fs::read_dir(current)
        .map_err(|error| format!("cannot read '{}': {}", current.display(), error))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read directory entry: {}", error))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{}/{}", prefix, name)
        };
        let metadata = entry
            .metadata()
            .map_err(|error| format!("cannot stat '{}': {}", path.display(), error))?;
        if metadata.is_dir() {
            read_tree(&path, &relative, files)?;
        } else {
            let data = fs::read(&path)
                .map_err(|error| format!("cannot read '{}': {}", path.display(), error))?;
            files.push(fat16::FatInputFile {
                path: relative,
                data,
            });
        }
    }
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("nano-image-builder: {}", error);
        std::process::exit(1);
    }
}

/// A signing seed is 32 secret bytes; it is never printed.
fn read_seed(path: &str) -> Result<[u8; 32], String> {
    fs::read(path)
        .map_err(|error| format!("cannot read '{}': {}", path, error))?
        .try_into()
        .map_err(|_| format!("'{}' is not a 32-byte signing seed", path))
}

fn write_public_key(seed: &str, output: &str) -> Result<(), String> {
    let key = nano_module::ed25519::public_key(&read_seed(seed)?);
    fs::write(output, key).map_err(|error| format!("cannot write '{}': {}", output, error))
}

fn pack_module(input: &str, output: &str, seed: &str) -> Result<(), String> {
    let elf = fs::read(input).map_err(|error| format!("cannot read '{}': {}", input, error))?;
    let module = pack::pack(&elf, &read_seed(seed)?)?;
    fs::write(output, &module)
        .map_err(|error| format!("cannot write '{}': {}", output, error))?;
    println!("Module        : {} ({} bytes)", output, module.len());
    Ok(())
}

fn run() -> Result<(), String> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["pack-module", input, output, seed] => return pack_module(input, output, seed),
        ["public-key", seed, output] => return write_public_key(seed, output),
        ["make-package", manifest, elf, seed, output] => {
            return package::make(manifest, elf, &read_seed(seed)?, output)
        }
        ["add-package", disk, file] => return package::add(disk, file),
        _ => {}
    }
    let args = parse_args()?;

    let root_files = read_flat_root(&args.root)?;
    if root_files.is_empty() {
        return Err(format!("ISO root '{}' is empty", args.root.display()));
    }

    let bios_boot = fs::read(&args.bios_boot).map_err(|error| {
        format!(
            "cannot read BIOS boot image '{}': {}",
            args.bios_boot.display(),
            error
        )
    })?;

    let efi_image = match &args.efi_root {
        Some(path) => {
            let mut files = Vec::new();
            read_tree(path, "", &mut files)?;
            if files.is_empty() {
                return Err(format!("EFI root '{}' is empty", path.display()));
            }
            Some(fat16::build(&files, "NANO_OS", args.efi_sectors)?)
        }
        None => None,
    };

    if let (Some(path), Some(image)) = (&args.efi_image_out, &efi_image) {
        fs::write(path, image)
            .map_err(|error| format!("cannot write '{}': {}", path.display(), error))?;
    }

    let options = iso9660::IsoOptions {
        volume_id: &args.volume_id,
        bios_boot: &bios_boot,
        efi_boot: efi_image.as_deref(),
    };
    let image = iso9660::build(&root_files, &options)?;

    if let Some(parent) = args.output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("cannot create output directory '{}': {}", parent.display(), error)
            })?;
        }
    }
    fs::write(&args.output, &image)
        .map_err(|error| format!("cannot write '{}': {}", args.output.display(), error))?;

    println!("Nano OS image builder");
    println!("  Output      : {}", args.output.display());
    println!("  Volume id   : {}", args.volume_id);
    println!("  ISO files   : {}", root_files.len());
    println!("  BIOS boot   : {} bytes", bios_boot.len());
    if let Some(efi) = &efi_image {
        println!("  UEFI FAT    : {} bytes", efi.len());
    } else {
        println!("  UEFI FAT    : (not requested)");
    }
    println!("  Image size  : {} bytes ({} sectors)", image.len(), image.len() / 2048);
    Ok(())
}
