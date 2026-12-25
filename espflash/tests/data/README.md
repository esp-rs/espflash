The `$CHIP` elf files under this folder have been generated using `esp-generate@1.4.0`, `esp-hal@1.2.2`, `esp-println@0.18.0`, `esp-bootloader-esp-idf@0.6.0`, for `$CHIP` in `esp32`, `esp32c2`, `esp32c3`, `esp32c5`, `esp32c6`, `esp32c61`, `esp32h2`, `esp32s2`, `esp32s3` and `esp32s31`, and using `esp-generate@2.0.0` with the same crate versions for `esp32p4`:

```
esp-generate --headless -o $CHIP -o log $CHIP
cd $CHIP
```

Every test firmware prints to a single console, as the `auto` mode of `esp-println` switches to USB-Serial-JTAG as soon as the host polls the USB port, which loses the output of HIL jobs reading the UART of a board whose USB port is connected too. The console is selected with a feature, so replace the `esp-println` dependency in `Cargo.toml` and add the features:
```diff
-esp-println      = { version = "0.18.0", features = ["$CHIP", "log-04"] }
+esp-println      = { version = "0.18.0", default-features = false, features = ["$CHIP", "log-04", "colors", "critical-section"] }
+
+[features]
+# Serial console the firmware prints to
+uart = ["esp-println/uart"]
+usb  = ["esp-println/jtag-serial"]
```
The `usb` feature only exists for chips with USB-Serial-JTAG, so leave it out for `esp32`, `esp32c2` and `esp32s2`.

And then build the elf files, `$CHIP` printing to UART and `${CHIP}_usb` printing to USB-Serial-JTAG:
```
cargo build --release --features uart
cargo build --release --features usb
```

`xtask run-tests` selects the firmware matching the port under test: USB-Serial-JTAG firmware when `ESPFLASH_PORT` is a USB-Serial-JTAG port, UART firmware otherwise, unless `--console <uart|usb>` overrides it.

The `esp32c6_defmt` and `esp32c6_defmt_usb` elf files under this folder have been generated using `esp-generate@1.4.0`, `esp-hal@1.2.2`, `esp-println@0.18.0`, `defmt@1.1.1`:

```
esp-generate --headless -o esp32c6 -o defmt esp32c6_defmt
cd esp32c6_defmt
```
Changed `Cargo.toml` as for the `$CHIP` elf files (with the `defmt-espflash` feature instead of `log-04`), and then built the elf files:
```
cargo build --release --features uart
cargo build --release --features usb
```

The `esp32c6_backtrace` and `esp32c6_backtrace_usb` elf files under this folder have been generated using `esp-generate@1.4.0`, `esp-hal@1.2.2`, `esp-println@0.18.0`, `esp-backtrace@0.20.0`:
```
esp-generate --headless -o esp32c6 -o esp-backtrace esp32c6_backtrace
cd esp32c6_backtrace
```
Changed `Cargo.toml` as for the `$CHIP` elf files (without the `log-04` feature), and modified the main.rs to panic:
```diff
    let _peripherals = esp_hal::init(config);

+    panic!("test");
+
    loop {
```
And then build the elf files:
```
cargo build --release --features uart
cargo build --release --features usb
```
The HIL backtrace test checks the addresses of the calls in `main` and `hal_main`, so update them in `xtask/src/test_runner.rs` whenever these elf files are rebuilt.

The `esp32c6_espidf_abort` elf file under this folder has been generated using `esp-idf@v5.5.5`, from `examples/get-started/hello_world` with `idf.py set-target esp32c6` and `idf.py build`, after modifying `main/hello_world_main.c` to crash right after printing:
```diff
     printf("Hello world!\n");
+
+    // Crash on purpose: the panic handler prints a register and stack memory
+    // dump which the espflash monitor decodes into a backtrace.
+    abort();
```
It is used in a HIL test which checks that the monitor decodes the register and stack memory dump printed by the ESP-IDF panic handler into a backtrace, using the `.debug_frame` of the ELF.

`esp_hal_binary_with_overlapping_defmt_and_embedded_test_sections` is the ESP-HAL `gpio_unstable` test built for ESP32.
This file is used in a unit test in espflash, and is not flashed as a HIL test.

