//! A local package (`.npk`): a manifest and a loadable module, signed as one so
//! neither the code nor what it declares can be swapped.
//!
//! `NPK1`, the manifest length, the module length, the manifest text, the
//! module file and an Ed25519 signature of everything before it.

use crate::ed25519;
use crate::manifest::Manifest;

pub const MAGIC: &[u8; 4] = b"NPK1";
pub const HEADER: usize = 12;
pub const SIGNATURE: usize = 64;
pub const MAX_MANIFEST: usize = 512;
/// Packages may only add modules under this prefix, so they cannot pose as
/// part of the system.
pub const PREFIX: &str = "tool.";

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NotAPackage,
    Truncated,
    BadSignature,
    BadManifest,
}

impl Error {
    pub fn message(&self) -> &'static str {
        match self {
            Error::NotAPackage => "not a package",
            Error::Truncated => "the package is truncated",
            Error::BadSignature => "package signature is not valid",
            Error::BadManifest => "package manifest is not acceptable",
        }
    }
}

#[derive(Debug)]
pub struct Package<'a> {
    pub manifest: &'a str,
    pub module: &'a [u8],
}

fn word(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
}

/// Total file length announced by a header.
pub fn length(header: &[u8]) -> Result<usize, Error> {
    if header.len() < HEADER || &header[..4] != MAGIC {
        return Err(Error::NotAPackage);
    }
    let (manifest, module) = (word(header, 4), word(header, 8));
    if manifest > MAX_MANIFEST || module > crate::image::MAX_MEMORY {
        return Err(Error::Truncated);
    }
    Ok(HEADER + manifest + module + SIGNATURE)
}

/// Check the signature, then the manifest.  Trailing bytes are ignored.
pub fn parse<'a>(file: &'a [u8], key: &[u8; 32]) -> Result<Package<'a>, Error> {
    let total = length(file)?;
    let file = file.get(..total).ok_or(Error::Truncated)?;
    let (signed, tail) = file.split_at(total - SIGNATURE);
    let mut signature = [0; SIGNATURE];
    signature.copy_from_slice(tail);
    if !ed25519::verify(key, signed, &signature) {
        return Err(Error::BadSignature);
    }
    let (manifest, module) = signed[HEADER..].split_at(word(file, 4));
    let manifest = core::str::from_utf8(manifest).map_err(|_| Error::BadManifest)?;
    let parsed = Manifest::parse(manifest).map_err(|_| Error::BadManifest)?;
    if !parsed.name.starts_with(PREFIX) {
        return Err(Error::BadManifest);
    }
    Ok(Package { manifest, module })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [5; 32];

    fn build(manifest: &str, out: &mut [u8; 256]) -> usize {
        let module = [1, 2, 3, 4];
        out[..4].copy_from_slice(MAGIC);
        out[4..8].copy_from_slice(&(manifest.len() as u32).to_le_bytes());
        out[8..12].copy_from_slice(&(module.len() as u32).to_le_bytes());
        let end = HEADER + manifest.len() + module.len();
        out[HEADER..HEADER + manifest.len()].copy_from_slice(manifest.as_bytes());
        out[HEADER + manifest.len()..end].copy_from_slice(&module);
        let signature = ed25519::sign(&SEED, &out[..end]);
        out[end..end + SIGNATURE].copy_from_slice(&signature);
        end + SIGNATURE
    }

    #[test]
    fn accepts_a_signed_tool_and_nothing_else() {
        let key = ed25519::public_key(&SEED);
        let good = "nmod 1\nname tool.x\nversion 1.0.0\nkind service\narch x86_64\n";
        let mut file = [0; 256];
        let length = build(good, &mut file);
        let package = parse(&file, &key).unwrap();
        assert_eq!(package.manifest, good);
        assert_eq!(package.module, [1, 2, 3, 4]);
        assert_eq!(parse(&file[..length - 1], &key).unwrap_err(), Error::Truncated);
        file[HEADER + 12] ^= 1;
        assert_eq!(parse(&file, &key).unwrap_err(), Error::BadSignature);

        let system = "nmod 1\nname core.x\nversion 1.0.0\nkind core\narch x86_64\n";
        build(system, &mut file);
        assert_eq!(parse(&file, &key).unwrap_err(), Error::BadManifest);
    }
}
