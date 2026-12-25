//! The loadable module file format (`.nko`).
//!
//! A 32-byte header, the initialised bytes of the image, then one `u32` offset
//! per pointer that needs the load address added to it.  The text comes first
//! and ends on a page boundary so it can be mapped read-only and executable.

use crate::abi::ABI_VERSION;

pub const MAGIC: &[u8; 4] = b"NKO1";
pub const HEADER: usize = 32;
pub const PAGE: usize = 4096;
/// Largest module the loader accepts, in memory.
pub const MAX_MEMORY: usize = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Truncated,
    NotAModule,
    WrongAbi,
    BadLayout,
    Corrupt,
}

impl Error {
    pub fn message(&self) -> &'static str {
        match self {
            Error::Truncated => "the module file is truncated",
            Error::NotAModule => "not a module file",
            Error::WrongAbi => "built for another module ABI",
            Error::BadLayout => "invalid module layout",
            Error::Corrupt => "module checksum mismatch",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Module<'a> {
    /// Bytes of executable pages at the start of the image.
    pub text: usize,
    /// Bytes of the loaded image, including zero-initialised data.
    pub memory: usize,
    pub entry: usize,
    pub data: &'a [u8],
    relocations: &'a [u8],
}

impl Module<'_> {
    pub fn relocations(&self) -> impl Iterator<Item = usize> + '_ {
        self.relocations
            .chunks_exact(4)
            .map(|word| u32::from_le_bytes([word[0], word[1], word[2], word[3]]) as usize)
    }
}

pub fn checksum(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0x811C_9DC5, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}

fn word(bytes: &[u8], index: usize) -> usize {
    let at = index * 4;
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

/// Total file length announced by a header.
pub fn length(header: &[u8]) -> Result<usize, Error> {
    if header.len() < HEADER {
        return Err(Error::Truncated);
    }
    if &header[..4] != MAGIC {
        return Err(Error::NotAModule);
    }
    let (data, relocations) = (word(header, 3), word(header, 6));
    if data > MAX_MEMORY || relocations > MAX_MEMORY / 8 {
        return Err(Error::BadLayout);
    }
    Ok(HEADER + data + relocations * 4)
}

/// Validate a module file.  Trailing bytes are ignored.
pub fn parse(file: &[u8]) -> Result<Module<'_>, Error> {
    let total = length(file)?;
    let file = file.get(..total).ok_or(Error::Truncated)?;
    if word(file, 1) != ABI_VERSION as usize {
        return Err(Error::WrongAbi);
    }
    let (text, size, memory) = (word(file, 2), word(file, 3), word(file, 4));
    let (entry, count) = (word(file, 5), word(file, 6));
    if checksum(&file[HEADER..]) as usize != word(file, 7) {
        return Err(Error::Corrupt);
    }
    if text == 0 || text % PAGE != 0 || size > memory || memory > MAX_MEMORY || text > memory || entry >= text {
        return Err(Error::BadLayout);
    }
    let module = Module {
        text,
        memory,
        entry,
        data: &file[HEADER..HEADER + size],
        relocations: &file[HEADER + size..HEADER + size + count * 4],
    };
    // Relocations patch writable data only, never the code.
    if module
        .relocations()
        .any(|at| at < text || at.checked_add(8).is_none_or(|end| end > size))
    {
        return Err(Error::BadLayout);
    }
    Ok(module)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(relocation: u32) -> [u8; HEADER + PAGE + 8 + 4] {
        let mut file = [0; HEADER + PAGE + 8 + 4];
        file[..4].copy_from_slice(MAGIC);
        let size = (PAGE + 8) as u32;
        for (index, value) in [ABI_VERSION, PAGE as u32, size, size + 16, 0, 1].iter().enumerate() {
            file[4 + index * 4..8 + index * 4].copy_from_slice(&value.to_le_bytes());
        }
        file[HEADER + PAGE + 8..].copy_from_slice(&relocation.to_le_bytes());
        let check = checksum(&file[HEADER..]);
        file[28..32].copy_from_slice(&check.to_le_bytes());
        file
    }

    #[test]
    fn accepts_a_valid_module_and_rejects_damage() {
        let good = file(PAGE as u32);
        let module = parse(&good).unwrap();
        assert_eq!(module.text, PAGE);
        assert!(module.relocations().eq([PAGE]));

        let mut damaged = good;
        damaged[HEADER] ^= 1;
        assert_eq!(parse(&damaged).unwrap_err(), Error::Corrupt);
        let mut other_abi = good;
        other_abi[4] = 9;
        assert_eq!(parse(&other_abi).unwrap_err(), Error::WrongAbi);
        assert_eq!(parse(&good[..100]).unwrap_err(), Error::Truncated);
    }

    #[test]
    fn refuses_to_patch_code_or_outside_the_image() {
        for at in [0, PAGE as u32 + 4, u32::MAX] {
            assert_eq!(parse(&file(at)).unwrap_err(), Error::BadLayout);
        }
    }
}
