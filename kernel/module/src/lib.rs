//! Portable module contracts for Nano OS.
//!
//! This crate holds the parts of module management that do not depend on a
//! CPU architecture or on a running kernel, so they are tested on the host:
//! the versioned module manifest format, PCI enumeration over an abstract
//! configuration space, and dependency resolution with install/start/stop
//! bookkeeping.  It has no dependencies and never allocates.

#![no_std]
#![forbid(unsafe_code)]

pub mod abi;
pub mod ed25519;
pub mod image;
pub mod layout;
pub mod manifest;
pub mod package;
pub mod pci;
pub mod registry;
pub mod sha512;
