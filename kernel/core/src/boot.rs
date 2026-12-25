//! Small presentation helpers for the boot report.

use crate::{println, VERSION};

pub fn print_banner(edition: &str, architecture: &str) {
    println!();
    println!("============================================================");
    println!("  Nano OS {}", VERSION);
    println!("  {} / {}", edition, architecture);
    println!("  Phase 26 - disk installer, installed-disk boot and persisted module selection");
    println!("============================================================");
    println!();
}

pub fn print_key_value(key: &str, value: &str) {
    println!("  {:<12}: {}", key, value);
}

pub fn print_section(title: &str) {
    println!();
    println!("{}", title);
    println!("------------------------------------------------------------");
}
