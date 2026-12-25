//! Test firmware for `flash --ram`, see `espflash/tests/data/README.md`.
//!
//! Prints `Hello from RAM! #<n> blob=ok` in a loop, without configuring the
//! console, so that its output only reaches the monitor if espflash left the
//! UART at the monitor's baud rate.

#![no_std]
#![no_main]

use core::{
    hint::black_box,
    ptr::{read_volatile, write_volatile},
};

include!(concat!(env!("OUT_DIR"), "/blob.rs"));

/// A segment that is not a multiple of 4 bytes long, checked by the firmware
#[unsafe(link_section = ".blob")]
#[used]
static BLOB: [u8; BLOB_LEN] = *include_bytes!(concat!(env!("OUT_DIR"), "/blob.bin"));

#[cfg(target_arch = "riscv32")]
core::arch::global_asm!(
    ".section .text.start",
    ".globl _start",
    "_start:",
    "la sp, _stack_top",
    "j main",
);

/// The ROM loader calls the entry point with a windowed call, on its stack
#[cfg(target_arch = "xtensa")]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    main()
}

#[cfg(feature = "uart")]
fn putc(byte: u8) {
    const UART0_FIFO: usize = 0x6000_0000;
    const UART0_STATUS: usize = 0x6000_001c;
    unsafe {
        // Wait for room in the 128-byte TX FIFO
        while (read_volatile(UART0_STATUS as *const u32) >> 16) & 0x3ff > 100 {}
        write_volatile(UART0_FIFO as *mut u32, u32::from(byte));
    }
}

#[cfg(feature = "usb")]
const USB_SERIAL_JTAG: usize = if cfg!(feature = "esp32s3") {
    0x6003_8000
} else {
    0x6000_f000
};

#[cfg(feature = "usb")]
fn putc(byte: u8) {
    const SERIAL_IN_EP_DATA_FREE: u32 = 1 << 1;
    let ep1 = USB_SERIAL_JTAG as *mut u32;
    let ep1_conf = (USB_SERIAL_JTAG + 4) as *mut u32;
    // Drop the byte if the host does not read, instead of blocking
    for _ in 0..100_000 {
        unsafe {
            if read_volatile(ep1_conf) & SERIAL_IN_EP_DATA_FREE != 0 {
                write_volatile(ep1, u32::from(byte));
                return;
            }
        }
    }
}

fn flush() {
    #[cfg(feature = "usb")]
    unsafe {
        const WR_DONE: u32 = 1 << 0;
        write_volatile((USB_SERIAL_JTAG + 4) as *mut u32, WR_DONE);
    }
}

fn print(text: &str) {
    text.bytes().for_each(putc);
}

fn print_decimal(value: u32) {
    if value >= 10 {
        print_decimal(value / 10);
    }
    putc(b'0' + (value % 10) as u8);
}

fn blob_hash() -> u32 {
    BLOB.iter().fold(0x811c_9dc5, |hash, byte| {
        (hash ^ u32::from(unsafe { read_volatile(byte) })).wrapping_mul(0x0100_0193)
    })
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    let mut count = 0;
    loop {
        // Before every line, so that the monitor runs before the first one
        for i in 0..1_000_000 {
            black_box(i);
        }

        count += 1;
        print("Hello from RAM! #");
        print_decimal(count);
        print(if blob_hash() == BLOB_HASH {
            " blob=ok\r\n"
        } else {
            " blob=BAD\r\n"
        });
        flush();
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
