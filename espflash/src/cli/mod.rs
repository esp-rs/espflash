//! Types and functions for the command-line interface
//!
//! The contents of this module are intended for use with the [cargo-espflash]
//! and [espflash] command-line applications, and are likely not of much use
//! otherwise.
//!
//! Important note: The cli module DOES NOT provide SemVer guarantees,
//! feel free to opt-out by disabling the default `cli` feature.
//!
//! [cargo-espflash]: https://crates.io/crates/cargo-espflash
//! [espflash]: https://crates.io/crates/espflash

#![allow(missing_docs)]

use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs::{self, File},
    io::{Read, Write},
    num::ParseIntError,
    path::{Path, PathBuf},
};

use clap::{Args, ValueEnum};
use clap_complete::Shell;
use comfy_table::{Attribute, Cell, Color, Table, modifiers, presets::UTF8_FULL};
use config::{PortConfig, ProjectConfig};
use esp_idf_part::{DataType, Partition, PartitionTable};
use indicatif::{HumanCount, ProgressBar, style::ProgressStyle};
use log::{debug, info, warn};
use miette::{IntoDiagnostic, Result, WrapErr};
use object::{Endianness, read::elf::ElfFile32};
use serde::{Deserialize, Serialize};
use serialport::{FlowControl, SerialPortInfo, SerialPortType, UsbPortInfo};

use self::{
    config::Config,
    monitor::{LogFormat, UnwindTables, check_monitor_args, monitor},
};
use crate::{
    connection::{
        Connection,
        reset::{ResetAfterOperation, ResetBeforeOperation},
    },
    error::{Error, MissingPartition, MissingPartitionTable},
    flasher::{
        DeviceInfo,
        FLASH_SECTOR_SIZE,
        FlashData,
        FlashFrequency,
        FlashMode,
        FlashSettings,
        FlashSize,
        Flasher,
    },
    image_format::{
        ImageFormat,
        ImageFormatKind,
        Metadata,
        direct_boot::DirectBootFormat,
        idf::IdfBootloaderFormat,
    },
    target::{Chip, ProgressCallbacks, XtalFrequency},
};

pub mod config;
pub mod monitor;

mod serial;

/// Establish a connection with a target device
#[derive(Debug, Args, Clone)]
#[non_exhaustive]
pub struct ConnectArgs {
    /// Reset operation to perform after connecting to the target
    #[arg(short = 'a', long, default_value = "hard-reset")]
    pub after: ResetAfterOperation,
    /// Baud rate at which to communicate with target device
    #[arg(short = 'B', long, env = "ESPFLASH_BAUD")]
    pub baud: Option<u32>,
    /// Reset operation to perform before connecting to the target
    #[arg(short = 'b', long, default_value = "default-reset")]
    pub before: ResetBeforeOperation,
    /// Target device
    #[arg(short = 'c', long)]
    pub chip: Option<Chip>,
    /// Require confirmation before auto-connecting to a recognized device.
    #[arg(long)]
    pub confirm_port: bool,
    /// List all available ports.
    #[arg(long)]
    pub list_all_ports: bool,
    /// Do not use the RAM stub for loading
    #[arg(long)]
    pub no_stub: bool,
    /// Serial port connected to target device
    #[arg(short = 'p', long, env = "ESPFLASH_PORT")]
    pub port: Option<String>,
    /// Avoids asking the user for interactions like selecting/resetting the
    /// device. The monitor still reads keys, but only when stdin is a terminal
    /// and espflash runs in the foreground
    #[arg(long)]
    pub non_interactive: bool,
    /// Wait for the serial port to appear instead of failing when it is not
    /// present. Without a port, waits for a configured USB device if there is
    /// one, otherwise for any serial port. There is no timeout; press Ctrl+C
    /// to stop waiting
    #[arg(long)]
    pub wait: bool,
}

/// Generate completions for the given shell
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct CompletionsArgs {
    /// Shell to generate completions for.
    pub shell: Shell,
}

/// Erase entire flash of target device
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct EraseFlashArgs {
    /// Connection configuration
    #[clap(flatten)]
    pub connect_args: ConnectArgs,
}

/// Erase specified region of flash
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct EraseRegionArgs {
    /// Connection configuration
    #[clap(flatten)]
    pub connect_args: ConnectArgs,
    /// Start address
    ///
    /// Must be multiple of 4096(0x1000)
    #[arg(value_parser = parse_u32)]
    pub address: u32,
    /// Size of the region to erase
    ///
    /// Must be multiple of 4096(0x1000)
    #[arg(value_parser = parse_u32)]
    pub size: u32,
}

/// Configure communication with the target device's flash
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct FlashConfigArgs {
    /// Flash frequency
    #[arg(short = 'f', long, value_name = "FREQ", value_enum)]
    pub flash_freq: Option<FlashFrequency>,
    /// Flash mode to use
    #[arg(short = 'm', long, value_name = "MODE", value_enum)]
    pub flash_mode: Option<FlashMode>,
    /// Flash size of the target
    #[arg(short = 's', long, value_name = "SIZE", value_enum)]
    pub flash_size: Option<FlashSize>,
}

/// Flash an application to a target device
#[derive(Debug, Args)]
#[non_exhaustive]
#[group(skip)]
pub struct FlashArgs {
    /// Open a serial monitor after flashing
    #[arg(short = 'M', long)]
    pub monitor: bool,
    /// Monitor configuration
    #[clap(flatten)]
    pub monitor_args: MonitorConfigArgs,
    /// Load the application to RAM instead of Flash
    #[arg(long)]
    pub ram: bool,
    /// Don't verify the flash contents after flashing
    #[arg(long)]
    pub no_verify: bool,
    /// Don't skip flashing of parts with matching checksum
    #[arg(long)]
    pub no_skip: bool,
    /// Image related arguments
    #[clap(flatten)]
    pub image: ImageArgs,
    /// Erase partitions by label
    ///
    /// Only valid when using the `esp-idf` format.
    #[arg(long, value_name = "LABELS", value_delimiter = ',')]
    pub erase_parts: Option<Vec<String>>,
    /// Erase specified data partitions
    ///
    /// Only valid when using the `esp-idf` format.
    #[arg(long, value_name = "PARTS", value_enum, value_delimiter = ',')]
    pub erase_data_parts: Option<Vec<DataType>>,
}

/// Operations for ESP-IDF partition tables
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct PartitionTableArgs {
    /// Optional output file name, if unset will output to stdout
    #[arg(short = 'o', long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Input partition table
    #[arg(value_name = "FILE")]
    partition_table: PathBuf,
    /// Convert CSV partition table to binary representation
    #[arg(long, conflicts_with = "to_csv")]
    to_binary: bool,
    /// Convert binary partition table to CSV representation
    #[arg(long, conflicts_with = "to_binary")]
    to_csv: bool,
}

/// Reads the content of flash memory and saves it to a file
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct ReadFlashArgs {
    /// Address to start reading from
    #[arg(value_parser = parse_u32)]
    pub address: u32,
    /// Size of each individual packet of data
    ///
    /// Defaults to 0x1000 (FLASH_SECTOR_SIZE), which is also the largest block
    /// the flash stub accepts. Without the stub, the ROM always sends 64-byte
    /// blocks and this has no effect.
    #[arg(long, default_value = "0x1000", value_parser = parse_read_block_size)]
    pub block_size: u32,
    /// Connection configuration
    #[clap(flatten)]
    connect_args: ConnectArgs,
    /// Size of the region to read
    #[arg(value_parser = parse_u32)]
    pub size: u32,
    /// File name to save the read data to
    pub file: PathBuf,
    /// Maximum number of un-acked packets
    ///
    /// Has no effect: the flash stub always waits for each packet to be
    /// acknowledged, and the ROM ignores the value.
    #[arg(long, default_value = "64", value_parser = parse_u32)]
    pub max_in_flight: u32,
}

/// Save the image to disk instead of flashing to device.
#[derive(Debug, Args)]
#[non_exhaustive]
#[group(skip)]
pub struct SaveImageArgs {
    /// Chip to create an image for.
    #[arg(long, value_enum)]
    pub chip: Chip,
    /// File name to save the generated image to.
    pub file: PathBuf,
    /// Boolean flag to merge binaries into single binary.
    #[arg(long)]
    pub merge: bool,
    /// Don't pad the image to the flash size.
    #[arg(long, requires = "merge")]
    pub skip_padding: bool,
    /// Crystal frequency of the target
    #[arg(long, short = 'x')]
    pub xtal_freq: Option<XtalFrequency>,
    #[clap(flatten)]
    /// Image arguments.
    pub image: ImageArgs,
}

