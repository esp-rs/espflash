# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- `Flasher::uses_stub` returns whether the flash stub is in use (#1129)
- `--wait` flag to wait for the serial port to appear instead of failing when it is not present (#1116)
- `--no-verify` and `--no-skip` flags for `write-bin` (#1117)
- `direct-boot` image format for applications built with `esp-bootloader-direct-boot`, which the ROM starts without a second-stage bootloader. It is rejected on ESP32-C3 revisions before v0.3 and ESP32-P4 revisions before v3.0 (#1114, #1123)
- The image format is detected from the ELF metadata of `esp-hal` applications when no format is given (#1114)
- Add ESP32-H21 support (#1121)
- The monitor warns when a device connected over USB-Serial-JTAG boots into download mode, and explains that resets over USB-Serial-JTAG cannot leave it if the boot pin was low at the last power-on or EN reset (#1132)
- `IdfBootloaderFormat::from_bytes` takes the partition table and the bootloader as bytes instead of paths, for callers without a file system, e.g. in WebAssembly (#1162)
- `MonitorConfigArgs::no_reset` is public (#1149)

### Changed

- `--format` is now optional, and the `format` key in `espflash.toml` is now used. Selecting a format that contradicts the ELF metadata is an error unless `--force` is passed (#1114)
- ESP-IDF specific options (`--bootloader`, `--partition-table`, `--flash-mode`, etc.) are rejected when not using the `esp-idf` format, and their `espflash.toml` counterparts are ignored with a warning (#1114, #1123)
- Show the vendor name for known USB vendor IDs instead of the manufacturer reported by the OS, which on Windows is the driver vendor, e.g. `(Undefined Vendor)` (#1112)
- Return an error when a partition starts before the end of the partition table. Primary bootloader and partition table entries are exempt (#1107)
- Warn when the bundled bootloader is flashed or saved to a merged image with a partition table offset other than 0x8000 (#1107, #1131)
- No longer warn that a baud rate higher than 115,200 can cause issues on every connection at such a rate (#1127)
- `cli::erase_partitions` takes the partitions to erase, which the new `cli::partitions_to_erase` finds by label or data type (#1127)
- The `hold-in-reset` help and log message say what it does: it resets the device into its ROM bootloader and leaves it there (#1127)
- The update check queries crates.io at most once a day instead of on every command (#1147)
- `image_format::idf::check_idf_bootloader` takes a `&[u8]` instead of a `&Vec<u8>` (#1154)
- With `--baud` above 115,200, the flash stub is uploaded at the requested baud rate, capped at 921,600, instead of at 115,200, on all chips except the ESP32-C3, ESP32-H21 and ESP32-P4, which makes connecting over UART about 0.5 s faster (#1144)
- `monitor --no-reset` no longer resets the device when connecting and sends no loader commands to it, so that a running application keeps running: it implies `--before no-reset-no-sync` and requires `--chip`, also without `--non-interactive`. The chip revision, the features and the crystal frequency are not read: ROM addresses are only resolved with `--rom-elf`, and an ESP32-C2 with a 26 MHz crystal needs `--monitor-baud 74880`. `monitor --non-interactive --no-reset` without `--chip`, which used to run, is now an error, as is `monitor --no-reset` with a `--before` other than `default-reset` or `no-reset-no-sync` (#1151)
- `cli::load_monitor_elfs` takes an `Option<&DeviceInfo>` (#1151)

### Fixed

- `ESPFLASH_SKIP_UPDATE_CHECK` accepts `1`/`0`, `yes`/`no` and `on`/`off`, not only `true`/`false` (#1207)
- `--min-chip-rev` rejects minor versions above 99 and revisions above 655.35, instead of overflowing to another revision, e.g. `700.0` to v44.64, or panicking in debug builds (#1206)
- A flash size of 256 KB or 512 KB, which the image header can't hold, gets its own error instead of `unrecognized flash ID: 0x0`. `espflash flash` checks it before connecting (#1199)
- `write-bin --monitor` uses the ELF given with `--elf` to resolve addresses, instead of ignoring it, and checks that it matches the connected chip. `flash --monitor` warns that `--elf` is ignored, as the monitor uses the flashed image (#1192)
- `read-flash --block-size` above 0x1000 is rejected when parsing the arguments, also with `--no-stub`, where it had no effect, instead of failing after connecting with `Other (0x0)` from the flash stub. `Flasher::read_flash` returns the new `Error::ReadBlockSizeTooLarge` for it. With `--no-stub`, any other non-default `--block-size` logs a warning that it has no effect (#1196)
- `--monitor-baud 0` (and `MONITOR_BAUD=0`) is rejected when parsing the arguments, instead of opening a monitor that prints garbage (#1193)
- `read-flash` keeps an existing output file when the read fails, and checks the output path before it connects, reporting a missing directory as a file error instead of a connection error after a reset (#1191)
- When an ELF has no debug information for an address, the monitor no longer names it after a mapping symbol (`$x`, `$d`), an assembler-local label (`.L0`), a section or a file symbol, or after the function that ends just before it (#1190)
- `flash --ram` pads every RAM segment to a multiple of 4 bytes, like esptool. A segment of another length failed to load on the ESP32-S3, and with the stub also on other chips when its last block was shorter than 4 bytes (#1171)
- `flash --ram` sets the baud rate back to 115,200 before starting the image, so a RAM application that keeps the UART configuration prints at the monitor's baud rate instead of the flashing one. The monitor no longer switches a 26 MHz ESP32-C2 to 74,880 baud after `flash --ram`, which does not reset the chip (#1168)
- `board-info`, `flash` and other commands that print the board information no longer fail in Secure Download Mode on ESP32-C3, ESP32-C6, ESP32-S2 and ESP32-S3. Like esptool, they omit the chip features there (#1163)
- A bootloader file that cannot be read is reported as a file open error with its path, instead of a connection error (#1162)
- ESP-IDF images for the ESP32-S31 with 32 KB MMU pages, which ESP-IDF uses at its default 2 MB flash size, are accepted instead of being rejected as an invalid application descriptor (#1160)
- `list-ports` no longer lists every port twice on macOS, as `/dev/cu.*` and `/dev/tty.*`, unless `--list-all-ports` is given (#1156)
- Hard and watchdog resets clear the force download boot flag first, as esptool does on the ESP32-S3, so a device whose firmware rebooted into download mode over USB boots its application instead of staying in download mode (#1150)
- An explicitly given `--port` that is a character device but not among the enumerated serial ports, e.g. an on-chip UART of an embedded Linux board, is used instead of failing with "serial port not found" (#1122)
- `list-ports` prints USB IDs as `VID:PID` instead of `PID:VID` (#1112)
- Port names are no longer printed twice on Windows (#1112)
- Without `--partition-table-offset`, write the partition table at 0x8000 for the bundled bootloader, which reads it there (#1107)
- Serial commands fail with a timeout once their timeout elapses, instead of hanging when a device stops accepting data or keeps sending unrelated output (#1110)
- `--after watchdog-reset` resets ESP32-C2, ESP32-C3, ESP32-C5, ESP32-C61, ESP32-P4, ESP32-S2, ESP32-S3 and ESP32-S31 with their watchdog on any serial port, and uses a hard reset on the other chips and in Secure Download Mode, like esptool. It used to do nothing on some ports and fail after the operation on other chips, leaving the chip in the bootloader (#1120)
- The monitor opened after flashing waits for the serial port to reappear when the device has already disconnected, e.g. after `--after watchdog-reset` over USB, instead of failing with an I/O error (#1120, #1144)
- `Chip::write_efuse` configures the ESP32-H2 eFuse write timing in the ESP32-H2 eFuse registers instead of the ESP32-S3 register addresses (#1125)
- `Chip::write_efuse` retries a burn that did not set all bits, and fails if they are still not set after three attempts, instead of reporting success (#1125)
- `Chip::write_efuse` no longer reports every ESP32 burn outside the 3/4 coding scheme as failed, and checks the decoder status like espefuse (#1125)
- `save-image` without `--merge` no longer warns that there is no bundled bootloader for `--flash-mode qout`, as it does not save the bootloader (#1131)
- Flash operations on a region that extends past the end of the flash are rejected, instead of wrapping around and e.g. erasing the bootloader with `erase-region` (#1119)
- `read-flash --no-stub` returns the right data beyond the first 128 bytes (#1119)
- Flashing with `--no-stub` no longer fails on ESP32-S3 when the written size is not a multiple of 4 KiB (#1119)
- Partition tables with partitions extending past the end of the flash are rejected, and `save-image --merge` no longer panics on them or on overlapping segments (#1119)
- `flash` and `write-bin` no longer warn about monitor options when `--monitor` is not set and no monitor option was given (#1119)
- Writing with `--no-stub` to an address that is not sector-aligned no longer fails (#1119)
- Writing to an address that is not sector-aligned warns that the bytes before it in its sector will be erased, like esptool (#1119)
- Update the flasher stubs to esp-flasher-stub v2.0.0. The ESP32-C5 stub sets its CPU divider before switching to the PLL, so its handshake over USB-Serial-JTAG no longer intermittently arrives with every byte tripled (`OOOHHHAAAIII`)
- Update the flasher stubs to esp-flasher-stub v2.0.0. The ESP32-C5 stub sets its CPU divider before switching to the PLL, so its handshake over USB-Serial-JTAG no longer intermittently arrives with every byte tripled (`OOOHHHAAAIII`) (#1128)
- `read-flash --block-size 0` is rejected when parsing the arguments, instead of timing out after connecting (#1127)
- `erase-parts` checks the partition table and the partition labels before connecting, instead of resetting the device into the bootloader and then failing (#1127)
- `board-info` decodes the embedded flash and PSRAM of ESP32-S3 chips from their eFuses like esptool, instead of reporting "Embedded Flash" or "Embedded PSRAM" based on the eFuse block version. It lists IEEE802.15.4 for ESP32-C6 and ESP32-H2, and shows ESP32 coding scheme 3 as "None (may contain encoding data)" instead of "Invalid"
- `board-info` decodes the embedded flash and PSRAM of ESP32-S3 chips from their eFuses like esptool, instead of reporting "Embedded Flash" or "Embedded PSRAM" based on the eFuse block version. It lists IEEE802.15.4 for ESP32-C6 and ESP32-H2, and shows ESP32 coding scheme 3 as "None (may contain encoding data)" instead of "Invalid" (#1126)
- `board-info` decodes the embedded flash and PSRAM of ESP32-S3 chips from their eFuses like esptool, instead of reporting "Embedded Flash" or "Embedded PSRAM" based on the eFuse block version. It reports the embedded flash of ESP32-C2, ESP32-C3 and ESP32-C6, lists IEEE802.15.4 for ESP32-C6 and ESP32-H2, and shows ESP32 coding scheme 3 as "None (may contain encoding data)" instead of "Invalid" (#1126)
- Secure Download Mode is only assumed when the ROM loader rejects reading a register as an unsupported command, like esptool. A chip that does not answer, e.g. with `--before no-reset-no-sync` while the application runs, is reported as a connection error instead of with a false Secure Download Mode warning. Connecting to an ESP32 no longer waits for two 3 s timeouts, as commands that the ROM loader does not support now fail at once (#1145)
- Errors such as `erase-region` with an unaligned address or `--no-stub`, a `--format` that contradicts the ELF image and a chip that does not match the ELF image show their error code and help (#1148)
- `flash --ram --monitor` monitors the RAM application instead of resetting the device, which booted the application in flash (#1149)
- `flash --ram` rejects images that overlap the running flash stub before writing them, instead of overwriting the stub and timing out (#1149)
- `flash --ram` no longer requires the ESP-IDF app descriptor (#1149)
- With `--non-interactive`, the monitor no longer switches the terminal to raw mode or reads keys from it when stdin is not a terminal, e.g. redirected from `/dev/null`, or when espflash runs in the background, e.g. under `timeout`. It used to stop in the background and leave the terminal in raw mode when killed (#1159)
- Over USB-Serial-JTAG, every command disables the RTC watchdog and makes the super watchdog feed itself when connecting, like esptool, on every chip with USB-Serial-JTAG. Only flashing disabled the RTC watchdog before, not on ESP32-C6, ESP32-H2, ESP32-H21 and ESP32-H4, and the super watchdog never (#1129)
- A flash stub that is still running, e.g. after `--after no-reset-no-stub`, is detected when connecting and used like esptool does, also with `--no-stub`. espflash used to upload the stub again, and with `--no-stub` failed with "expected response of at least 20 bytes, received 18 bytes" (#1129)
- With `--non-interactive` and no port given, the only port that matches a known dev board or a configured USB device is used, as without `--non-interactive`. It used to fail whenever more than one port was detected. Without such a port, it fails instead of asking to confirm a single unknown port (#1129)
- The hard reset after an operation resets the chip over a UART port also when it was not reset before, e.g. with `--before no-reset`. With DTR still asserted from opening the port, pulsing RTS did not reset the chip, which stayed in the bootloader (#1129)
- `espflash flash` checks that the file is an ELF and, for `esp-idf` images, that it has an app descriptor before connecting, instead of resetting the device into the bootloader and then failing (#1197)
- `cargo espflash flash` builds the project and checks the image and the arguments before connecting, instead of resetting the device into the bootloader and then failing (#1197)

### Removed

## [4.7.0] - 2026-10-29

### Added

- RISC-V backtrace decoding based on `.debug_frame`s, in addition to the existing `.eh_frame` support (#1072)
- Decode the register and stack memory dump printed by the ESP-IDF panic handler on RISC-V chips (#1072)
- `--unwind-tables` monitor option to choose which unwind tables decode stack dumps (`auto`, `debug-frame` or `eh-frame`) (#1072)
- Release binaries for `aarch64-unknown-linux-musl` (e.g. OpenWrt routers, Alpine on ARM) (#1078)
- Add esp32c5 watchdog registers (#1079)
- A bundled bootloader built for QIO for every chip, used with `--flash-mode qio`. `--flash-mode qout` warns and uses the DIO bootloader (#1099)

### Changed

- Batching write for serial monitor input, to speed up text pasting, with writes timeout warning (#1081)
- Avoid loading the flash stub for standalone `monitor` and `hold-in-reset` commands (#1061)
- Update flasher stubs to Espressif's v1.4.1 implementation for improved flashing throughput (#1060)
- Skip deflate compression when it would increase the amount of data transferred (#1060)
- Move the update check into a new `update-check` feature, enabled by default, so `espflash` can be built without it (#1080)
- Place a section at its ELF load address if the load address is not in flash and differs from the run address, so an image can initialize memory that the bootloader cannot load directly, such as the ESP32-P4 uncached RAM alias (#1096)
- Rebuild the bundled bootloaders from the head of ESP-IDF `release/v6.1`. The ESP32-H4 and ESP32-H21 ones are rebuilt at the ESP-IDF master commits they were built from before (#1099)
- Bundle two ESP32-H4 bootloaders picked by chip revision, like the ESP32-P4 ones: one from ESP-IDF `release/v6.1` for v0.0 and v0.1, and one from a newer ESP-IDF master commit for v0.2 (ECO2) and later (#1103)
- Log the bytes received when the flash stub handshake fails, at debug level (#1104)
- The serial monitor waits for a disconnected port to reappear and reopens it, instead of exiting with `Broken pipe`, e.g. when the device re-enumerates over USB (#1104)
- A non-interactive monitor opened by `flash` or `write-bin` over USB-Serial-JTAG no longer resets the device again after it was hard-reset after flashing, which interrupted its first boot (#1104)

### Fixed

- Pad ESP32-P4 and ESP32-S31 segments in the PSRAM window to MMU pages like flash segments, so an image can link code and read-only data there (#1094)
- SPI command completion is now detected by polling `SPI_CMD` instead of `SPI_USR` (#1085)
- `checksum-md5` prints all 32 hex digits, keeping leading zeros (#1087)
- Update the ESP32-H4 flash stub to v1.3.0, fixing connections over USB Serial/JTAG (#1095)
- Fix SPI command data being written to misaligned W register addresses (#1086)
- Allow SPI flash commands to read 32 bits and write 64 bytes of data, matching esptool (#1088)
- Update `object` to 0.40, `addr2line` to 0.27, and `gimli` to 0.34, and drop the unused `object` compression support that pulled in `ruzstd` (RUSTSEC-2026-0344) (#1090)
- Build the ESP32-S31 bootloader for 64 KB MMU pages, as esp-hal images use, so it maps the app's first page at the last MMU entry (#1093)
- Report the ROM error code for failed commands instead of `Other (0x1)` (#1060)
- `--flash-mode qio`/`qout` marks the 2nd stage bootloader's image header DIO, because the ROM cannot boot a bootloader marked quad (#1099)

## [4.6.0] - 2026-09-10

### Added

- Add esp32h4 support (#1063)
- Add esp32h21 bootloader (#1067)

### Changed
- Bump MSRV to 1.95.0 (#1056)

### Fixed
- Do not treat `0x0` as a chip-detect magic value for ESP32-H4, ESP32-S31 and ESP32-P4 (#1063)
- Regenerate efuses for S31 (#1053)

## [4.5.0] - 2026-07-08

### Added

- Add `Flasher::try_connect()` as a variant of `Flasher::connect()` that returns the `Connection`
- Add ESP32-P4 ECO6/ECO7 flash power-on handling (#1043)
- `--force` flag to ignore min_chip_revision (#1046)
- Add ESP32-S31 support (#1048)

### Changed

- Update ESP32-P4 stub (#1037)
- Update ESP32-P4 rev >= 300 bootloader (#1044, #1045)
- MIN_CHIP_REVISION from ELF metadata is now taken into consideration when setting min_chip_rev_full in the flash image header. (#1046)

### Fixed

- Fix flash finish command encoding and reset handling when using the stub loader (#1043)

## [4.4.0] - 2026-04-16

### Added

- eFuse write support (#962)
- esp32p4rc1 support for esp32p4 chips with revision < 3.0 (#922)
- Support for binaries with INIT_ARRAY sections, which is needed for esp32p4 support. (#991)
- Added sha256 calculation to match esptool generated binaries (#991)
- Support flashing in secure download mode (#990, #1002)
- Added ESP32-C61 chip support (#1009)
- Added ESP32-P4 ROM ELFs (#1014)
- Added ESP32-P4 rev < 300 bootloader (#1016)
- USB VID/PID 303a:1001 is listed as known (#1022)

### Fixed

- Fix compilation on Linux when no other dependency transitively enables `nix`'s `signal` feature (#1015)
- Fix ROM ELFs (#1014)
- Fix Windows connection issue by aligning reset sequence with `esptool` including RTS/DTR workaround (#999)
- Fix board-info misreporting the crystal frequency of ESP32-C5 (#1005)
- Use `0x4000` flash write blocks in stub mode for better throughput (#1021)
- [cargo-espflash]: Use CARGO_BUILD_TARGET environment variable in `cargo-espflash` if `--target` is not provided before falling back to the `target` from `config.toml` (#1024)
- Fix `espflash flash` getting stuck on `Sync` command (#1030)

## [4.3.0] - 2025-12-15

### Added

- `read_efuse_le` should be preferred over `read_efuse` (#969)
- A new CLI argument `rom-elf` was added which will be used for backtraces (#963)
- A new monitor CLI argument `--all-addresses` was added, by default well known misleading addresses printed by the first stage bootloader are suppressed (#979)

### Changed

- `read_efuse` is deprecated (#969)
- Updated bootloaders with `release/v5.5` ones from IDF (#976)
- The CLI argument `save-image`, `ignore-app-descriptor` is now consistent with other args (#974)
- Update ESP32, ESP32-C2, ESP32-C3, ESP32-C6, ESP32-H2, ESP32-P4, ESP32-S2, ESP32-S3 stub (#983)

### Fixed

- Fix eFuse block address calculations. (#971)
- Fix Secure Download Mode detection on ESP32-P4 (#972)
- Several fixes in `read_efuse` (#969)
- Fix a problem in detecting the app-descriptor for a project if `strip = true` is used (#975)

## [4.2.0] - 2025-10-13

### Added

- Add chip detection based on security info, where supported (#953)
- Support for decoding `esp-backtrace`'s RISC-V stack-dump output (#955)

### Changed

- Move `SecurityInfo` to the `connection` module from the `flasher` module (#953)

### Fixed

- Fix a crash with Connection module when connecting to a loopback serial port (#954)

## [4.1.0] - 2025-09-18

### Added

- Add `--no-addresses` flag to `monitor` subcommand (#942)
- Add new ESP32-C5 magic values (#940)

### Changed

- Rename `--check-app-descriptor` to `--ignore-app-descriptor` (#833)

### Fixed

- Fix a crash in monitor when espflash is connected via USB Serial/JTAG, and the user is typing into the monitor but the device is not reading serial input. (#943, #944, #945)
- Fix ESP32-S2 flash size detection issues (#950)
- Images are now automatically padded to 4 bytes before writing by the library (previously this was done in the CLI) (#951)

## [4.0.1] - 2025-07-07

### Changed

- `espflash` now allows wider version ranges on its dependencies(#924)

### Fixed

- `save-image` now checks if the ELF contains the app descriptor (#920)

## [4.0.0] - 2025-07-01

### Added

- Add `non-interactive` flag to `flash` subcommand (#737)
- Add `no-reset` flag to `monitor` subcommands (#737)
- Add an environment variable to set monitoring baudrate (`MONITOR_BAUD`) (#737)
- Add list-ports command to list available serial ports. (#761)
- [cargo-espflash]: Add `write-bin` subcommand (#789)
- Add `--monitor` option to `write-bin`. (#783)
- Add `watchdog-reset` strategy to `--after` subcommand (#779)
- Add `ROM` version of `read-flash` command (#812)
- `espflash` can detect the log format automatically from ESP-HAL metadata. Requires `esp-println` 0.14 (#809)
- Add `--output-format` option to monitor (#818)
- Added chip detection based on security info, where supported (#814)
- `espflash` can detect the chip from ESP-HAL metadata to prevent flashing firmware built for a different device. Requires `esp-hal` 1.0.0-beta.0 (#816)
- `espflash` no longer allows flashing a too-big partition table (#830)
- Allow specifying a partition label for `write-bin`, add `--partition-table`. (#828)
- `--mmu-page-size` parameter for `flash` and `save-image` (#835)
- Run some arguments checks for monitoring flags. (#842)
- Add support for the ESP32-C5 (#863)
- `--after` options now work with `espflash board-info`, `espflash read-flash` and `espflash checksum-md5` (#867)
- Add support for serial port configuration files. (#777, #883)
- Add a `check-app-descriptor` bool option to `ImageArgs` and add the flag to `flash` command (#872)
- `Connection::into_serial` to get the underlying port from the connection (#882)
- All methods on the now removed `Target` & `ReadEFuse`, `UsbOtg` and `RtcWdtReset` traits have been implemented directly on (#891)
- Update checks can now be skipped by setting the `ESPFLASH_SKIP_UPDATE_CHECK` environment variable (#900)
- `flash_write_size` and `max_ram_block_size` functions no longer take a connection parameter and return a Result type (#903)
- `DefaultProgressCallback` which implements `ProgressCallbacks` but all methods are no-ops (#904)
- `ProgressCallbacks` now has a `verifying` method to notify when post-flash checksum checking has begun (#908)
- Implement `From<Connection> for Port` and both `From<Flasher> for Connection` and `Port` conversions (#915)

### Changed

- Split the baudrate for connecting and monitoring in `flash` subcommand (#737)
- Normalized arguments of the CLI commands (#759)
- `board-info` now prints `Security information`. (#758)
- The `command`, `elf` and `error` modules are no longer public (#772)
- `write-bin` now works for files whose lengths are not divisible by 4 (#780, #788)
- `get_usb_pid` is now `usb_pid` and no longer needlessly returns a `Result` (#795)
- `CodeSegment` and `RomSegment` have been merged into a single `Segment` struct (#796)
- `IdfBootloaderFormat` has had its constructor's parameters reduced/simplified (#798)
- Update flash size when creating the app partition (#797)
- `--non-interactive` may now react to key events (user input, Ctrl-C, Ctrl-R) if possible (#819)
- Removed `get_` prefix from any functions which previously had it (#824)
- Take elf data as bytes rather than `ElfFile` struct when creating an image format (#825)
- Updated to Rust 2024 edition (#843)
- Complete rework of reading eFuse field values (#847, #903)
- Updated bootloaders with `release/v5.4` ones from IDF (#857)
- Refactor image formatting to allow supporting more image formats in a backward compatible way (#877)
- Avoid having ESP-IDF format assumptions in the codebase (#877)
- `Flasher` now takes the `Connection` in new, instead of constructing the connection inside `Flasher::connect` (#882, #885)
- `detect_chip` has moved to the `Connection` struct (#882)
- `Flasher::into_serial` has been replaced by `Flasher::into_connection` (#882)
- Automatically migrate `espflash@3` configuration files to the new format (#883)
- Update dependencies to their latest versions (#893)
- `Chip::crystal_freq` has been renamed to `Chip::xtal_frequency` (#891)
- `Chip::chip_revision` has been renamed to `Chip::revision` (also applies to `minor` and `major`) (#891)
- Any reference to `esp_idf` or `EspIdf` has been cut to just `idf` (#891)
- Renamed `targets` module to `target` (#891)
- Test data is now excluded from the crates.io release (#897)
- The command module, and `Command` related structs now exist in a top level module, instead of the `connection` module (#901)
- API's that take `Option<&mut dyn ProgressCallbacks>` now take `&mut dyn ProgressCallbacks` instead (#904)
- `ProgressCallbacks::finish()` now has a `skipped: bool` parameter to indicate if a segment was skipped (#904)
- CLI usage now shows when a segment has been skipped due to already-matching checksum and when a segment is being verified (#908)

### Fixed

- Update the app image SHA in the correct location for padded images (#715)
- Fix `-s` argument collision (#731)
- `address` and `size` in `erase-region` have to be multiples of 4096 (#771)
- Fixed typos in error variant names (#782)
- Fix `read-flash` which didn't work with some lengths (#804)
- espflash can now flash an ESP32-S2 in download mode over USB (#813)
- Fixed a case where espflash transformed the firmware ELF in a way that made it unbootable (#831)
- The app descriptor is now correctly placed in the front of the binary (#835)
- espflash now extracts the MMU page size from the app descriptor (#835)
- `ResetBeforeOperation` & `ResetAfterOperation` are now public, to allow the creation of a `Connection` (#895)
- `Flasher` now respects its internal `verify` and `skip` flags for all methods. (#901)
- Progress is now reported on skipped segments and verification (#904)
- Moved the `non-interactive` flag to `ConnectArgs` so we also avoid asking the user to select a port (#906)

### Removed

- Removed the `libudev` feature (#742)
- Removed the `flasher::parse_partition_table` function (#798)
- The `FirmwareImage` trait has been removed (#802)
- The `elf` module has been removed, and its contents moved to the `image_format` module (#802)
- The `Target` trait, the `ReadEFuse` trait, and `Chip::into_target` (#891)
- The `UsbOtg` and `RtcWdtReset` traits have been removed, along with `Chip::into_rtc_wdt_reset` & `Chip::into_usb_otg` (#891)

## [3.3.0] - 2025-01-13

### Added

- Allow `partition_table_offset` to be specified in the config file. (#699)
- Support external log-processors (#705)
- Make the `libudev` dependency optional with a new - enabled by default - feature: `libudev` (#709)

### Fixed

- Only filter the list of available serial ports if a port has not been specified via CLI option or configuration file (#693)
- Address Clippy lints (#710)

## [3.2.0]

### Added

- Add new chip detect magic value, ability to read chip revision for ESP32-P4 (#686)
- Add skip update check option (#689)

### Fixed

- Fixed `partition-table-offset` argument to accept offsets in hexadecimal (#682)
- espflash defmt log didn't display timestamp, according to [defmt doc](https://defmt.ferrous-systems.com/timestamps). (#680)
- Fixed pattern matching to detect download mode over multiple lines (#685)

## [3.1.1] - 2024-08-15

### Added

- Add `hold-in-reset` and `reset` subcommands (#644)
- [cargo-espflash]: Add `--no-default-features` flag to mirror cargo features behavior (#647)
- Update `cargo` and `bytemuck` dependencies adapting code (#666)

### Fixed

- Downgrade crossterm and update time crates (#659)
- Monitor now only sends key presses on key down events

### Changed

## [3.1.0] - 2024-05-24

### Added

- Support loading flash size, frequency, and mode from the config file (#627)

### Fixed

- Fixed help text for `size` parameter of `read-flash` subcommand
- Fixed port detection on `musl` when detection returns paths starting with `/dev/`
- [cargo-espflash]: Always resolve package_id from metadata when finding bootloader and partition table (#632)
- Fixed behavior of the `--target-app-partition` flag (#634)

### Changed

- Update ESP32, ESP32-C2, ESP32-C3, ESP32-C6, ESP32-H2, ESP32-S2, ESP32-S3 stub (#638)

## [3.0.0] - 2024-03-13

### Fixed

- Fix timeout while changing the baudrate for some ESP32-S3 targets (#607)

### Changed

- Update ESP32, ESP32-C2, ESP32-C3, ESP32-C6, ESP32-H2, ESP32-S2, ESP32-S3 stub (#607, #610)

## [3.0.0-rc.2] - 2024-03-04

### Added

- Add `--list-all-ports` connection argument to avoid serial port filtering (#590)
- Allow config file to live in parent folder (#595)

### Fixed

- Change the `hard_reset` sequence to fix Windows issues (#594)
- Improve resolving non-code addresses (#603)

### Changed

- Non-linux-musl: Only list the available USB Ports by default (#590)
- `FlashData::new` now returns `crate::Error` (#591)
- Moved `reset_after_flash` method to `reset` module (#594)
- The `command` module now requires `serialport`. (#599)

## [3.0.0-rc.1] - 2024-02-16

### Added

- Add reset strategies (#487)
- Read `esp-println` generated `defmt` messages (#466)
- Add `--target-app-partition` argument to flash command (#461)
- Add `--confirm-port` argument to flash command (#455)
- Add `--chip argument` for flash and write-bin commands (#514)
- Add `--partition-table-offset` argument for specifying the partition table offset (#516)
- Add `Serialize` and `Deserialize` to `FlashFrequency`, `FlashMode` and `FlashSize` (#528)
- Add `checksum-md5` command (#536)
- Add verify and skipping of unchanged flash regions - add `--no-verify` and `--no-skip` (#538)
- Add `--min-chip-rev` argument to specify minimum chip revision (#525)
- Add `serialport` feature (#535)
- Add support for 26 MHz bootloader for ESP32 and ESP32-C2 (#553)
- Add CI check to verify that CHANGELOG is updated (#560)
- Add `--before` and `--after` reset arguments (#561)
- Add `read-flash` command (#558)
- Add HIL testing (#596)

### Fixed

- Fix printing panic backtraces when using `esp-println` and `defmt` (#496)
- Fix `defmt` parsing when data is read in parts (#503)
- Use partition table instead of hard-coded values for the location of partitions (#516)
- Fix a missed `flush` call that may be causing communication errors (#521)
- Fix "SHA-256 comparison failed: [...] attempting to boot anyway..." (#567)
- Windows: Update RST/DTR order to avoid issues (#562)
- Tolerate non-utf8 data in boot detection (#573)
- Fix flash/monitoring of 26MHz targets (#584)

### Changed

- Create `FlashData`, `FlashDataBuilder` and `FlashSettings` structs to reduce number of input arguments in some functions (#512, #566)
- `espflash` will now exit with an error if `defmt` is selected but not usable (#524)
- Unify configuration methods (#551)
- Improved symbol resolving (#581)
- Update ESP32-C2 stub (#584)
- MSRV bumped to `1.74.0` (#586)

### Removed

- Remove support for Cargo metadata configuration (#551)
- Remove support for the ESP8266 (#576)
- Remove the direct boot image format (#577)
- Remove support for Raspberry Pi's internal UART peripherals (#585)

## [2.1.0] - 2023-10-03

### Added

- Added erase-flash, erase-region, and erase-parts subcommands (#462)

### Fixed

- Fixed printing UTF-8 sequences that were read in multiple parts. (#468)

### Changed

- Update dependencies to their latest versions (#482)

## [2.0.1] - 2023-07-13

### Added

- Add help text for all subcommands (#441)

### Fixed

- Update `cargo` dependency to 0.72 (#445)

## [2.0.0]

### Fixed

- Explicitly set `bin_name` attribute for `cargo-espflash` (#432)

## [2.0.0-rc.4] - 2023-06-08

### Added

- Add `ESPFLASH_PORT` environment variable (#366)
- Added ESP32-H2 support (#371)
- Generate Shell completions (#388)
- Make the default flashing frequency target specific (#389)
- Add note about permissions on Linux (#391)
- Add a diagnostic to tell the user about the partition table format (#397)
- Add `board-info` command support in Secure Download Mode (#838)

### Fixed

- Fix `espflash::write_bin` (#353)
- Fix ESP32-C3 direct boot (#358)
- Disable watchdog timer before build (#363)
- Restore the cursor when exiting from serial port selection via Ctrl-C (#372)
- Fix chip revision check during flashing for the ESP8266 (#373)
- Fix config file parsing (#382)
- Limit default partition size (#398)
- Fix Windows installation (#399)
- Reword elf too big error (#400)
- Fix handling of serial ports on BSD systems (#415)
- Override the flash size in Flasher if provided via command-line argument (#417)

### Changed

- Simplify and improve errors (#342)
- Make `Interface` constructor public (#354)
- Update stubs from esptool v4.5 (#359)
- Update documentation (#368)
- Update `toml` dependency and fix errors, feature gate `ctrlc` dependency (#378)
- If exactly one port matches, use it (#374)
- Image header improvements and bug fixes (#375)
- Update to the latest version of addr2line and address breaking changes (#412)
- Do not require the `--partition-table` argument when erasing partitions (#413)
- Downgrade `crossterm` to `0.25.0` (#418)
- Update the supported targets for ESP32-C6/H2 (#424)
- Update flasher stubs and bootloaders (#426)

## [2.0.0-rc.3] - 2023-01-12

### Added

- Add support for flashing the ESP32-C6 (#317)
- Add an optional callback trait which can be implemented and provided to most flashing functions (#333)

### Fixed

- Various fixes and improvements relating to crystal frequency and serial monitor for the ESP32-C2 (#314, #315, #330)

### Changed

- Reorder ports so that known ports appear first in CLI (#324)
- Make the flasher return a struct of device information instead of printing directly (#328)
- CLI improvements and dependency updates (#334)
- Use the flasher stub by default (#337)
- Mark public enums as `#[non_exhaustive]` for semver compatibility (#338)
- If a bootloader and/or partition table other than the defaults have been provided, indicate such (#339)

## [2.0.0-rc.2] - 2022-12-07

### Added

- Add option to supply the `ELF` image path in the monitor subcommand (#292)
- Add support for using custom cargo metadata when in a workspace (#300)

### Fixed

- Fix typo in `ImageFormatKind`'s `FromStr` implementation (#308)

### Changed

- Report the image and partition size in the error (#293)
- Allow `SerialPortType::PciPort` during port detection (#295)
- Update dependencies to their latest versions (#299)
- Clean up unused code, optimize comparison in `find_serial_port` (#302)
- Make command module public (#303)
- Display the newer `v{major}.{minor}` chip revision format (#307)

## [2.0.0-rc.1] - 2022-11-07

### Added

- Add support for erasing any partition (#273)

### Fixed

- Various bugfixes, plenty of cleanup and simplification

### Changed

- Redesign of the command-line interface (#239)
- Extract the partition table handling code into a separate package, `esp-idf-part` (#243)
- A bunch of refactoring (#246, #247, #249)
- Updated to `clap@4.0.x` (#251)
- Replace the `espmonitor` dependency with our own home-grown monitor (#254)
- Use logging instead of `println!()` (#256)
- Use newest bootloaders from ESP-IDF (#278)
- Improved documentation and testing

## [1.7.0] - 2022-09-16

## [1.6.0] - 2022-07-11

## [1.5.1] - 2022-05-20

## [1.5.0] - 2022-05-11

## [1.4.1] - 2022-04-16

## [1.4.0] - 2022-04-06

## [1.3.0] - 2022-02-18

## [1.2.0] - 2021-12-15

## [1.1.0] - 2021-10-16

## [1.0.1] - 2021-09-23

## [1.0.0] - 2021-09-21

[Unreleased]: https://github.com/esp-rs/espflash/compare/v4.7.0...HEAD
[4.7.0]: https://github.com/esp-rs/espflash/compare/v4.6.0...v4.7.0
[4.6.0]: https://github.com/esp-rs/espflash/compare/v4.5.0...v4.6.0
[4.5.0]: https://github.com/esp-rs/espflash/compare/v4.4.0...v4.5.0
[4.4.0]: https://github.com/esp-rs/espflash/compare/v4.3.0...v4.4.0
[4.3.0]: https://github.com/esp-rs/espflash/compare/v4.2.0...v4.3.0
[4.2.0]: https://github.com/esp-rs/espflash/compare/v4.1.0...v4.2.0
[4.1.0]: https://github.com/esp-rs/espflash/compare/v4.0.1...v4.1.0
[4.0.1]: https://github.com/esp-rs/espflash/compare/v4.0.0...v4.0.1
[4.0.0]: https://github.com/esp-rs/espflash/compare/v3.3.0...v4.0.0
[3.3.0]: https://github.com/esp-rs/espflash/compare/v3.2.0...v3.3.0
[3.2.0]: https://github.com/esp-rs/espflash/compare/v3.1.1...v3.2.0
[3.1.1]: https://github.com/esp-rs/espflash/compare/v3.1.0...v3.1.1
[3.1.0]: https://github.com/esp-rs/espflash/compare/v3.0.0...v3.1.0
[3.0.0]: https://github.com/esp-rs/espflash/compare/v3.0.0-rc.2...v3.0.0
[3.0.0-rc.2]: https://github.com/esp-rs/espflash/compare/v3.0.0-rc.1...v3.0.0-rc.2
[3.0.0-rc.1]: https://github.com/esp-rs/espflash/compare/v2.1.0...v3.0.0-rc.1
[2.1.0]: https://github.com/esp-rs/espflash/compare/v2.0.1...v2.1.0
[2.0.1]: https://github.com/esp-rs/espflash/compare/v2.0.0...v2.0.1
[2.0.0]: https://github.com/esp-rs/espflash/compare/v2.0.0-rc.4...v2.0.0
[2.0.0-rc.4]: https://github.com/esp-rs/espflash/compare/v2.0.0-rc.3...v2.0.0-rc.4
[2.0.0-rc.3]: https://github.com/esp-rs/espflash/compare/v2.0.0-rc.2...v2.0.0-rc.3
[2.0.0-rc.2]: https://github.com/esp-rs/espflash/compare/v2.0.0-rc.1...v2.0.0-rc.2
[2.0.0-rc.1]: https://github.com/esp-rs/espflash/compare/v1.7.0...v2.0.0-rc.1
[1.7.0]: https://github.com/esp-rs/espflash/compare/v1.6.0...v1.7.0
[1.6.0]: https://github.com/esp-rs/espflash/compare/v1.5.1...v1.6.0
[1.5.1]: https://github.com/esp-rs/espflash/compare/v1.5.0...v1.5.1
[1.5.0]: https://github.com/esp-rs/espflash/compare/v1.4.1...v1.5.0
[1.4.1]: https://github.com/esp-rs/espflash/compare/v1.4.0...v1.4.1
[1.4.0]: https://github.com/esp-rs/espflash/compare/v1.3.0...v1.4.0
[1.3.0]: https://github.com/esp-rs/espflash/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/esp-rs/espflash/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/esp-rs/espflash/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/esp-rs/espflash/compare/v1.0.0...v1.0.1
[1.0.0]: https://github.com/esp-rs/espflash/releases/tag/v1.0.0
