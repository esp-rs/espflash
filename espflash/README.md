<!-- omit in toc -->
# espflash

[![Crates.io](https://img.shields.io/crates/v/espflash?labelColor=1C2C2E&color=C96329&logo=Rust&style=flat-square)](https://crates.io/crates/espflash)
[![docs.rs](https://img.shields.io/docsrs/espflash?labelColor=1C2C2E&color=C96329&logo=rust&style=flat-square)](https://docs.rs/espflash)
![MSRV](https://img.shields.io/badge/MSRV-1.95.0-blue?labelColor=1C2C2E&logo=Rust&style=flat-square)
![Crates.io](https://img.shields.io/crates/l/espflash?labelColor=1C2C2E&style=flat-square)

A library and command-line tool for flashing Espressif devices.

Supports the **ESP32**, **ESP32-C2/C3/C5/C6/C61**, **ESP32-H2/H21/H4**, **ESP32-P4**, and **ESP32-S2/S3/S31**.

<!-- omit in toc -->
## Table of Contents

- [Installation](#installation)
- [Usage](#usage)
  - [Permissions on Linux](#permissions-on-linux)
  - [Windows Subsystem for Linux](#windows-subsystem-for-linux)
  - [Monitoring a Running Application](#monitoring-a-running-application)
  - [Cargo Runner](#cargo-runner)
- [Using `espflash` as a Library](#using-espflash-as-a-library)
- [Image Formats](#image-formats)
- [Configuration Files](#configuration-files)
  - [`espflash_ports.toml`](#espflash_portstoml)
  - [`espflash.toml`](#espflashtoml)
  - [Configuration Files Location](#configuration-files-location)
  - [Configuration Precedence](#configuration-precedence)
- [Logging Format](#logging-format)
- [Development Kit Support Policy](#development-kit-support-policy)
- [License](#license)
  - [Contribution](#contribution)

## Installation

If you are installing `espflash` from source (ie. using `cargo install`) then you must have `rustc>=1.95.0` installed on your system.

To install:

```bash
cargo install espflash --locked
```

Alternatively, you can use [cargo-binstall] to download pre-compiled artifacts from the [releases] and use them instead:

```bash
cargo binstall espflash
```

[cargo-binstall]: https://github.com/cargo-bins/cargo-binstall
[releases]: https://github.com/esp-rs/espflash/releases

## Usage

```text
A command-line tool for interacting with Espressif devices

Usage: espflash [OPTIONS] <COMMAND>

Commands:
  board-info       Print information about a connected target device
  checksum-md5     Calculate the MD5 checksum of the given region
  completions      Generate completions for the given shell
  erase-flash      Erase Flash entirely
  erase-parts      Erase specified partitions
  erase-region     Erase specified region
  flash            Flash an application in ELF format to a connected target device
  hold-in-reset    Reset the target device into its ROM bootloader and leave it there
  list-ports       List available serial ports
  monitor          Open the serial monitor without flashing the connected target device
  partition-table  Convert partition tables between CSV and binary format
  read-flash       Read SPI flash content
  reset            Reset the target device
  save-image       Generate a binary application image and save it to a local disk
  write-bin        Write a binary file to a specific address in a target device's flash
  help             Print this message or the help of the given subcommand(s)

Options:
  -S, --skip-update-check  Do not check for updates
  -h, --help               Print help
  -V, --version            Print version
```

### Permissions on Linux

In Linux, when using any of the commands that requires using a serial port, the current user may not have access to serial ports and a "Permission Denied" or "Port doesn’t exist" errors may appear.

On most Linux distributions, the solution is to add the user to the `dialout` group (check e.g. `ls -l /dev/ttyUSB0` to find the group) with a command like `sudo usermod -a -G dialout $USER`. You can call `su - $USER` to enable read and write permissions for the serial port without having to log out and back in again.

Check your Linux distribution’s documentation for more information.

### Windows Subsystem for Linux

It is _not_ currently possible to use `espflash` from within WSL1. There are no plans to add support for WSL1 at this time.

It is also _not_ possible to flash chips using the built-in `USB_SERIAL_JTAG` peripheral when using WSL2, because resetting also resets `USB_SERIAL_JTAG` peripheral, which then disconnects the chip from WSL2. Chips _can_ be flashed via UART using WSL2, however.

To be able to flash within WSL2, [systemd should be enabled](https://learn.microsoft.com/en-us/windows/wsl/wsl-config#systemd-support). To do so, create or edit `/etc/wsl.conf` using `sudo` for admin permissions and add the following:

```
[boot]
systemd=true
```

and then close the WSL distribution on Windows side using PowerShell to restart WSL instances:

```pwsh
wsl.exe --shutdown
```

For more information, please refer [here](https://github.com/esp-rs/espflash/issues/641#issuecomment-2408771592).

### Monitoring a Running Application

`espflash monitor` resets the device into its bootloader before monitoring, to detect the chip and its crystal frequency. To watch an application that is already running without resetting it, pass `--no-reset` and the chip:

```bash
espflash monitor --no-reset --chip esp32c6
```

`--no-reset` implies `--before no-reset-no-sync`, which skips the reset and the synchronization when connecting and therefore needs `--chip`. Nothing is read from the device, so:

- ROM addresses are only resolved when the ROM ELF is given with `--rom-elf`.
- The crystal frequency is not detected. An ESP32-C2 with a 26 MHz crystal needs `--monitor-baud 74880`.

With `flash --monitor`, `--no-reset` only skips the reset after flashing, and only together with `--non-interactive`.

### Cargo Runner

You can also use `espflash` as a Cargo runner by adding the following to your project's `.cargo/config.toml` file, for example:

```toml
[target.'cfg(any(target_arch = "riscv32", target_arch = "xtensa"))']
runner = "espflash flash --baud=921600 --monitor /dev/ttyUSB0"
```

With this configuration you can flash and monitor you application using `cargo run`.

## Using `espflash` as a Library

`espflash` can be used as a library in other applications:

```toml
espflash = { version = "3.3", default-features = false }
```

or `cargo add espflash --no-default-features`

> **Warning**
> Note that the `cli` module does not provide SemVer guarantees.

We disable the `default-features` to opt-out the `cli` feature, which is enabled by default; you likely will not need any of these types or functions in your application so there’s no use pulling in the extra dependencies.

## Image Formats

The `flash` and `save-image` subcommands support two application image formats, selected with the `--format` argument:

- `esp-idf`: The [ESP-IDF app image format], flashed together with a second-stage bootloader and a partition table.
- `direct-boot`: The ROM starts the application directly, without a second-stage bootloader, partition table or app image header. Used by applications built with [`esp-bootloader-direct-boot`]. Supported on all chips except the ESP32 and ESP32-S2, on the ESP32-C3 from revision v0.3 and on the ESP32-P4 from revision v3.0.

If neither `--format` nor the `format` key in `espflash.toml` is given, the format is taken from the metadata that `esp-hal` applications embed in the ELF file, falling back to `esp-idf`. Explicitly selecting a format that contradicts this metadata is an error, which `--force` overrides when flashing.

`espflash` only writes the flash range covered by a direct-boot image, which always starts at `0x0`. When switching a device from an ESP-IDF image to direct boot, running `espflash erase-flash` once is safer, so leftovers of the previous image (e.g. the partition table or NVS data) can't get in the way.

The ESP-IDF specific options (`--bootloader`, `--partition-table`, `--partition-table-offset`, `--target-app-partition`, `--flash-mode`, `--flash-freq`, `--erase-parts` and `--erase-data-parts`) are rejected when using the `direct-boot` format. Their counterparts in `espflash.toml` (the `[idf]` settings, and `mode` and `frequency` in `[flash]`) are ignored with a warning, as the configuration file can be a global one.

[ESP-IDF app image format]: https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html
[`esp-bootloader-direct-boot`]: https://docs.espressif.com/projects/rust/esp-bootloader-direct-boot/latest/

## Configuration Files

There are two configuration files allowing you to define various parameters for your application:

- `espflash.toml`: Project configuration
- `espflash_ports.toml`: Port configuration

The reason to split configuration into two different files is to allow Git ignoring the Serial Port configuration, which is specific to the user (see [#727](https://github.com/esp-rs/espflash/issues/727)).

### `espflash_ports.toml`

This file allows you to define the serial port connection parameters:
- By name:
  ```toml
  [connection]
  serial = "/dev/ttyUSB0"
  ```
- By USB VID/PID values:
  ```toml
  [[usb_device]]
  vid = "303a"
  pid = "1001"
  ```

### `espflash.toml`

This file allows you to define different flash parameters:
- Baudrate:
```toml
baudrate = 460800
```
- [Image format](#image-formats):
```toml
format = "direct-boot"
```
- Bootloader:
```toml
[idf]
bootloader = "path/to/custom/bootloader.bin"
```
- Partition table:
```toml
[idf]
partition_table = "path/to/custom/partition-table.bin"
```
- Flash settings:
```toml
[flash]
mode = "qio"
size = "8MB"
frequency = "80MHz"
```

### Configuration Files Location
You can have a local and/or a global configuration file(s):

- For local configurations, store the file under the current working directory or in the parent directory (to support Cargo workspaces) with the name `espflash.toml`
- Global file location differs based on your operating system:
  - Linux: `$HOME/.config/espflash/espflash.toml` or `$HOME/.config/espflash/espflash_ports.toml`
  - macOS: `$HOME/Library/Application Support/rs.esp.espflash/espflash.toml` or `$HOME/Library/Application Support/rs.esp.espflash/espflash_ports.toml`
  - Windows: `%APPDATA%\esp\espflash\espflash.toml` or `%APPDATA%\esp\espflash\espflash_ports.toml`

### Configuration Precedence

1. Environment variables: If `ESPFLASH_PORT`, `MONITOR_BAUD` or `ESPFLASH_BAUD` are set, the will be used instead of the config file value.
2. Local configuration file
3. Global configuration file

## Logging Format

`espflash` `flash` and `monitor` subcommands support several logging formats using the `-L/--log-format` argument:

- `serial`: Default logging format
- `defmt`: Uses [`defmt`] logging framework. With logging format, logging strings have framing bytes to indicate that they are `defmt` messages.
  - See [`defmt` section] of `esp-println` readme.
  - For a detailed guide on how to use `defmt` in the `no_std` ecosystem, see [`defmt` project] of Embedded Rust (no_std) on Espressif book.

[`defmt`]: https://defmt.ferrous-systems.com/
[`defmt` section]: https://github.com/esp-rs/esp-hal/tree/main/esp-println#defmt
[`defmt` project]: https://docs.espressif.com/projects/rust/no_std-training/03_7_defmt.html

## Development Kit Support Policy

While in an ideal world we would aim to provide full support for all available development kits, this is unfortunately not achievable in practice. Instead, we aim to ensure full compatibility with all [official Espressif development kits].

We do not expect issues with third-party kits, however occasion issues do crop up. When this happens, if users expect fixes to be made then they are expected to debug the issue themselves so that a fix can be formulated; we cannot always reproduce these problems ourselves, and it's not reasonable to expect us to purchase every development kit users may experience issues with.

[official Espressif development kits]: https://www.espressif.com/en/products/devkits

## License

Licensed under either of:

- Apache License, Version 2.0 ([LICENSE-APACHE](../LICENSE-APACHE) or http://www.apache.org/licenses/LICENSE-2.0)
- MIT license ([LICENSE-MIT](../LICENSE-MIT) or http://opensource.org/licenses/MIT)

at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
the work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