/// Image arguments needed for image generation.
#[derive(Debug, Args)]
#[non_exhaustive]
#[group(skip)]
pub struct ImageArgs {
    /// Minimum chip revision supported by image, in format: major.minor
    #[arg(long, default_value = "0.0", value_parser = parse_chip_rev)]
    pub min_chip_rev: u16,
    /// MMU page size.
    #[arg(long, value_name = "MMU_PAGE_SIZE", value_parser = parse_u32)]
    pub mmu_page_size: Option<u32>,
    /// Skip checking whether the app descriptor is present in the image.
    #[arg(long = "ignore-app-descriptor", visible_alias ="ignore_app_descriptor",default_value_t = true, action = clap::ArgAction::SetFalse)]
    pub check_app_descriptor: bool, // todo: remove ignore_app_descriptor alias before v5
}

/// ESP-IDF image format arguments
#[derive(Debug, Args, Clone, Deserialize, Serialize, Default)]
#[non_exhaustive]
#[group(skip)]
pub struct IdfFormatArgs {
    /// Path to a binary ESP-IDF bootloader file
    #[arg(long, value_name = "FILE")]
    pub bootloader: Option<PathBuf>,
    /// Path to a CSV file containing partition table
    #[arg(long, value_name = "FILE")]
    pub partition_table: Option<PathBuf>,
    /// Partition table offset
    ///
    /// Defaults to 0x8000 for the bundled bootloader, and to 0x1000 below the
    /// first partition for a bootloader given with `--bootloader`.
    #[arg(long, value_name = "OFFSET", value_parser = parse_u32)]
    pub partition_table_offset: Option<u32>,
    /// Label of target app partition
    #[arg(long, value_name = "LABEL")]
    pub target_app_partition: Option<String>,
}

/// Arguments for connection and monitoring
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct MonitorArgs {
    /// Connection configuration
    #[clap(flatten)]
    connect_args: ConnectArgs,
    /// Monitoring arguments
    #[clap(flatten)]
    monitor_args: MonitorConfigArgs,
}

/// Open the serial monitor without flashing
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct MonitorConfigArgs {
    /// Baud rate at which to monitor the target device
    #[arg(short = 'r', long, env = "MONITOR_BAUD", default_value = "115_200", value_parser = parse_nonzero_u32)]
    pub monitor_baud: u32,
    /// ELF image to load the symbols from
    #[arg(long, value_name = "FILE")]
    pub elf: Option<PathBuf>,
    /// Optional ELF image to load ROM symbols from - if not given espflash will
    /// try to use a matching built-in ROM
    #[arg(long, value_name = "FILE")]
    pub rom_elf: Option<PathBuf>,
    /// Do not reset the device before monitoring
    ///
    /// With `monitor`, the device is not reset at all: this implies `--before
    /// no-reset-no-sync`, which requires `--chip`. Nothing is read from the
    /// device, so ROM addresses are only resolved with `--rom-elf`, and an
    /// ESP32-C2 with a 26 MHz crystal needs `--monitor-baud 74880`. With
    /// `flash --monitor`, only the reset after flashing is skipped, and only
    /// together with `--non-interactive`.
    #[arg(long)]
    pub no_reset: bool,
    /// The encoding of the target's serial output.
    #[arg(long, short = 'L')]
    log_format: Option<LogFormat>,
    /// The format of the printed defmt messages.
    ///
    /// You can also use one of two presets: oneline (default) and full.
    ///
    /// See <https://defmt.ferrous-systems.com/custom-log-output>
    #[arg(long, short = 'F')]
    output_format: Option<String>,
    /// External log processors to use (comma separated executables)
    #[arg(long)]
    processors: Option<String>,
    /// Disable address resolution for a smaller log output
    #[arg(long)]
    pub no_addresses: bool,
    /// Try to resolve all addresses, even well-known misleading ones
    #[arg(long)]
    pub all_addresses: bool,
    /// Which unwind tables of the ELF to decode stack dumps with (default:
    /// auto)
    #[arg(long)]
    pub unwind_tables: Option<UnwindTables>,
}

/// Arguments for MD5 checksum calculation
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct ChecksumMd5Args {
    /// Start address
    #[clap(value_parser=parse_u32)]
    address: u32,
    /// Size of the region to check
    #[clap(value_parser=parse_u32)]
    size: u32,
    /// Connection configuration
    #[clap(flatten)]
    connect_args: ConnectArgs,
}

/// List the available serial ports.
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct ListPortsArgs {
    /// List all available serial ports, instead of just those likely to be
    /// development boards. Includes non-usb ports such as PCI devices.
    #[arg(short = 'a', long)]
    pub list_all_ports: bool,

    /// Only print the name of the ports and nothing else. Useful for scripting.
    #[arg(short, long)]
    pub name_only: bool,
}

/// Writes a binary file to a specific address in the chip's flash
#[derive(Debug, Args)]
#[non_exhaustive]
pub struct WriteBinArgs {
    /// Address at which to write the binary file
    #[arg(value_parser = parse_u32)]
    pub address: u32,
    /// File containing the binary data to write
    pub file: String,
    /// Connection configuration
    #[clap(flatten)]
    connect_args: ConnectArgs,
    /// Don't verify the flash contents after writing
    #[arg(long)]
    pub no_verify: bool,
    /// Don't skip writing if the flash already contains the same data
    #[arg(long)]
    pub no_skip: bool,
    /// Open a serial monitor after writing
    #[arg(short = 'M', long)]
    pub monitor: bool,
    /// Serial monitor configuration
    #[clap(flatten)]
    pub monitor_args: MonitorConfigArgs,
}

/// Parses a bootloader file from a path
pub fn parse_bootloader(path: &Path) -> Result<Vec<u8>, Error> {
    // If the '--bootloader' option is provided, load the binary file at the
    // specified path.
    fs::canonicalize(path)
        .and_then(fs::read)
        .map_err(|e| Error::FileOpenError(path.display().to_string(), e))
}

/// Parses a non-zero integer, in base-10 or hexadecimal format, into a [u32]
fn parse_nonzero_u32(input: &str) -> Result<u32, String> {
    match parse_u32(input) {
        Ok(0) => Err("must not be 0".to_owned()),
        result => result.map_err(|e| e.to_string()),
    }
}

/// The flash stub rejects `READ_FLASH` blocks larger than one sector with a
/// bare `Other (0x0)` error, so refuse them before connecting.
fn parse_read_block_size(input: &str) -> Result<u32, String> {
    let size = parse_nonzero_u32(input)?;
    if size > FLASH_SECTOR_SIZE as u32 {
        return Err(format!(
            "must be at most {FLASH_SECTOR_SIZE:#x}, the largest block the flash stub accepts"
        ));
    }
    Ok(size)
}

/// Parses an integer, in base-10 or hexadecimal format, into a [u32]
pub fn parse_u32(input: &str) -> Result<u32, ParseIntError> {
    let input: &str = &input.replace('_', "");
    let (s, radix) = if input.len() > 2 && matches!(&input[0..2], "0x" | "0X") {
        (&input[2..], 16)
    } else {
        (input, 10)
    };

    u32::from_str_radix(s, radix)
}

/// Select a serial port and establish a connection with a target device
pub fn connect(
    args: &ConnectArgs,
    config: &Config,
    no_verify: bool,
    no_skip: bool,
) -> Result<Flasher> {
    connect_with(args, config, no_verify, no_skip, false)
}

/// Like [connect]. With `listen_only`, which needs `--before
/// no-reset-no-sync`, the device is expected to run its application: no
/// loader commands are sent to it.
fn connect_with(
    args: &ConnectArgs,
    config: &Config,
    no_verify: bool,
    no_skip: bool,
    listen_only: bool,
) -> Result<Flasher> {
    if !listen_only
        && (args.before == ResetBeforeOperation::NoReset
            || args.before == ResetBeforeOperation::NoResetNoSync)
    {
        warn!(
            "Pre-connection option '{:#?}' was selected. Connection may fail if the chip is not in bootloader or flasher stub mode.",
            args.before
        );
    }

    let port_info = serial::serial_port_info(args, config)?;

    // Attempt to open the serial port and set its initial baud rate.
    info!("Serial port: '{}'", port_info.port_name);
    info!("Connecting...");

    let serial_port = serial::open_port(&port_info.port_name, args.wait)
        .map_err(Error::from)
        .wrap_err_with(|| format!("Failed to open serial port {}", port_info.port_name))?;

    // NOTE: since `serial_port_info` filters out all PCI Port and Bluetooth
    //       serial ports, we can just pretend these types don't exist here.
    let port_info = match port_info.port_type {
        SerialPortType::UsbPort(info) => info,
        SerialPortType::PciPort | SerialPortType::Unknown => {
            debug!("Matched `SerialPortType::PciPort or ::Unknown`");
            UsbPortInfo {
                vid: 0,
                pid: 0,
                serial_number: None,
                manufacturer: None,
                product: None,
            }
        }
        _ => unreachable!(),
    };

    let mut connection = Connection::new(
        *Box::new(serial_port),
        port_info,
        args.after,
        args.before,
        args.baud
            .or(config.project_config.baudrate)
            .unwrap_or(115_200),
    );
    connection.listen_only = listen_only;
    Ok(Flasher::connect(
        connection,
        !args.no_stub,
        !no_verify,
        !no_skip,
        args.chip,
        args.baud.or(config.project_config.baudrate),
    )?)
}

