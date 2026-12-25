//! Convert a position-independent x86-64 module ELF into the `.nko` format
//! described in `nano_module::image`.

use nano_module::abi::ABI_VERSION;
use nano_module::{ed25519, image};

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const SHT_RELA: u32 = 4;
const R_X86_64_RELATIVE: u32 = 8;
const PAGE: usize = 4096;

fn read<const N: usize>(elf: &[u8], at: usize) -> Result<[u8; N], String> {
    at.checked_add(N)
        .and_then(|end| elf.get(at..end))
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "truncated ELF".to_string())
}

fn u16_at(elf: &[u8], at: usize) -> Result<usize, String> {
    Ok(u16::from_le_bytes(read(elf, at)?) as usize)
}

fn u32_at(elf: &[u8], at: usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(read(elf, at)?))
}

fn u64_at(elf: &[u8], at: usize) -> Result<usize, String> {
    Ok(u64::from_le_bytes(read(elf, at)?) as usize)
}

pub fn pack(elf: &[u8], seed: &[u8; 32]) -> Result<Vec<u8>, String> {
    if elf.get(..5) != Some(b"\x7fELF\x02") || u16_at(elf, 18)? != 62 {
        return Err("not an x86-64 ELF".into());
    }
    let entry = u64_at(elf, 24)?;
    let (ph, ph_size, ph_count) = (u64_at(elf, 32)?, u16_at(elf, 54)?, u16_at(elf, 56)?);
    let (sh, sh_size, sh_count) = (u64_at(elf, 40)?, u16_at(elf, 58)?, u16_at(elf, 60)?);

    let mut memory_image = Vec::new();
    let mut memory = 0;
    let mut text = 0;
    for index in 0..ph_count {
        let header = ph + index * ph_size;
        if u32_at(elf, header)? != PT_LOAD {
            continue;
        }
        let flags = u32_at(elf, header + 4)?;
        let offset = u64_at(elf, header + 8)?;
        let address = u64_at(elf, header + 16)?;
        let file_size = u64_at(elf, header + 32)?;
        let memory_size = u64_at(elf, header + 40)?;
        if address + memory_size > 1024 * 1024 || file_size > memory_size {
            return Err("module segment is out of range".into());
        }
        if flags & PF_X != 0 {
            text = text.max((address + memory_size).div_ceil(PAGE) * PAGE);
        }
        let bytes = elf
            .get(offset..offset + file_size)
            .ok_or("truncated ELF segment")?;
        if memory_image.len() < address + file_size {
            memory_image.resize(address + file_size, 0);
        }
        memory_image[address..address + file_size].copy_from_slice(bytes);
        memory = memory.max(address + memory_size);
    }

    let mut relocations = Vec::new();
    for index in 0..sh_count {
        let header = sh + index * sh_size;
        if u32_at(elf, header + 4)? != SHT_RELA {
            continue;
        }
        let (offset, size) = (u64_at(elf, header + 24)?, u64_at(elf, header + 32)?);
        for at in (offset..offset + size).step_by(24) {
            let target = u64_at(elf, at)?;
            let kind = u32_at(elf, at + 8)?;
            if kind != R_X86_64_RELATIVE {
                return Err(format!("unsupported relocation type {}", kind));
            }
            if target < text {
                return Err("relocation inside the code".into());
            }
            // Store the link-time value; the loader adds the load address.
            let addend = u64_at(elf, at + 16)? as u64;
            if memory_image.len() < target + 8 {
                memory_image.resize(target + 8, 0);
            }
            memory_image[target..target + 8].copy_from_slice(&addend.to_le_bytes());
            relocations.extend_from_slice(&(target as u32).to_le_bytes());
        }
    }
    if text == 0 || entry >= text || memory_image.len() < text {
        memory_image.resize(memory_image.len().max(text), 0);
        if text == 0 || entry >= text {
            return Err("module has no usable code segment".into());
        }
    }
    memory = memory.max(memory_image.len());

    let mut body = memory_image.clone();
    body.extend_from_slice(&relocations);
    let checksum = image::checksum(&body);
    let mut file = image::MAGIC.to_vec();
    for value in [
        ABI_VERSION,
        text as u32,
        memory_image.len() as u32,
        memory as u32,
        entry as u32,
        (relocations.len() / 4) as u32,
        checksum,
    ] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&body);
    let signature = ed25519::sign(seed, &file);
    file.extend_from_slice(&signature);
    Ok(file)
}