The `esp_idf_hello_world_c61.elf` elf file under this folder has been generated using `esp-idf@v5.5.2`:
```
 git clone -b v5.5.2 --recursive https://github.com/espressif/esp-idf.git
cd esp-idf/
./install.sh all
cd examples/get-started/hello_world/
idf.py set-target esp32c61
idf.py build
```
The `esp_hal_backtrace_c6.elf` elf file under this folder has been generated using `esp-generate@f4213a9`, as the `esp32c6_backtrace` elf file.
These files are used in the stack dump unwinding unit tests of the espflash monitor, which rely on their addresses, and are not flashed as HIL tests.

The `esp_hal_direct_boot_c6.elf` and `esp_hal_direct_boot_s3.elf` elf files under this folder are esp-hal's `examples/direct-boot-hello-world` at [`8728165e60`](https://github.com/esp-rs/esp-hal/tree/8728165e606860d8da2fd79a8055eb438d420847), built for the ESP32-C6 and ESP32-S3, with the debug info stripped. The `.img` files next to them are the expected direct-boot images (not `.bin`, which is ignored by git):
```
cargo xtask build direct-boot-hello-world esp32c6
rust-objcopy --strip-debug target/riscv32imac-unknown-none-elf/release/direct-boot-hello-world esp_hal_direct_boot_c6.elf
rust-objcopy -O binary --gap-fill 0xff esp_hal_direct_boot_c6.elf esp_hal_direct_boot_c6.img
```
and the same for `esp32s3` with the `xtensa-esp32s3-none-elf` target. These files are used in unit tests in espflash, and are not flashed as HIL tests.