/// Connect to a target device and print information about its chip
pub fn board_info(args: &ConnectArgs, config: &Config) -> Result<()> {
    let mut flasher = connect(args, config, true, true)?;
    print_board_info(&mut flasher)?;

    let chip = flasher.chip();
    if chip != Chip::Esp32 {
        let security_info = flasher.security_info()?;
        println!("{security_info}");
    } else {
        println!("Security features: None");
    }

    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    Ok(())
}

/// Connect to a target device and calculate the checksum of the given region
pub fn checksum_md5(args: &ChecksumMd5Args, config: &Config) -> Result<()> {
    let mut flasher = connect(&args.connect_args, config, true, true)?;

    let checksum = flasher.checksum_md5(args.address, args.size)?;
    // Pad to 32 digits: an MD5 digest with a leading zero must still compare
    // equal to md5sum output.
    println!("0x{checksum:032x}");

    let chip = flasher.chip();
    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    Ok(())
}

/// List the available serial ports.
pub fn list_ports(args: &ListPortsArgs, config: &PortConfig) -> Result<()> {
    let mut ports: Vec<SerialPortInfo> = serial::detect_usb_serial_ports(args.list_all_ports)?
        .into_iter()
        .filter(|p| args.list_all_ports || serial::known_ports_filter(p, config))
        .collect();
    if ports.is_empty() {
        if !args.name_only {
            println!(
                "No {}serial ports found.",
                if args.list_all_ports { "" } else { "known " }
            );
        }
    } else {
        // We want display columns so we determine a width for each field
        let name_width = ports.iter().map(|p| p.port_name.len()).max().unwrap_or(13) + 2;
        let manufacturer_width = ports
            .iter()
            .filter_map(|p| match &p.port_type {
                SerialPortType::UsbPort(p) => serial::usb_manufacturer(p).map(|m| m.len()),
                _ => None,
            })
            .max()
            .unwrap_or(15)
            + 2;

        ports.sort_by(|p1, p2| {
            p1.port_name
                .to_lowercase()
                .cmp(&p2.port_name.to_lowercase())
        });
        for port in ports {
            if args.name_only {
                println!("{}", port.port_name)
            } else {
                match port.port_type {
                    SerialPortType::BluetoothPort => {
                        println!(
                            "{0: <name_width$}Bluetooth serial port",
                            port.port_name,
                            name_width = name_width + 11
                        )
                    }
                    SerialPortType::UsbPort(p) => {
                        println!(
                            "{0: <name_width$}{3:04X}:{4:04X}  {1: <manufacturer_width$}{2}",
                            port.port_name,
                            serial::usb_manufacturer(&p).unwrap_or_default(),
                            serial::usb_product(&port.port_name, &p).unwrap_or_default(),
                            p.vid,
                            p.pid,
                            name_width = name_width,
                            manufacturer_width = manufacturer_width,
                        )
                    }
                    SerialPortType::PciPort => {
                        println!(
                            "{0: <name_width$}PCI serial port",
                            port.port_name,
                            name_width = name_width + 11
                        )
                    }
                    SerialPortType::Unknown => {
                        println!(
                            "{0: <name_width$}Unknown type of port",
                            port.port_name,
                            name_width = name_width + 11
                        )
                    }
                }
            }
        }
    }
    Ok(())
}

/// Generate shell completions for the given shell
pub fn completions(args: &CompletionsArgs, app: &mut clap::Command, bin_name: &str) -> Result<()> {
    clap_complete::generate(args.shell, app, bin_name, &mut std::io::stdout());

    Ok(())
}

/// Parses chip revision from string to major * 100 + minor format
pub fn parse_chip_rev(chip_rev: &str) -> Result<u16> {
    chip_rev
        .split_once('.')
        .and_then(|(major, minor)| {
            let major: u16 = major.parse().ok()?;
            let minor = minor.parse().ok().filter(|&minor| minor <= 99)?;
            major.checked_mul(100)?.checked_add(minor)
        })
        .ok_or_else(|| {
            Error::ParseChipRevError {
                chip_rev: chip_rev.to_string(),
            }
            .into()
        })
}

/// Print information about a chip
pub fn print_board_info(flasher: &mut Flasher) -> Result<DeviceInfo> {
    let info = flasher.device_info()?;
    print!("Chip type:         {}", info.chip);

    if let Some((major, minor)) = info.revision {
        println!(" (revision v{major}.{minor})");
    } else {
        println!();
    }

    println!("Crystal frequency: {}", info.crystal_frequency);
    println!("Flash size:        {}", info.flash_size);
    if !info.features.is_empty() {
        println!("Features:          {}", info.features.join(", "));
    }

    if let Some(ref mac) = info.mac_address {
        println!("MAC address:       {mac}");
    }

    Ok(info)
}

#[derive(Debug)]
pub struct MonitorElfs<'a> {
    elfs: Vec<Cow<'a, [u8]>>,
}

impl<'a> MonitorElfs<'a> {
    pub fn refs(&self) -> Vec<&[u8]> {
        self.elfs.iter().map(|elf| elf.as_ref()).collect()
    }
}

pub fn preprocess_monitor_args(
    chip: Chip,
    xtal_frequency: XtalFrequency,
    monitor_args: &mut MonitorConfigArgs,
) {
    // The 26MHz ESP32-C2's need to be treated as a special case.
    if chip == Chip::Esp32c2
        && xtal_frequency == XtalFrequency::_26Mhz
        && monitor_args.monitor_baud == 115_200
    {
        // 115_200 * 26 MHz / 40 MHz = 74_880
        monitor_args.monitor_baud = 74_880;
    }
}

/// Skips the reset of a monitor opened right after flashing, if the device was
/// already reset over USB-Serial-JTAG, with a hard or a watchdog reset.
///
/// The monitor receives the output of that boot regardless of the baud rate,
/// so resetting the device again would only interrupt it. Over UART, the
/// monitor still resets the device to receive the boot output at the monitor
/// baud rate.
pub fn skip_monitor_reset_after_flash(flasher: &mut Flasher, monitor_args: &mut MonitorConfigArgs) {
    let connection = flasher.connection();
    if matches!(
        connection.after_operation(),
        ResetAfterOperation::HardReset | ResetAfterOperation::WatchdogReset
    ) && connection.is_using_usb_serial_jtag()
    {
        monitor_args.no_reset = true;
    }
}

/// Collects the ELF files the monitor resolves addresses with: the firmware,
/// and the ROM given with `--rom-elf` or else the built-in one matching
/// `dev_info`, if the device information was read.
pub fn load_monitor_elfs<'a>(
    firmware_elf: Option<&'a [u8]>,
    monitor_args: &MonitorConfigArgs,
    dev_info: Option<&DeviceInfo>,
) -> Result<MonitorElfs<'a>> {
    let mut elfs = Vec::new();

    if let Some(firmware_elf) = firmware_elf {
        elfs.push(Cow::Borrowed(firmware_elf));
    }

    if let Some(rom) = &monitor_args.rom_elf {
        elfs.push(Cow::Owned(fs::read(rom).into_diagnostic()?));
    } else if let Some(rom) = dev_info.and_then(DeviceInfo::rom) {
        elfs.push(Cow::Owned(rom));
    }

    Ok(MonitorElfs { elfs })
}

/// Reads the ELF given with `--elf`, if any, for the monitor of a command that
/// doesn't flash an ELF itself
pub fn read_monitor_elf(monitor_args: &MonitorConfigArgs) -> Result<Option<Vec<u8>>> {
    let Some(path) = &monitor_args.elf else {
        return Ok(None);
    };

    fs::read(path)
        .map(Some)
        .map_err(|e| Error::FileOpenError(path.display().to_string(), e).into())
}

