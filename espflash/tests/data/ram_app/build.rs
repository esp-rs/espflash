//! Generates the linker script for the selected chip, and the `.blob`
//! segment with its expected hash.

use std::{env, fs, path::Path};

/// Length of the `.blob` segment: not a multiple of 4 bytes, and its last
/// block of 0x1800 bytes is 1 byte long
const BLOB_LEN: usize = 0x3001;

fn main() {
    let chips = [
        "esp32c2", "esp32c5", "esp32c6", "esp32c61", "esp32h2", "esp32s3",
    ];
    let enabled: Vec<_> = chips
        .iter()
        .filter(|chip| env::var_os(format!("CARGO_FEATURE_{}", chip.to_uppercase())).is_some())
        .collect();
    let [chip] = enabled[..] else {
        panic!("Enable exactly one chip feature, one of {chips:?}");
    };
    let usb = env::var_os("CARGO_FEATURE_USB").is_some();
    if usb == env::var_os("CARGO_FEATURE_UART").is_some() {
        panic!("Enable exactly one console feature, `uart` or `usb`");
    }
    if usb && *chip == "esp32c2" {
        panic!("The ESP32-C2 has no USB-Serial-JTAG");
    }

    // Code and data addresses, clear of the flash stub and its aliases in the
    // other bus, and of the memory the ROM uses
    let (code, data) = match *chip {
        "esp32c2" => (0x403a_0000, 0x403a_1000),
        "esp32c5" | "esp32c6" | "esp32h2" => (0x4082_0000, 0x4082_1000),
        "esp32c61" => (0x4083_0000, 0x4083_1000),
        // IRAM and DRAM. The application uses the ROM's stack.
        "esp32s3" => (0x403b_0000, 0x3fcc_8000),
        _ => unreachable!(),
    };

    let out = env::var("OUT_DIR").unwrap();
    let out = Path::new(&out);
    let link_x = include_str!("link.x.in")
        .replace("CODE_ORIGIN", &format!("{code:#x}"))
        .replace("DATA_ORIGIN", &format!("{data:#x}"));
    fs::write(out.join("link.x"), link_x).unwrap();

    let blob: Vec<u8> = (0..BLOB_LEN)
        .map(|i| (i * 31 + 7) as u8 ^ (i >> 8) as u8)
        .collect();
    fs::write(out.join("blob.bin"), &blob).unwrap();
    fs::write(
        out.join("blob.rs"),
        format!(
            "const BLOB_LEN: usize = {BLOB_LEN:#x};\nconst BLOB_HASH: u32 = {:#x};\n",
            fnv1a(&blob)
        ),
    )
    .unwrap();

    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=link.x.in");
}

fn fnv1a(data: &[u8]) -> u32 {
    data.iter().fold(0x811c_9dc5, |hash, &byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    })
}