The `esp32c6_direct_boot`, `esp32c6_direct_boot_usb`, `esp32s3_direct_boot` and `esp32s3_direct_boot_usb` elf files under this folder are a hello world booted directly by the ROM, using `esp-bootloader-direct-boot` from esp-hal at [`4baf05904d`](https://github.com/esp-rs/esp-hal/tree/4baf05904d43e0b145adcb8c8ef302c4e0bc4ec6), as it is not released yet. They are used in the direct-boot HIL test, and print `Hello from direct boot!` instead of `Hello world!`, so the test can tell them apart from the ESP-IDF firmware. The project is not generated, as `esp-generate` has no direct-boot option. `Cargo.toml`:
```toml
[package]
name    = "direct_boot"
version = "0.1.0"
edition = "2024"

[dependencies]
esp-bootloader-direct-boot = { git = "https://github.com/esp-rs/esp-hal", rev = "4baf05904d43e0b145adcb8c8ef302c4e0bc4ec6" }
esp-hal     = { git = "https://github.com/esp-rs/esp-hal", rev = "4baf05904d43e0b145adcb8c8ef302c4e0bc4ec6", features = ["log-04", "unstable"] }
esp-println = { git = "https://github.com/esp-rs/esp-hal", rev = "4baf05904d43e0b145adcb8c8ef302c4e0bc4ec6", default-features = false, features = ["log-04", "colors", "critical-section"] }
log         = "0.4"

[features]
esp32c6 = ["esp-bootloader-direct-boot/esp32c6", "esp-hal/esp32c6", "esp-println/esp32c6"]
esp32s3 = ["esp-bootloader-direct-boot/esp32s3", "esp-hal/esp32s3", "esp-println/esp32s3"]
# Serial console the firmware prints to
uart = ["esp-println/uart"]
usb  = ["esp-println/jtag-serial"]

[profile.release]
strip         = "debuginfo"
lto           = "fat"
codegen-units = 1
opt-level     = "s"
```
`.cargo/config.toml`:
```toml
[target.'cfg(target_arch = "riscv32")']
rustflags = ["-C", "link-arg=-Tlinkall.x"]

[target.'cfg(target_arch = "xtensa")']
rustflags = ["-C", "link-arg=-Wl,-Tlinkall.x", "-C", "link-arg=-nostartfiles"]

[env]
ESP_LOG = "info"

[unstable]
build-std = ["core"]
```
`src/main.rs`:
```rust
#![no_std]
#![no_main]

use esp_hal::{
    main,
    time::{Duration, Instant},
};
use log::info;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

esp_bootloader_direct_boot::direct_boot!();

#[main]
fn main() -> ! {
    esp_println::logger::init_logger_from_env();
    let _peripherals = esp_hal::init(esp_hal::Config::default());

    loop {
        info!("Hello from direct boot!");
        let delay_start = Instant::now();
        while delay_start.elapsed() < Duration::from_millis(500) {}
    }
}
```
Built with:
```
cargo +nightly build --release --target riscv32imac-unknown-none-elf --features esp32c6,uart
cargo +nightly build --release --target riscv32imac-unknown-none-elf --features esp32c6,usb
cargo +esp build --release --target xtensa-esp32s3-none-elf --features esp32s3,uart
cargo +esp build --release --target xtensa-esp32s3-none-elf --features esp32s3,usb
```

The `${CHIP}_ram` and `${CHIP}_ram_usb` elf files under this folder are built from the `ram_app` crate, for `$CHIP` in `esp32c2`, `esp32c5`, `esp32c6`, `esp32c61`, `esp32h2` and `esp32s3`. They are used in the `flash --ram` HIL test. The firmware is linked to RAM, clear of the flash stub, and prints `Hello from RAM! #<n> blob=ok` to UART0 or USB-Serial-JTAG without configuring them. It only reaches the monitor if espflash leaves the UART at the monitor's baud rate. Its `.text` and `.blob` segments are not multiples of 4 bytes long, and the last 0x1800-byte block of `.blob` is 1 byte long; the firmware checks the content of `.blob`. The project is not generated, as esp-hal can't link an application to RAM only. Build the elf files from `ram_app`:
```
for chip in esp32c2 esp32c5 esp32c6 esp32c61 esp32h2; do
  target=riscv32imac-unknown-none-elf
  [ $chip = esp32c2 ] && target=riscv32imc-unknown-none-elf
  cargo +stable build --release --target $target --features $chip,uart
  cp target/$target/release/ram_app ../${chip}_ram
  [ $chip = esp32c2 ] && continue
  cargo +stable build --release --target $target --features $chip,usb
  cp target/$target/release/ram_app ../${chip}_ram_usb
done
cargo +esp build --release -Zbuild-std=core --target xtensa-esp32s3-none-elf --features esp32s3,uart
cp target/xtensa-esp32s3-none-elf/release/ram_app ../esp32s3_ram
cargo +esp build --release -Zbuild-std=core --target xtensa-esp32s3-none-elf --features esp32s3,usb
cp target/xtensa-esp32s3-none-elf/release/ram_app ../esp32s3_ram_usb
```
Another chip needs its UART0 and USB-Serial-JTAG addresses in `src/main.rs` and its RAM addresses in `build.rs`, clear of the flash stub's text, data and BSS (`espflash/resources/stubs/$CHIP.toml`), of their aliases on chips that map the same memory at instruction and data bus addresses, and of the ROM's memory.

The `esp32h4` and `esp32h4_usb` elf files under this folder have been generated using `esp-generate@2.0.0` with the esp-hal template at [`831fff24bd`](https://github.com/esp-rs/esp-hal/tree/831fff24bd76d1e3384539341ecbb7232cb5783e/template), as no esp-hal release supports the ESP32-H4 yet. The template has no `esp32h4` chip option, so generate the project for the ESP32-H2:
```
esp-generate --headless --template esp-rs/esp-hal -o esp32h2 esp32h4
cd esp32h4
```
The esp-hal dependencies are pinned to the template commit, so set their `rev` to `831fff24bd76d1e3384539341ecbb7232cb5783e` if `main` has moved. Then replace `esp32h2` with `esp32h4` and `riscv32imac-unknown-none-elf` with `riscv32imafc-unknown-none-elf` in `Cargo.toml`, `.cargo/config.toml` and `rust-toolchain.toml`, change `Cargo.toml` as for the `$CHIP` elf files (the dependencies are `[dependencies.esp-println]` tables, so add `default-features = false` and the features there), and build the elf files:
```
cargo build --release --features uart
cargo build --release --features usb
```

The `esp32h21` elf file under this folder has been generated from `examples/get-started/hello_world` using ESP-IDF at [`c712a0dde3`](https://github.com/espressif/esp-idf/tree/c712a0dde385d659a1470a136251980d31a70bc1) (preview target):
```
idf.py --preview set-target esp32h21
idf.py --preview build
```

## SDM HIL Setup for ESP32C6

The VM running SDM HIL is connected to a ESP32C6. To enable secure download mode, the following command needs to be run:

```
espefuse --port /dev/serial_ports/esp32c6 burn_efuse ENABLE_SECURITY_DOWNLOAD 1
```