/// Makes the monitor of a command that flashes an ELF use that ELF
///
/// The flashed image is what runs on the device, so an ELF given with `--elf`
/// is ignored, with a warning when a monitor is opened.
pub fn use_flashed_elf_for_monitor(
    monitor_args: &mut MonitorConfigArgs,
    image: &Path,
    monitor: bool,
) {
    if let Some(warning) = ignored_elf_warning(monitor_args.elf.as_deref(), image, monitor) {
        warn!("{warning}");
    }

    monitor_args.elf = Some(image.to_path_buf());
}

fn ignored_elf_warning(elf: Option<&Path>, image: &Path, monitor: bool) -> Option<String> {
    let elf = elf?;
    let same_file = elf == image
        || matches!(
            (fs::canonicalize(elf), fs::canonicalize(image)),
            (Ok(elf), Ok(image)) if elf == image
        );

    (monitor && !same_file).then(|| {
        format!(
            "`--elf` is ignored when flashing, the monitor uses the symbols of the flashed image '{}'",
            image.display()
        )
    })
}

/// Apply `--no-reset` of the `monitor` command to the connection arguments
///
/// Monitoring without a reset must not reset the device when connecting
/// either, so this selects `--before no-reset-no-sync`, which requires the
/// chip to be given. Any other `--before` value than the default contradicts
/// `--no-reset` and is an error.
fn apply_monitor_no_reset(connect_args: &mut ConnectArgs, no_reset: bool) -> Result<()> {
    if !no_reset {
        return Ok(());
    }

    if !matches!(
        connect_args.before,
        ResetBeforeOperation::DefaultReset | ResetBeforeOperation::NoResetNoSync
    ) {
        let before = connect_args
            .before
            .to_possible_value()
            .map(|value| value.get_name().to_string())
            .unwrap_or_else(|| connect_args.before.to_string());
        return Err(miette::miette!(
            "`monitor --no-reset` implies `--before no-reset-no-sync` and cannot be used with `--before {before}`"
        ));
    }
    connect_args.before = ResetBeforeOperation::NoResetNoSync;

    if connect_args.chip.is_none() {
        return Err(Error::ChipNotProvided.into());
    }

    Ok(())
}

/// Open a serial monitor
pub fn serial_monitor(args: MonitorArgs, config: &Config) -> Result<()> {
    let mut connect_args = args.connect_args.clone();
    debug!("The flash stub is not used by `monitor`, `--no-stub` has no effect");
    connect_args.no_stub = true;
    apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset)?;
    // With `--no-reset` the application keeps running and does not answer the
    // loader's commands, so nothing is read from the device.
    let listen_only = args.monitor_args.no_reset;
    let firmware_elf = read_monitor_elf(&args.monitor_args)?;
    let mut flasher = connect_with(&connect_args, config, true, true, listen_only)?;
    let pid = flasher.connection().usb_pid();

    let chip = flasher.chip();
    let (dev_info, xtal_frequency) = if listen_only {
        (None, chip.default_xtal_frequency())
    } else {
        let dev_info = flasher.device_info()?;
        (Some(dev_info), chip.xtal_frequency(flasher.connection())?)
    };

    ensure_chip_compatibility(chip, firmware_elf.as_deref())?;

    let mut monitor_args = args.monitor_args;
    preprocess_monitor_args(chip, xtal_frequency, &mut monitor_args);

    let elfs = load_monitor_elfs(firmware_elf.as_deref(), &monitor_args, dev_info.as_ref())?;
    let elf_refs = elfs.refs();

    // UsbJtagSerialReset issues USB_UART_CHIP_RESET, which does not
    // re-initialize the RISC-V debug module, which causes probe-rs JTAG
    // sessions to timing out on DMI access. rtc_wdt_reset performs a full
    // chip reset that fixes this, but also causes USB re-enumeration, so
    // the port must be reopened.
    if args.connect_args.non_interactive
        && !monitor_args.no_reset
        && flasher.connection().is_using_usb_serial_jtag()
        && chip
            .can_rtc_wdt_reset(flasher.connection())
            .unwrap_or(false)
    {
        let port_name = serial::serial_port_info(&args.connect_args, config)?.port_name;
        chip.rtc_wdt_reset(flasher.connection())?;
        drop(flasher);

        // Reopen the port after the reset
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let serial = serialport::new(&port_name, monitor_args.monitor_baud)
            .flow_control(FlowControl::None)
            .open_native()
            .map_err(Error::from)
            .wrap_err_with(|| format!("Failed to reopen serial port {port_name}"))?;
        monitor_args.no_reset = true;
        return monitor(
            serial,
            elf_refs,
            pid,
            monitor_args,
            args.connect_args.non_interactive,
        );
    }

    monitor(
        flasher.into(),
        elf_refs,
        pid,
        monitor_args,
        args.connect_args.non_interactive,
    )
}

/// Convert the provided firmware image from ELF to binary
pub fn save_elf_as_image<'a>(
    image_path: PathBuf,
    flash_size: Option<FlashSize>,
    merge: bool,
    skip_padding: bool,
    image_format: ImageFormat<'a>,
) -> Result<()> {
    let metadata = image_format.metadata();
    if let Some(app_size) = metadata.get("app_size") {
        let app_size = app_size.parse::<u32>().unwrap();
        let part_size = metadata.get("part_size").map(|s| s.parse::<u32>().unwrap());

        display_image_size(app_size, part_size);
    }

    if merge {
        let mut image = Vec::new();
        for segment in image_format.flash_segments() {
            let addr = segment.addr as usize;
            if addr < image.len() {
                return Err(miette::miette!(
                    "The segment at {addr:#x} overlaps the previous one, which ends at {:#x}",
                    image.len()
                ));
            }
            image.resize(addr, 0xff);
            image.extend_from_slice(&segment.data);
        }

        if !skip_padding {
            // Take flash_size as input parameter, if None, use default value of
            // 4Mb
            let flash_size = flash_size.unwrap_or_default();
            if image.len() > flash_size.size() as usize {
                return Err(miette::miette!(
                    "The merged image ({:#x} bytes) does not fit into the {flash_size} flash",
                    image.len()
                ));
            }
            image.resize(flash_size.size() as usize, 0xff);
        }

        fs::write(image_path, image).into_diagnostic()?;
    } else {
        match image_format.ota_segments().as_slice() {
            [single] => fs::write(&image_path, &single.data).into_diagnostic()?,
            parts => {
                for part in parts {
                    let part_path = format!("{:#x}_{}", part.addr, image_path.display());
                    fs::write(part_path, &part.data).into_diagnostic()?
                }
            }
        }
    }

    info!("Image successfully saved!");

    Ok(())
}

/// Displays the image or app size
pub(crate) fn display_image_size(app_size: u32, part_size: Option<u32>) {
    if let Some(part_size) = part_size {
        let percent = app_size as f32 / part_size as f32 * 100.0;
        println!(
            "App/part. size:    {}/{} bytes, {:.2}%",
            HumanCount(app_size as u64),
            HumanCount(part_size as u64),
            percent
        );
    } else {
        println!("App size:          {} bytes", HumanCount(app_size as u64));
    }
}

/// Progress callback implementations for use in `cargo-espflash` and `espflash`
#[derive(Debug, Default)]
pub struct EspflashProgress {
    pb: Option<ProgressBar>,
    verifying: bool,
}

impl ProgressCallbacks for EspflashProgress {
    /// Initialize the progress bar
    fn init(&mut self, addr: u32, len: usize) {
        let pb = ProgressBar::new(len as u64)
            .with_message(format!("{addr:<#8X}"))
            .with_style(
                ProgressStyle::default_bar()
                    .template("[{elapsed_precise}] [{bar:40}] {pos:>7}/{len:7} {msg}")
                    .unwrap()
                    .progress_chars("=> "),
            );

        self.pb = Some(pb);
        self.verifying = false;
    }

    /// Update the progress bar
    fn update(&mut self, current: usize) {
        if let Some(pb) = &self.pb {
            pb.set_position(current as u64);
        }
    }

    /// Tell user we're verifying the flashed data
    fn verifying(&mut self) {
        if let Some(pb) = &self.pb {
            self.verifying = true;
            let last_msg = pb.message();

            pb.set_message(format!("{last_msg} Verifying..."));
        }
    }

