//! `tool.crc32`: the CRC-32 of the given text.  Shipped only as a package.

#![no_std]
#![no_main]

use core::fmt::Write;

#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    loop {
        core::hint::spin_loop();
    }
}

struct Output<'a> {
    buffer: &'a mut [u8],
    length: usize,
}

impl Write for Output<'_> {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let count = text.len().min(self.buffer.len() - self.length);
        self.buffer[self.length..self.length + count].copy_from_slice(&text.as_bytes()[..count]);
        self.length += count;
        Ok(())
    }
}

#[no_mangle]
#[link_section = ".text.entry"]
pub extern "C" fn nmod_entry(
    input: *const u8,
    length: usize,
    out: *mut u8,
    capacity: usize,
) -> usize {
    // The kernel passes a readable input and a writable output buffer.
    let (input, buffer) = unsafe {
        (
            core::slice::from_raw_parts(input, length),
            core::slice::from_raw_parts_mut(out, capacity),
        )
    };
    let mut crc = !0u32;
    for &byte in input {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    let mut output = Output { buffer, length: 0 };
    let _ = write!(output, "crc32 {:#010x} ({} bytes)", !crc, length);
    output.length
}