    /// End the progress bar
    fn finish(&mut self, skipped: bool) {
        if let Some(pb) = &self.pb {
            use crossterm::style::Stylize;
            let last_msg = pb.message();

            if skipped {
                let skipped = "Skipped! (checksum matches)".cyan();
                pb.finish_with_message(format!("{last_msg} {skipped}"));
            } else if self.verifying {
                let ok = "OK!".green();
                pb.finish_with_message(format!("{last_msg} {ok}"));
            } else {
                pb.finish();
            }
        }
        self.verifying = false;
    }
}

/// Erase the entire flash memory of a target device
pub fn erase_flash(args: EraseFlashArgs, config: &Config) -> Result<()> {
    if args.connect_args.no_stub {
        return Err(Error::StubRequired.into());
    }

    let mut flasher = connect(&args.connect_args, config, true, true)?;
    info!("Erasing Flash...");

    let chip = flasher.chip();

    flasher.erase_flash()?;
    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    info!("Flash has been erased!");

    Ok(())
}

/// Erase a specified region of flash memory
pub fn erase_region(args: EraseRegionArgs, config: &Config) -> Result<()> {
    if args.connect_args.no_stub {
        return Err(Error::StubRequired.into());
    }

    if !args.address.is_multiple_of(FLASH_SECTOR_SIZE as u32)
        || !args.size.is_multiple_of(FLASH_SECTOR_SIZE as u32)
    {
        return Err(Error::InvalidEraseRegionArgument {
            address: args.address,
            size: args.size,
        }
        .into());
    }

    let mut flasher = connect(&args.connect_args, config, true, true)?;
    let chip = flasher.chip();

    info!(
        "Erasing region at 0x{:08x} ({} bytes)",
        args.address, args.size
    );

    flasher.erase_region(args.address, args.size)?;
    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    Ok(())
}

/// Write an ELF image to a target device's flash
pub fn flash_image<'a>(flasher: &mut Flasher, image_format: ImageFormat<'a>) -> Result<()> {
    flasher.load_image_to_flash(&mut EspflashProgress::default(), image_format)?;
    info!("Flashing has completed!");

    Ok(())
}

/// Finds the partitions to erase by label or [DataType], ordered by offset
pub fn partitions_to_erase(
    partition_table: Option<&PartitionTable>,
    erase_parts: Option<Vec<String>>,
    erase_data_parts: Option<Vec<DataType>>,
) -> Result<Vec<Partition>> {
    let partition_table = partition_table.ok_or(MissingPartitionTable)?;

    // Keyed by offset to deduplicate entries
    let mut parts = BTreeMap::new();

    for label in erase_parts.into_iter().flatten() {
        let part = partition_table
            .find(label.as_str())
            .ok_or_else(|| MissingPartition::from(label))?;
        parts.insert(part.offset(), part.clone());
    }

    // There might be multiple partition of the same subtype, e.g. when using
    // multiple FAT partitions
    for ty in erase_data_parts.into_iter().flatten() {
        for part in partition_table.partitions() {
            if part.ty() == esp_idf_part::Type::Data
                && part.subtype() == esp_idf_part::SubType::Data(ty)
            {
                parts.insert(part.offset(), part.clone());
            }
        }
    }

    Ok(parts.into_values().collect())
}

/// Erase the given partitions
pub fn erase_partitions(flasher: &mut Flasher, partitions: &[Partition]) -> Result<()> {
    partitions
        .iter()
        .try_for_each(|part| erase_partition(flasher, part))
}

/// Erase a single partition
fn erase_partition(flasher: &mut Flasher, part: &Partition) -> Result<()> {
    log::info!("Erasing {} ({:?})...", part.name(), part.subtype());

    let offset = part.offset();
    let size = part.size();

    Ok(flasher.erase_region(offset, size)?)
}

/// Returns an error if a file cannot be written at `path` because `path` is a
/// directory or its directory does not exist.
fn check_output_file(path: &Path) -> Result<(), Error> {
    let error = |kind, message: &str| {
        Error::FileOpenError(
            path.display().to_string(),
            std::io::Error::new(kind, message),
        )
    };

    if path.is_dir() {
        return Err(error(
            std::io::ErrorKind::IsADirectory,
            "the path is a directory",
        ));
    }
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    if !dir.is_dir() {
        return Err(error(
            std::io::ErrorKind::NotFound,
            "the directory does not exist",
        ));
    }

    Ok(())
}

/// Read flash content and write it to a file
pub fn read_flash(args: ReadFlashArgs, config: &Config) -> Result<()> {
    // Check the output path before the device is reset into its bootloader.
    check_output_file(&args.file)?;

    let mut flasher = connect(&args.connect_args, config, false, false)?;
    print_board_info(&mut flasher)?;

    if flasher.uses_stub() {
        flasher.read_flash(
            args.address,
            args.size,
            args.block_size,
            args.max_in_flight,
            args.file,
        )?;
    } else {
        if args.block_size != FLASH_SECTOR_SIZE as u32 {
            warn!(
                "`--block-size` has no effect without the flash stub, the ROM always sends 64-byte blocks"
            );
        }
        flasher.read_flash_rom(
            args.address,
            args.size,
            args.block_size,
            args.max_in_flight,
            args.file,
        )?;
    }

    let chip = flasher.chip();
    let use_stub = flasher.uses_stub();
    flasher.connection().reset_after(use_stub, chip)?;

    Ok(())
}

/// Convert and display CSV and binary partition tables
pub fn partition_table(args: PartitionTableArgs) -> Result<()> {
    if args.to_binary {
        let table = parse_partition_table(&args.partition_table)?;

        // Use either stdout or a file if provided for the output.
        let mut writer: Box<dyn Write> = if let Some(output) = args.output {
            Box::new(fs::File::create(output).into_diagnostic()?)
        } else {
            Box::new(std::io::stdout())
        };

        writer
            .write_all(&table.to_bin().into_diagnostic()?)
            .into_diagnostic()?;
    } else if args.to_csv {
        let input = fs::read(&args.partition_table).into_diagnostic()?;
        let table = PartitionTable::try_from_bytes(input).into_diagnostic()?;

        // Use either stdout or a file if provided for the output.
        let mut writer: Box<dyn Write> = if let Some(output) = args.output {
            Box::new(fs::File::create(output).into_diagnostic()?)
        } else {
            Box::new(std::io::stdout())
        };

        writer
            .write_all(table.to_csv().into_diagnostic()?.as_bytes())
            .into_diagnostic()?;
    } else {
        let input = fs::read(&args.partition_table).into_diagnostic()?;
        let table = PartitionTable::try_from(input).into_diagnostic()?;

        pretty_print(table);
    }

    Ok(())
}

/// Parse a [PartitionTable] from the provided path
pub fn parse_partition_table(path: &Path) -> Result<PartitionTable, Error> {
    let data = fs::read(path).map_err(|e| Error::FileOpenError(path.display().to_string(), e))?;

    Ok(PartitionTable::try_from(data)?)
}

/// Pretty print a partition table
fn pretty_print(table: PartitionTable) {
    let mut pretty = Table::new();

    pretty
        .load_preset(UTF8_FULL)
        .apply_modifier(modifiers::UTF8_ROUND_CORNERS)
        .set_header(vec![
            Cell::new("Name")
                .fg(Color::Green)
                .add_attribute(Attribute::Bold),
            Cell::new("Type")
                .fg(Color::Cyan)
                .add_attribute(Attribute::Bold),
            Cell::new("SubType")
                .fg(Color::Magenta)
                .add_attribute(Attribute::Bold),
            Cell::new("Offset")
                .fg(Color::Red)
                .add_attribute(Attribute::Bold),
            Cell::new("Size")
                .fg(Color::Yellow)
                .add_attribute(Attribute::Bold),
            Cell::new("Encrypted")
                .fg(Color::DarkCyan)
                .add_attribute(Attribute::Bold),
        ]);

    for p in table.partitions() {
        let flags = p
            .flags()
            .iter_names()
            .map(|(name, _)| name.to_lowercase())
            .collect::<Vec<_>>()
            .join(":");

        pretty.add_row(vec![
            Cell::new(p.name()).fg(Color::Green),
            Cell::new(p.ty().to_string()).fg(Color::Cyan),
            Cell::new(p.subtype().to_string()).fg(Color::Magenta),
            Cell::new(format!("{:#x}", p.offset())).fg(Color::Red),
            Cell::new(format!("{:#x} ({}KiB)", p.size(), p.size() / 1024)).fg(Color::Yellow),
            Cell::new(flags).fg(Color::DarkCyan),
        ]);
    }

    println!("{pretty}");
}

/// Make an image format from the given arguments
pub fn make_image_format<'a>(
    elf_data: &'a [u8],
    flash_data: &FlashData,
    image_format_kind: ImageFormatKind,
    config: &Config,
    idf_format_args: Option<IdfFormatArgs>,
    build_ctx_bootloader: Option<PathBuf>,
    build_ctx_partition_table: Option<PathBuf>,
) -> Result<ImageFormat<'a>, Error> {
    make_image_format_with_chip_revision(
        elf_data,
        flash_data,
        image_format_kind,
        config,
        idf_format_args,
        build_ctx_bootloader,
        build_ctx_partition_table,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn make_image_format_with_chip_revision<'a>(
    elf_data: &'a [u8],
    flash_data: &FlashData,
    image_format_kind: ImageFormatKind,
    config: &Config,
    idf_format_args: Option<IdfFormatArgs>,
    build_ctx_bootloader: Option<PathBuf>,
    build_ctx_partition_table: Option<PathBuf>,
    chip_revision: Option<u16>,
) -> Result<ImageFormat<'a>, Error> {
    let image_format: ImageFormat<'a> = match image_format_kind {
        ImageFormatKind::EspIdf => {
            let mut args = idf_format_args.unwrap_or_default();
            // Set bootloader path with precedence
            if args.bootloader.is_none() {
                args.bootloader = config
                    .project_config
                    .idf_format_args
                    .bootloader
                    .clone()
                    .or(build_ctx_bootloader);
            }

            // Set partition table path with precedence
            if args.partition_table.is_none() {
                args.partition_table = config
                    .project_config
                    .idf_format_args
                    .partition_table
                    .clone()
                    .or(build_ctx_partition_table);
            }
            IdfBootloaderFormat::new_with_chip_revision(
                elf_data,
                flash_data,
                args.partition_table.as_deref(),
                args.bootloader.as_deref(),
                args.partition_table_offset,
                args.target_app_partition.as_deref(),
                chip_revision,
            )?
            .into()
        }
        ImageFormatKind::DirectBoot => {
            warn_ignored_idf_config(&config.project_config, image_format_kind);
            DirectBootFormat::new(elf_data, flash_data.chip, chip_revision)?.into()
        }
    };

    Ok(image_format)
}

/// Warns about the ESP-IDF specific settings of the configuration file, which
/// other formats ignore.
///
/// Unlike the matching command line arguments (see [`check_idf_args`]), these
/// are no error, as the configuration file can be a global one.
fn warn_ignored_idf_config(config: &ProjectConfig, format: ImageFormatKind) {
    let idf = &config.idf_format_args;
    let ignored = [
        ("idf.bootloader", idf.bootloader.is_some()),
        ("idf.partition_table", idf.partition_table.is_some()),
        (
            "idf.partition_table_offset",
            idf.partition_table_offset.is_some(),
        ),
        (
            "idf.target_app_partition",
            idf.target_app_partition.is_some(),
        ),
        ("flash.mode", config.flash.mode.is_some()),
        ("flash.frequency", config.flash.freq.is_some()),
    ];

    for (key, _) in ignored.iter().filter(|&&(_, given)| given) {
        warn!(
            "Ignoring `{key}` from the configuration file, which the `{format}` format does not use"
        );
    }
}

/// Determines the image format to use.
///
/// The format given on the command line takes precedence over the one in the
/// configuration file. If neither is given, the format the ELF image was
/// built for is used, falling back to the ESP-IDF format. An explicitly given
/// format that contradicts the ELF image is an error, unless `force` is set.
pub fn resolve_image_format(
    cli_format: Option<ImageFormatKind>,
    config: &Config,
    elf_data: &[u8],
    force: bool,
) -> Result<ImageFormatKind> {
    let elf_format = Metadata::from_bytes(Some(elf_data)).image_format();

    let Some(requested) = cli_format.or(config.project_config.format) else {
        return Ok(elf_format.unwrap_or_default());
    };

    match elf_format {
        Some(elf) if elf != requested => {
            if force {
                warn!(
                    "The `{requested}` image format was requested, but the ELF image was built for `{elf}`"
                );
            } else {
                return Err(Error::ImageFormatMismatch { requested, elf }.into());
            }
        }
        _ => {}
    }

    Ok(requested)
}

/// Make flash data from the given arguments
pub fn make_flash_data(
    image_args: ImageArgs,
    flash_config_args: &FlashConfigArgs,
    config: &Config,
    chip: Chip,
    xtal_freq: XtalFrequency,
) -> FlashData {
    // Create flash settings with precedence
    let mode = flash_config_args
        .flash_mode
        .or(config.project_config.flash.mode);
    let size = flash_config_args
        .flash_size
        .or(config.project_config.flash.size)
        .or_else(|| Some(FlashSize::default()));
    let freq = flash_config_args
        .flash_freq
        .or(config.project_config.flash.freq);

    let flash_settings = FlashSettings::new(mode, size, freq);

    FlashData::new(
        flash_settings,
        image_args.min_chip_rev,
        image_args.mmu_page_size,
        chip,
        xtal_freq,
    )
}

/// Write a binary to the flash memory of a target device
pub fn write_bin(args: WriteBinArgs, config: &Config) -> Result<()> {
    // Check monitor arguments
    check_monitor_args(
        &args.monitor,
        &args.monitor_args,
        args.connect_args.non_interactive,
    )?;

    // Load the file to be flashed
    let mut f = File::open(&args.file).into_diagnostic()?;

    let size = f.metadata().into_diagnostic()?.len();
    let mut buffer = Vec::with_capacity(size.try_into().into_diagnostic()?);
    f.read_to_end(&mut buffer).into_diagnostic()?;

    // Read the ELF for the monitor before connecting, so a bad path doesn't
    // reset the device
    let monitor_elf = if args.monitor {
        read_monitor_elf(&args.monitor_args)?
    } else {
        None
    };

    let mut flasher = connect(&args.connect_args, config, args.no_verify, args.no_skip)?;
    let dev_info = print_board_info(&mut flasher)?;

    let chip = flasher.chip();
    let target_xtal_freq = chip.xtal_frequency(flasher.connection())?;

    ensure_chip_compatibility(chip, monitor_elf.as_deref())?;

    flasher.write_bin_to_flash(args.address, &buffer, &mut EspflashProgress::default())?;

    if args.monitor {
        let pid = flasher.connection().usb_pid();
        let mut monitor_args = args.monitor_args;

        preprocess_monitor_args(chip, target_xtal_freq, &mut monitor_args);
        skip_monitor_reset_after_flash(&mut flasher, &mut monitor_args);

        let elfs = load_monitor_elfs(monitor_elf.as_deref(), &monitor_args, Some(&dev_info))?;
        let elf_refs = elfs.refs();

        monitor(
            flasher.into(),
            elf_refs,
            pid,
            monitor_args,
            args.connect_args.non_interactive,
        )?;
    }

    Ok(())
}

/// Reset the target device.
pub fn reset(args: ConnectArgs, config: &Config) -> Result<()> {
    let mut args = args.clone();
    args.no_stub = true;
    let mut flasher = connect(&args, config, true, true)?;
    info!("Resetting target device");
    let chip = flasher.chip();
    chip.clear_force_download_boot(flasher.connection());
    flasher.connection().reset()?;

    Ok(())
}

/// Reset the target device into its ROM bootloader and leave it there.
pub fn hold_in_reset(args: ConnectArgs, config: &Config) -> Result<()> {
    let mut args = args.clone();
    debug!("The flash stub is not used by `hold-in-reset`, `--no-stub` has no effect");
    args.no_stub = true;
    connect(&args, config, true, true)?;
    info!("Leaving target device in the ROM bootloader");

    Ok(())
}

/// Ensures the chip is compatible with the ELF file.
pub fn ensure_chip_compatibility(chip: Chip, elf: Option<&[u8]>) -> Result<()> {
    let metadata = Metadata::from_bytes(elf);
    let Some(elf_chip) = metadata.chip_name() else {
        // No chip name in the ELF, assume compatible
        return Ok(());
    };

    match Chip::from_str(elf_chip, false) {
        Ok(elf_chip) if chip == elf_chip => Ok(()),
        _ => Err(Error::FirmwareChipMismatch {
            elf: elf_chip.to_string(),
            detected: chip,
        }
        .into()),
    }
}

/// Checks that the header of an ESP-IDF image can describe the flash size
/// from `--flash-size` or the config file, before connecting
///
/// An image loaded with `--ram` has no such header, so nothing is checked.
pub fn check_image_flash_size(
    format: ImageFormatKind,
    ram: bool,
    flash_config_args: &FlashConfigArgs,
    config: &Config,
) -> Result<()> {
    if ram {
        return Ok(());
    }

    let size = flash_config_args
        .flash_size
        .or(config.project_config.flash.size);
    if let (ImageFormatKind::EspIdf, Some(size)) = (format, size) {
        size.encode_flash_size()?;
    }

    Ok(())
}

/// Check that no ESP-IDF specific arguments are given for other formats
pub fn check_idf_args(
    format: ImageFormatKind,
    idf_format_args: &IdfFormatArgs,
    flash_config_args: &FlashConfigArgs,
    erase_parts: &Option<Vec<String>>,
    erase_data_parts: &Option<Vec<DataType>>,
) -> Result<()> {
    if format == ImageFormatKind::EspIdf {
        return Ok(());
    }

    let given = [
        ("--bootloader", idf_format_args.bootloader.is_some()),
        (
            "--partition-table",
            idf_format_args.partition_table.is_some(),
        ),
        (
            "--partition-table-offset",
            idf_format_args.partition_table_offset.is_some(),
        ),
        (
            "--target-app-partition",
            idf_format_args.target_app_partition.is_some(),
        ),
        ("--flash-mode", flash_config_args.flash_mode.is_some()),
        ("--flash-freq", flash_config_args.flash_freq.is_some()),
        ("--erase-parts", erase_parts.is_some()),
        ("--erase-data-parts", erase_data_parts.is_some()),
    ]
    .into_iter()
    .filter(|&(_, given)| given)
    .map(|(arg, _)| format!("`{arg}`"))
    .collect::<Vec<_>>();

    if !given.is_empty() {
        return Err(miette::miette!(
            "{} only supported when using the `esp-idf` format, not `{format}`.",
            match given.as_slice() {
                [arg] => format!("{arg} is"),
                args => format!("{} are", args.join(", ")),
            }
        ));
    }

    Ok(())
}

/// Checks that the file is a valid 32-bit ELF image.
pub fn check_is_elf(data: &[u8], image: &Path) -> Result<(), Error> {
    ElfFile32::<Endianness>::parse(data)
        .map(|_| ())
        .map_err(|e| Error::NotAnElf(image.to_path_buf(), e.into()))
}

mod test {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct TestParser {
        #[clap(flatten)]
        args: IdfFormatArgs,
    }

    #[derive(Parser)]
    struct MonitorConfigTestParser {
        #[clap(flatten)]
        args: MonitorConfigArgs,
    }

    #[test]
    fn test_read_monitor_elf() {
        assert_eq!(
            read_monitor_elf(
                &MonitorConfigTestParser::parse_from("write-bin".split_whitespace()).args
            )
            .unwrap(),
            None
        );

        let args = MonitorConfigTestParser::parse_from(
            "write-bin --elf tests/data/esp32c6_backtrace".split_whitespace(),
        )
        .args;
        let elf = read_monitor_elf(&args).unwrap().unwrap();
        assert_eq!(elf, fs::read("tests/data/esp32c6_backtrace").unwrap());

        let args = MonitorConfigTestParser::parse_from(
            "write-bin --elf tests/data/missing.elf".split_whitespace(),
        )
        .args;
        let error = read_monitor_elf(&args).unwrap_err();
        assert!(matches!(
            error.downcast_ref::<Error>(),
            Some(Error::FileOpenError(path, _)) if path == "tests/data/missing.elf"
        ));
    }

    #[test]
    fn test_use_flashed_elf_for_monitor() {
        let image = Path::new("app.elf");

        let mut args = MonitorConfigTestParser::parse_from("flash".split_whitespace()).args;
        use_flashed_elf_for_monitor(&mut args, image, true);
        assert_eq!(args.elf.as_deref(), Some(image));

        let mut args =
            MonitorConfigTestParser::parse_from("flash --elf other.elf".split_whitespace()).args;
        use_flashed_elf_for_monitor(&mut args, image, true);
        assert_eq!(args.elf.as_deref(), Some(image));
    }

    #[test]
    fn test_ignored_elf_warning() {
        let image = Path::new("tests/data/esp32c6_backtrace");

        // No `--elf`, or no monitor: nothing to warn about
        assert_eq!(ignored_elf_warning(None, image, true), None);
        let other = Path::new("tests/data/esp32c6");
        assert_eq!(ignored_elf_warning(Some(other), image, false), None);

        // Another ELF with a monitor
        let warning = ignored_elf_warning(Some(other), image, true).unwrap();
        assert!(warning.contains("`--elf` is ignored"));
        assert!(warning.contains("tests/data/esp32c6_backtrace"));

        // The same file, spelled differently
        let same = Path::new("./tests/data/esp32c6_backtrace");
        assert_eq!(ignored_elf_warning(Some(same), image, true), None);
    }

    #[test]
    fn test_parse_hex_partition_table_offset() {
        let command = "command --partition-table-offset 0x8000";
        let iter = command.split_whitespace();
        let parser = TestParser::parse_from(iter);
        assert_eq!(parser.args.partition_table_offset, Some(0x8000));
    }

    #[derive(Parser)]
    struct MonitorTestParser {
        #[clap(flatten)]
        args: MonitorArgs,
    }

    #[test]
    fn test_monitor_no_reset_skips_connect_reset() {
        let args =
            MonitorTestParser::parse_from("monitor --no-reset --chip esp32c6".split_whitespace())
                .args;
        let mut connect_args = args.connect_args.clone();
        apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset).unwrap();
        assert_eq!(connect_args.before, ResetBeforeOperation::NoResetNoSync);

        for before in ["default-reset", "no-reset-no-sync"] {
            let command = format!("monitor --no-reset --chip esp32c6 --before {before}");
            let args = MonitorTestParser::parse_from(command.split_whitespace()).args;
            let mut connect_args = args.connect_args.clone();
            apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset).unwrap();
            assert_eq!(connect_args.before, ResetBeforeOperation::NoResetNoSync);
        }
    }

    #[test]
    fn test_monitor_no_reset_rejects_conflicting_before() {
        for before in ["usb-reset", "no-reset"] {
            let command = format!("monitor --no-reset --chip esp32c6 --before {before}");
            let args = MonitorTestParser::parse_from(command.split_whitespace()).args;
            let mut connect_args = args.connect_args.clone();
            let err =
                apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset).unwrap_err();
            assert!(
                err.to_string().contains(&format!("`--before {before}`")),
                "{err}"
            );
            assert_eq!(connect_args.before, args.connect_args.before);
        }
    }

    #[test]
    fn test_monitor_no_reset_requires_chip() {
        let args = MonitorTestParser::parse_from("monitor --no-reset".split_whitespace()).args;
        let mut connect_args = args.connect_args.clone();
        assert!(apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset).is_err());
    }

    #[test]
    fn test_monitor_without_no_reset_keeps_before() {
        let args = MonitorTestParser::parse_from("monitor".split_whitespace()).args;
        let mut connect_args = args.connect_args.clone();
        apply_monitor_no_reset(&mut connect_args, args.monitor_args.no_reset).unwrap();
        assert_eq!(connect_args.before, ResetBeforeOperation::DefaultReset);
    }

    #[test]
    fn test_parse_u32() {
        // Hex
        assert_eq!(parse_u32("0x1"), Ok(0x1));
        assert_eq!(parse_u32("0X1234"), Ok(0x1234));
        assert_eq!(parse_u32("0xaBcD"), Ok(0xabcd));
        // Decimal
        assert_eq!(parse_u32("1234"), Ok(1234));
        assert_eq!(parse_u32("0"), Ok(0));
        // Underscores
        assert_eq!(parse_u32("12_34"), Ok(1234));
        assert_eq!(parse_u32("0X12_34"), Ok(0x1234));
        // Errors
        assert!(parse_u32("").is_err());
        assert!(parse_u32("0x").is_err());
        assert!(parse_u32("0xg").is_err());
        assert!(parse_u32("-123").is_err());
        assert!(parse_u32("12.34").is_err());
    }

    #[derive(Parser)]
    struct MonitorBaudTestParser {
        #[clap(flatten)]
        args: MonitorConfigArgs,
    }

    #[test]
    fn test_monitor_baud_rejects_zero() {
        for baud in ["0", "0x0"] {
            let args = MonitorBaudTestParser::try_parse_from(["monitor", "-r", baud]);
            assert!(args.is_err());
        }
        let args = MonitorBaudTestParser::parse_from(["monitor"]).args;
        assert_eq!(args.monitor_baud, 115_200);
    }

    #[derive(Parser)]
    struct ReadFlashTestParser {
        #[clap(flatten)]
        args: ReadFlashArgs,
    }

    #[test]
    fn test_read_flash_block_size_limit() {
        let parse = |block_size: &str| {
            ReadFlashTestParser::try_parse_from([
                "read-flash",
                "--block-size",
                block_size,
                "0",
                "0x1000",
                "out.bin",
            ])
        };
        for block_size in ["0", "0x1001", "0x2000", "65536"] {
            assert!(parse(block_size).is_err(), "{block_size} was accepted");
        }
        for (block_size, expected) in [("1", 1), ("0x800", 0x800), ("0x1000", 0x1000)] {
            assert_eq!(parse(block_size).unwrap().args.block_size, expected);
        }
        let args = ReadFlashTestParser::parse_from(["read-flash", "0", "0x1000", "out.bin"]).args;
        assert_eq!(args.block_size, 0x1000);
    }

    #[test]
    fn test_check_image_flash_size() {
        use ImageFormatKind::{DirectBoot, EspIdf};

        let args = |flash_size| FlashConfigArgs {
            flash_mode: None,
            flash_freq: None,
            flash_size,
        };
        let from_cli = args(Some(FlashSize::_256Kb));
        let no_args = args(None);
        let no_config = Config::default();
        let mut from_config = Config::default();
        from_config.project_config.flash.size = Some(FlashSize::_256Kb);

        assert!(check_image_flash_size(EspIdf, false, &no_args, &no_config).is_ok());
        assert!(check_image_flash_size(EspIdf, false, &from_cli, &no_config).is_err());
        assert!(check_image_flash_size(EspIdf, false, &no_args, &from_config).is_err());

        // `--flash-size` takes precedence over the configuration file
        let supported = args(Some(FlashSize::_4Mb));
        assert!(check_image_flash_size(EspIdf, false, &supported, &from_config).is_ok());

        // Direct boot images and `--ram` don't encode the size
        assert!(check_image_flash_size(DirectBoot, false, &from_cli, &from_config).is_ok());
        assert!(check_image_flash_size(EspIdf, true, &from_cli, &no_config).is_ok());
        assert!(check_image_flash_size(EspIdf, true, &no_args, &from_config).is_ok());
    }

    #[test]
    fn test_check_idf_args() {
        use ImageFormatKind::{DirectBoot, EspIdf};

        let idf_args = IdfFormatArgs {
            bootloader: Some("bootloader.bin".into()),
            ..Default::default()
        };
        let flash_config = FlashConfigArgs {
            flash_mode: Some(FlashMode::Dio),
            flash_freq: None,
            flash_size: Some(FlashSize::_4Mb),
        };
        let no_flash_config = FlashConfigArgs {
            flash_mode: None,
            flash_freq: None,
            flash_size: Some(FlashSize::_4Mb),
        };
        let erase_parts = Some(vec!["nvs".to_string()]);

        assert!(check_idf_args(EspIdf, &idf_args, &flash_config, &erase_parts, &None).is_ok());
        assert!(
            check_idf_args(
                DirectBoot,
                &IdfFormatArgs::default(),
                &no_flash_config,
                &None,
                &None
            )
            .is_ok()
        );

        assert!(check_idf_args(DirectBoot, &idf_args, &no_flash_config, &None, &None).is_err());
        assert!(
            check_idf_args(
                DirectBoot,
                &IdfFormatArgs::default(),
                &flash_config,
                &None,
                &None
            )
            .is_err()
        );
        assert!(
            check_idf_args(
                DirectBoot,
                &IdfFormatArgs::default(),
                &no_flash_config,
                &erase_parts,
                &None
            )
            .is_err()
        );
    }

    #[test]
    fn test_resolve_image_format() {
        use ImageFormatKind::{DirectBoot, EspIdf};

        let direct_boot = fs::read("tests/data/esp_hal_direct_boot_c6.elf").unwrap();
        let esp_hal_idf = fs::read("tests/data/esp_hal_uncached_data_p4.elf").unwrap();
        let esp_idf = fs::read("tests/data/esp_idf_firmware_c6.elf").unwrap();

        let config = Config::default();
        let mut config_direct_boot = Config::default();
        config_direct_boot.project_config.format = Some(DirectBoot);

        let resolve = |cli, config, elf, force| resolve_image_format(cli, config, elf, force).ok();

        // Detected from the ELF metadata, falling back to ESP-IDF
        assert_eq!(
            resolve(None, &config, &direct_boot, false),
            Some(DirectBoot)
        );
        assert_eq!(resolve(None, &config, &esp_hal_idf, false), Some(EspIdf));
        assert_eq!(resolve(None, &config, &esp_idf, false), Some(EspIdf));

        // Explicit formats take precedence, the CLI over the config
        assert_eq!(
            resolve(None, &config_direct_boot, &esp_idf, false),
            Some(DirectBoot)
        );
        assert_eq!(
            resolve(Some(EspIdf), &config_direct_boot, &esp_idf, false),
            Some(EspIdf)
        );

        // Explicit formats that contradict the ELF metadata need `force`
        assert_eq!(resolve(Some(EspIdf), &config, &direct_boot, false), None);
        assert_eq!(
            resolve(None, &config_direct_boot, &esp_hal_idf, false),
            None
        );
        assert_eq!(
            resolve(Some(EspIdf), &config, &direct_boot, true),
            Some(EspIdf)
        );
    }

    #[test]
    fn test_check_is_elf() {
        let elf = Path::new("tests/data/esp_hal_direct_boot_s3.elf");
        let data = fs::read(elf).unwrap();

        // Valid ELF
        assert!(check_is_elf(&data, elf).is_ok());

        // Valid header, but the rest is truncated
        assert!(matches!(
            check_is_elf(&data[..100], elf),
            Err(Error::NotAnElf(_, _))
        ));

        // 64-bit ELF
        let elf64 = Path::new("tests/data/x86_64_linux.elf");
        assert!(matches!(
            check_is_elf(&fs::read(elf64).unwrap(), elf64),
            Err(Error::NotAnElf(_, _))
        ));

        // Not an ELF
        let img = Path::new("tests/data/esp_hal_direct_boot_s3.img");
        assert!(matches!(
            check_is_elf(&fs::read(img).unwrap(), img),
            Err(Error::NotAnElf(_, _))
        ));
    }

    #[test]
    fn test_errors_keep_code_and_help() {
        #[derive(Parser)]
        struct EraseRegionParser {
            #[clap(flatten)]
            args: EraseRegionArgs,
        }

        // Both errors are returned before connecting to a device
        let erase_region_error = |command: &str| {
            let args = EraseRegionParser::parse_from(command.split_whitespace()).args;
            erase_region(args, &Config::default()).unwrap_err()
        };
        let direct_boot = fs::read("tests/data/esp_hal_direct_boot_c6.elf").unwrap();

        for (error, code) in [
            (
                erase_region_error("erase-region 0x1001 0x1000"),
                "espflash::erase_region::invalid_argument",
            ),
            (
                erase_region_error("erase-region --no-stub 0x1000 0x1000"),
                "espflash::stub_required",
            ),
            (
                resolve_image_format(
                    Some(ImageFormatKind::EspIdf),
                    &Config::default(),
                    &direct_boot,
                    false,
                )
                .unwrap_err(),
                "espflash::image_format_mismatch",
            ),
        ] {
            assert_eq!(error.code().map(|c| c.to_string()).as_deref(), Some(code));
            assert!(error.help().is_some(), "{code} has no help");
        }
    }

    #[test]
    fn check_output_file_rejects_missing_directories_and_directories() {
        let dir = std::env::temp_dir();

        assert!(check_output_file(&dir.join("espflash-no-such-dir").join("out.bin")).is_err());
        assert!(check_output_file(&dir).is_err());
        assert!(check_output_file(&dir.join("out.bin")).is_ok());
        assert!(check_output_file(Path::new("out.bin")).is_ok());
    }

    #[test]
    fn parse_chip_rev_rejects_revisions_it_cannot_encode() {
        for (chip_rev, expected) in [("0.0", 0), ("3.1", 301), ("1.99", 199), ("655.35", 65535)] {
            assert_eq!(parse_chip_rev(chip_rev).unwrap(), expected, "{chip_rev}");
        }

        for chip_rev in ["1.100", "655.36", "656.0", "700.0", "1", "1.", "1.2.3"] {
            assert!(parse_chip_rev(chip_rev).is_err(), "{chip_rev}");
        }
    }
}
