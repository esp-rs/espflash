//! Write a binary application to a target device
//!
//! The [Flasher] struct abstracts over various operations for writing a binary
//! application to a target device. It additionally provides some operations to
//! read information from the target device.

use std::str::FromStr;
#[cfg(feature = "serialport")]
use std::{borrow::Cow, path::PathBuf, thread::sleep, time::Duration};

#[cfg(feature = "serialport")]
use log::{debug, info, warn};
#[cfg(feature = "serialport")]
use md5::{Digest, Md5};
#[cfg(feature = "serialport")]
use object::{Endianness, read::elf::ElfFile32 as ElfFile};
use serde::{Deserialize, Serialize};
use strum::{Display, EnumIter, IntoEnumIterator, VariantNames};

#[cfg(feature = "serialport")]
use crate::connection::Port;
// Re-export SecurityInfo from connection module for backward compatibility
// TODO: Remove in the next major release
#[cfg(feature = "serialport")]
pub use crate::connection::SecurityInfo;
#[cfg(feature = "serialport")]
use crate::target::{DefaultProgressCallback, ProgressCallbacks, WDT_WKEY};
use crate::{
    Error,
    target::{Chip, XtalFrequency},
};
#[cfg(feature = "serialport")]
use crate::{
    command::{Command, CommandType},
    connection::{Connection, reset::ResetBeforeOperation},
    error::{ConnectionError, ResultExt as _, UnsupportedCommand},
    flasher::stubs::{
        CHIP_DETECT_MAGIC_REG_ADDR,
        DEFAULT_TIMEOUT,
        EXPECTED_STUB_HANDSHAKE,
        FlashStub,
    },
    image_format::{ImageFormat, Segment, ram_segments, rom_segments},
};

#[cfg(feature = "serialport")]
pub(crate) mod stubs;

/// List of SPI parameters to try while detecting flash size
#[cfg(feature = "serialport")]
pub(crate) const TRY_SPI_PARAMS: [SpiAttachParams; 2] =
    [SpiAttachParams::default(), SpiAttachParams::esp32_pico_d4()];

#[cfg(feature = "serialport")]
pub(crate) const FLASH_SECTOR_SIZE: usize = 0x1000;
pub(crate) const FLASH_WRITE_SIZE: usize = 0x400;
pub(crate) const STUB_FLASH_WRITE_SIZE: usize = 0x4000;
/// Highest baud rate the ROM loaders receive reliably. Through a CP2102N, the
/// ESP32-C2 ROM drops data at 1,152,000 baud and the ESP32-C61 ROM at
/// 1,500,000 baud.
#[cfg(feature = "serialport")]
const MAX_ROM_BAUD: u32 = 921_600;

/// Supported flash frequencies
///
/// Note that not all frequencies are supported by each target device.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(
    Debug, Default, Clone, Copy, Hash, PartialEq, Eq, Display, VariantNames, Serialize, Deserialize,
)]
#[non_exhaustive]
#[repr(u8)]
pub enum FlashFrequency {
    /// 12 MHz
    #[serde(rename = "12MHz")]
    _12Mhz,
    /// 15 MHz
    #[serde(rename = "15MHz")]
    _15Mhz,
    /// 16 MHz
    #[serde(rename = "16MHz")]
    _16Mhz,
    /// 20 MHz
    #[serde(rename = "20MHz")]
    _20Mhz,
    /// 24 MHz
    #[serde(rename = "24MHz")]
    _24Mhz,
    /// 26 MHz
    #[serde(rename = "26MHz")]
    _26Mhz,
    /// 30 MHz
    #[serde(rename = "30MHz")]
    _30Mhz,
    /// 40 MHz
    #[serde(rename = "40MHz")]
    #[default]
    _40Mhz,
    /// 48 MHz
    #[serde(rename = "48MHz")]
    _48Mhz,
    /// 60 MHz
    #[serde(rename = "60MHz")]
    _60Mhz,
    /// 80 MHz
    #[serde(rename = "80MHz")]
    _80Mhz,
}

impl FlashFrequency {
    /// Encodes flash frequency into the format used by the bootloader.
    pub fn encode_flash_frequency(self: FlashFrequency, chip: Chip) -> Result<u8, Error> {
        let encodings = chip.flash_frequency_encodings();
        if let Some(&f) = encodings.get(&self) {
            Ok(f)
        } else {
            Err(Error::UnsupportedFlashFrequency {
                chip,
                frequency: self,
            })
        }
    }
}

/// Supported flash modes
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, Hash, VariantNames, Serialize, Deserialize,
)]
#[non_exhaustive]
#[strum(serialize_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum FlashMode {
    /// Quad I/O (4 pins used for address & data)
    Qio,
    /// Quad Output (4 pins used for data)
    Qout,
    /// Dual I/O (2 pins used for address & data)
    #[default]
    Dio,
    /// Dual Output (2 pins used for data)
    Dout,
}

/// Supported flash sizes
///
/// Note that not all sizes are supported by each target device.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Display,
    VariantNames,
    EnumIter,
    Deserialize,
    Serialize,
)]
#[non_exhaustive]
#[repr(u8)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
#[doc(alias("esp_image_flash_size_t"))]
pub enum FlashSize {
    /// 256 KB
    #[serde(rename = "256KB")]
    _256Kb,
    /// 512 KB
    #[serde(rename = "512KB")]
    _512Kb,
    /// 1 MB
    #[serde(rename = "1MB")]
    _1Mb,
    /// 2 MB
    #[serde(rename = "2MB")]
    _2Mb,
    /// 4 MB
    #[default]
    #[serde(rename = "4MB")]
    _4Mb,
    /// 8 MB
    #[serde(rename = "8MB")]
    _8Mb,
    /// 16 MB
    #[serde(rename = "16MB")]
    _16Mb,
    /// 32 MB
    #[serde(rename = "32MB")]
    _32Mb,
    /// 64 MB
    #[serde(rename = "64MB")]
    _64Mb,
    /// 128 MB
    #[serde(rename = "128MB")]
    _128Mb,
    /// 256 MB
    #[serde(rename = "256MB")]
    _256Mb,
}

impl FlashSize {
    /// Encodes flash size into the format used by the bootloader.
    ///
    /// ## Values:
    ///
    /// * <https://docs.espressif.com/projects/esptool/en/latest/esp32s3/advanced-topics/firmware-image-format.html#file-header>
    pub const fn encode_flash_size(self: FlashSize) -> Result<u8, Error> {
        use FlashSize::*;

        let encoded = match self {
            _1Mb => 0,
            _2Mb => 1,
            _4Mb => 2,
            _8Mb => 3,
            _16Mb => 4,
            _32Mb => 5,
            _64Mb => 6,
            _128Mb => 7,
            _256Mb => 8,
            _ => return Err(Error::UnsupportedImageFlashSize(self)),
        };

        Ok(encoded)
    }

    /// Create a [FlashSize] from an [u8]
    ///
    /// [source](https://github.com/espressif/esptool/blob/f4d2510/esptool/cmds.py#L42)
    pub const fn from_detected(value: u8) -> Result<FlashSize, Error> {
        match value {
            0x12 | 0x32 => Ok(FlashSize::_256Kb),
            0x13 | 0x33 => Ok(FlashSize::_512Kb),
            0x14 | 0x34 => Ok(FlashSize::_1Mb),
            0x15 | 0x35 => Ok(FlashSize::_2Mb),
            0x16 | 0x36 => Ok(FlashSize::_4Mb),
            0x17 | 0x37 => Ok(FlashSize::_8Mb),
            0x18 | 0x38 => Ok(FlashSize::_16Mb),
            0x19 | 0x39 => Ok(FlashSize::_32Mb),
            0x20 | 0x1A | 0x3A => Ok(FlashSize::_64Mb),
            0x21 | 0x1B => Ok(FlashSize::_128Mb),
            0x22 | 0x1C => Ok(FlashSize::_256Mb),
            _ => Err(Error::UnsupportedFlash(value)),
        }
    }

    /// Returns the flash size in bytes
    pub const fn size(self) -> u32 {
        match self {
            FlashSize::_256Kb => 0x0040000,
            FlashSize::_512Kb => 0x0080000,
            FlashSize::_1Mb => 0x0100000,
            FlashSize::_2Mb => 0x0200000,
            FlashSize::_4Mb => 0x0400000,
            FlashSize::_8Mb => 0x0800000,
            FlashSize::_16Mb => 0x1000000,
            FlashSize::_32Mb => 0x2000000,
            FlashSize::_64Mb => 0x4000000,
            FlashSize::_128Mb => 0x8000000,
            FlashSize::_256Mb => 0x10000000,
        }
    }
}

impl FromStr for FlashSize {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        FlashSize::VARIANTS
            .iter()
            .copied()
            .zip(FlashSize::iter())
            .find(|(name, _)| *name == s.to_uppercase())
            .map(|(_, variant)| variant)
            .ok_or_else(|| Error::InvalidFlashSize(s.to_string()))
    }
}

/// Flash settings to use when flashing a device.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FlashSettings {
    /// Flash mode.
    pub mode: Option<FlashMode>,
    /// Flash size.
    pub size: Option<FlashSize>,
    /// Flash frequency.
    #[serde(rename = "frequency")]
    pub freq: Option<FlashFrequency>,
}

impl FlashSettings {
    /// Returns the default [FlashSettings] with all fields set to `None`.
    pub const fn default() -> Self {
        FlashSettings {
            mode: None,
            size: None,
            freq: None,
        }
    }

    /// Creates a new [FlashSettings] with the specified mode, size, and
    /// frequency.
    pub fn new(
        mode: Option<FlashMode>,
        size: Option<FlashSize>,
        freq: Option<FlashFrequency>,
    ) -> Self {
        FlashSettings { mode, size, freq }
    }
}

/// Flash data and configuration
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[non_exhaustive]
pub struct FlashData {
    /// Flash settings.
    pub flash_settings: FlashSettings,
    /// Minimum chip revision.
    pub min_chip_rev: u16,
    /// MMU page size.
    pub mmu_page_size: Option<u32>,
    /// Target chip.
    pub chip: Chip,
    /// Crystal frequency.
    pub xtal_freq: XtalFrequency,
}

impl FlashData {
    /// Creates a new [`FlashData`] object.
    pub fn new(
        flash_settings: FlashSettings,
        min_chip_rev: u16,
        mmu_page_size: Option<u32>,
        chip: Chip,
        xtal_freq: XtalFrequency,
    ) -> Self {
        FlashData {
            flash_settings,
            min_chip_rev,
            mmu_page_size,
            chip,
            xtal_freq,
        }
    }
}

/// Parameters of the attached SPI flash chip (sizes, etc).
///
/// See: <https://github.com/espressif/esptool/blob/da31d9d/esptool.py#L655>
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[repr(C)]
pub struct SpiSetParams {
    /// Flash chip ID
    fl_id: u32,
    /// Total size in bytes
    total_size: u32,
    /// Block size
    block_size: u32,
    /// Sector size
    sector_size: u32,
    /// Page size
    page_size: u32,
    /// Status mask
    status_mask: u32,
}

impl SpiSetParams {
    /// Create a new [SpiSetParams] with the specified size.
    pub const fn default(size: u32) -> Self {
        SpiSetParams {
            fl_id: 0,
            total_size: size,
            block_size: 64 * 1024,
            sector_size: 4 * 1024,
            page_size: 256,
            status_mask: 0xFFFF,
        }
    }

    /// Encode the parameters into a byte array
    pub fn encode(&self) -> Vec<u8> {
        let mut encoded: Vec<u8> = Vec::new();
        encoded.extend_from_slice(&self.fl_id.to_le_bytes());
        encoded.extend_from_slice(&self.total_size.to_le_bytes());
        encoded.extend_from_slice(&self.block_size.to_le_bytes());
        encoded.extend_from_slice(&self.sector_size.to_le_bytes());
        encoded.extend_from_slice(&self.page_size.to_le_bytes());
        encoded.extend_from_slice(&self.status_mask.to_le_bytes());
        encoded
    }
}

/// Parameters for attaching to a target devices SPI flash
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[repr(C)]
pub struct SpiAttachParams {
    clk: u8,
    q: u8,
    d: u8,
    hd: u8,
    cs: u8,
}

impl SpiAttachParams {
    /// Create a new [SpiAttachParams] with default values.
    pub const fn default() -> Self {
        SpiAttachParams {
            clk: 0,
            q: 0,
            d: 0,
            hd: 0,
            cs: 0,
        }
    }

    /// Default SPI parameters for ESP32-PICO-D4.
    pub const fn esp32_pico_d4() -> Self {
        SpiAttachParams {
            clk: 6,
            q: 17,
            d: 8,
            hd: 11,
            cs: 16,
        }
    }

    /// Encode the parameters into a byte array
    pub fn encode(self, stub: bool) -> Vec<u8> {
        let packed = ((self.hd as u32) << 24)
            | ((self.cs as u32) << 18)
            | ((self.d as u32) << 12)
            | ((self.q as u32) << 6)
            | (self.clk as u32);

        let mut encoded: Vec<u8> = packed.to_le_bytes().to_vec();

        if !stub {
            encoded.append(&mut vec![0u8; 4]);
        }

        encoded
    }
}

/// Information about the connected device
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct DeviceInfo {
    /// The chip being used
    pub chip: Chip,
    /// The revision of the chip
    pub revision: Option<(u32, u32)>,
    /// The crystal frequency of the chip
    pub crystal_frequency: XtalFrequency,
    /// The total available flash size
    pub flash_size: FlashSize,
    /// Device features, empty in Secure Download Mode
    pub features: Vec<String>,
    /// MAC address
    pub mac_address: Option<String>,
}

impl DeviceInfo {
    #[doc(hidden)]
    pub fn rom(&self) -> Option<Vec<u8>> {
        match self.chip {
            Chip::Esp32 => {
                if let Some((major, minor)) = self.revision {
                    let revision = major * 100 + minor;

                    if revision >= 300 {
                        Some(include_bytes!("../../resources/roms/esp32_rev300_rom.elf").into())
                    } else {
                        Some(include_bytes!("../../resources/roms/esp32_rev0_rom.elf").into())
                    }
                } else {
                    None
                }
            }
            Chip::Esp32c2 => {
                Some(include_bytes!("../../resources/roms/esp32c2_rev100_rom.elf").into())
            }
            Chip::Esp32c3 => {
                if let Some((major, minor)) = self.revision {
                    let revision = major * 100 + minor;

                    if revision >= 300 {
                        Some(include_bytes!("../../resources/roms/esp32c3_rev300_rom.elf").into())
                    } else if revision >= 101 {
                        Some(include_bytes!("../../resources/roms/esp32c3_rev101_rom.elf").into())
                    } else {
                        Some(include_bytes!("../../resources/roms/esp32c3_rev0_rom.elf").into())
                    }
                } else {
                    None
                }
            }
            Chip::Esp32c5 => {
                Some(include_bytes!("../../resources/roms/esp32c5_rev100_rom.elf").into())
            }
            Chip::Esp32c61 => {
                Some(include_bytes!("../../resources/roms/esp32c61_rev100_rom.elf").into())
            }
            Chip::Esp32c6 => {
                Some(include_bytes!("../../resources/roms/esp32c6_rev0_rom.elf").into())
            }
            Chip::Esp32h2 => {
                Some(include_bytes!("../../resources/roms/esp32h2_rev0_rom.elf").into())
            }
            Chip::Esp32h21 | Chip::Esp32h4 => None,
            Chip::Esp32p4 => {
                if let Some((major, minor)) = self.revision {
                    let revision = major * 100 + minor;

                    if revision >= 300 {
                        Some(include_bytes!("../../resources/roms/esp32p4_rev300_rom.elf").into())
                    } else {
                        Some(include_bytes!("../../resources/roms/esp32p4_rev0_rom.elf").into())
                    }
                } else {
                    None
                }
            }
            Chip::Esp32s2 => {
                Some(include_bytes!("../../resources/roms/esp32s2_rev0_rom.elf").into())
            }
            Chip::Esp32s3 => {
                Some(include_bytes!("../../resources/roms/esp32s3_rev0_rom.elf").into())
            }
            Chip::Esp32s31 => {
                Some(include_bytes!("../../resources/roms/esp32s31_rev0_rom.elf").into())
            }
        }
    }
}

/// Connect to and flash a target device
#[cfg(feature = "serialport")]
#[derive(Debug)]
pub struct Flasher {
    /// Connection for flash operations
    connection: Connection,
    /// Chip ID
    chip: Chip,
    /// Chip revision (major, minor), if known
    chip_revision: Option<(u32, u32)>,
    /// Flash size, loaded from SPI flash or set by the user, if known
    flash_size: Option<FlashSize>,
    /// Configuration for SPI attached flash (0 to use fused values)
    spi_params: SpiAttachParams,
    /// Indicate RAM stub loader is in use
    use_stub: bool,
    /// Indicate verifying flash contents after flashing
    verify: bool,
    /// Indicate skipping of already flashed regions
    skip: bool,
}

#[cfg(feature = "serialport")]
impl Flasher {
    /// The serial port's baud rate should be 115_200 to connect. After
    /// connecting, Flasher will change the baud rate to the `baud`
    /// parameter.
    pub fn connect(
        connection: Connection,
        use_stub: bool,
        verify: bool,
        skip: bool,
        chip: Option<Chip>,
        baud: Option<u32>,
    ) -> Result<Self, Error> {
        Self::try_connect(connection, use_stub, verify, skip, chip, baud).map_err(|e| e.0)
    }

    /// Attempt to connect to the boot rom. If an error is encountered,
    /// return the error along with the [Connection] that was passed in.
    pub fn try_connect(
        mut connection: Connection,
        use_stub: bool,
        verify: bool,
        skip: bool,
        chip: Option<Chip>,
        baud: Option<u32>,
    ) -> Result<Self, Box<(Error, Connection)>> {
        // The connection should already be established with the device using
        // the default baud rate of 115,200 and timeout of 3 seconds.
        if let Err(e) = connection.begin() {
            return Err(Box::new((e, connection)));
        }
        if let Err(e) = connection.set_timeout(DEFAULT_TIMEOUT) {
            return Err(Box::new((e, connection)));
        }

        // Like esptool, use a stub that is still running, which only answers
        // the stub protocol, rather than loading it again.
        let stub_running = connection.stub_running;
        if stub_running && use_stub {
            info!("The flash stub is already running, no upload is necessary");
        } else if stub_running {
            warn!("The flash stub is already running, using it instead of the ROM loader");
        }
        let use_stub = use_stub || stub_running;

        // The stub does not run in Secure Download Mode
        if !stub_running && let Err(e) = detect_sdm(&mut connection) {
            return Err(Box::new((e, connection)));
        }

        let detected_chip = if connection.before_operation() != ResetBeforeOperation::NoResetNoSync
        {
            // Detect which chip we are connected to.
            let detected_chip = match connection.detect_chip(use_stub) {
                Ok(detected_chip) => detected_chip,
                Err(e) => return Err(Box::new((e, connection))),
            };
            if let Some(chip) = chip
                && chip != detected_chip
            {
                return Err(Box::new((
                    Error::ChipMismatch(chip.to_string(), detected_chip.to_string()),
                    connection,
                )));
            }
            detected_chip
        } else if connection.before_operation() == ResetBeforeOperation::NoResetNoSync
            && chip.is_some()
        {
            chip.unwrap()
        } else {
            return Err(Box::new((Error::ChipNotProvided, connection)));
        };

        let chip_revision = if !connection.secure_download_mode {
            match detected_chip.revision(&mut connection) {
                Ok((major, minor)) => {
                    debug!("Detected chip revision: v{major}.{minor}");
                    Some((major, minor))
                }
                Err(e) => {
                    debug!("Failed to read chip revision after reset: {e:?}");
                    None
                }
            }
        } else {
            None
        };

        let mut flasher = Flasher {
            connection,
            chip: detected_chip,
            chip_revision,
            flash_size: None,
            spi_params: SpiAttachParams::default(),
            // Unless the stub is already running, `load_stub` sets this once
            // the stub runs
            use_stub: stub_running,
            verify,
            skip,
        };

        if flasher.connection.before_operation() == ResetBeforeOperation::NoResetNoSync {
            // The loader of a previous connection is still running.
            flasher.use_stub = use_stub;
            return Ok(flasher);
        }

        let baud = baud.filter(|&baud| baud > 115_200);

        // Baud rate the loader on the device currently uses
        let mut loader_baud = match flasher.connection.baud() {
            Ok(loader_baud) => loader_baud,
            Err(e) => return Err(Box::new((e, flasher.into_connection()))),
        };

        if !flasher.connection.secure_download_mode {
            if let Err(e) = flasher.power_on_flash() {
                return Err(Box::new((e, flasher.into_connection())));
            }
            // The running stub has already disabled the watchdogs
            if !stub_running && let Err(e) = flasher.disable_watchdog() {
                return Err(Box::new((e, flasher.into_connection())));
            }

            // Load flash stub if enabled.
            if use_stub && !stub_running {
                info!("Using flash stub");
                // Uploading the stub at 115,200 baud takes about half a second
                // over UART, so switch the ROM loader to the requested rate
                // first, as far as it receives reliably. Some ROM loaders
                // change back to the previous rate when they start the stub.
                let mut greeting_baud = None;
                if let Some(baud) = baud
                    && let Some(keeps_baud) = flasher.chip.rom_keeps_baud_for_stub()
                {
                    let rom_baud = baud.min(MAX_ROM_BAUD);
                    if let Err(e) = flasher.change_baud(rom_baud) {
                        return Err(Box::new((e, flasher.into_connection())));
                    }
                    if keeps_baud {
                        loader_baud = rom_baud;
                    } else {
                        greeting_baud = Some(loader_baud);
                    }
                }
                if let Err(e) = flasher.load_stub(greeting_baud) {
                    return Err(Box::new((e, flasher.into_connection())));
                }
            }
            // Flash size autodetection doesn't work in Secure Download Mode.
            if let Err(e) = flasher.spi_autodetect() {
                return Err(Box::new((e, flasher.into_connection())));
            }
        } else if use_stub {
            warn!("Stub is not supported in Secure Download Mode, setting --no-stub");
        }

        // Now that we have established a connection and detected the chip and
        // flash size, we can set the baud rate of the connection to the
        // configured value.
        if let Some(baud) = baud
            && baud != loader_baud
            && let Err(e) = flasher.change_baud(baud)
        {
            return Err(Box::new((e, flasher.into_connection())));
        }

        Ok(flasher)
    }

    /// Set the flash size.
    ///
    /// A size larger than the detected one is ignored with a warning, so that
    /// flash accesses can't wrap around to the start of the real flash.
    pub fn set_flash_size(&mut self, flash_size: FlashSize) {
        match self.flash_size {
            Some(detected) if flash_size.size() > detected.size() => warn!(
                "Flash size {flash_size} is larger than the detected flash size of {detected}, using {detected}"
            ),
            _ => self.flash_size = Some(flash_size),
        }
    }

    fn chip_revision(&mut self) -> Result<Option<(u32, u32)>, Error> {
        if self.chip_revision.is_none() && !self.connection.secure_download_mode {
            let chip = self.chip;
            self.chip_revision = Some(chip.revision(self.connection())?);
        }

        Ok(self.chip_revision)
    }

    /// Disables the RTC watchdog and makes the super watchdog feed itself,
    /// when connected over USB-Serial-JTAG.
    ///
    /// Resetting into the bootloader over USB-Serial-JTAG resets neither of
    /// them, so one that the application or the bootloader armed could reset
    /// the chip during a long operation. Like esptool, [`Flasher::connect`]
    /// already does this; the flasher stub also does it when it starts.
    pub fn disable_watchdog(&mut self) -> Result<(), Error> {
        let Some(wdt) = self.chip.usb_serial_jtag_watchdogs() else {
            return Ok(());
        };
        // WRITE_REG is not allowed in Secure Download Mode
        if !self.connection.is_using_usb_serial_jtag() || self.connection.secure_download_mode {
            return Ok(());
        }

        debug!("Disabling the RTC watchdog and auto-feeding the super watchdog");
        let connection = &mut self.connection;
        connection.write_reg(wdt.rtc_wdt_wprotect, WDT_WKEY, None)?;
        connection.write_reg(wdt.rtc_wdt_config0, 0, None)?;
        connection.write_reg(wdt.rtc_wdt_wprotect, 0, None)?;
        connection.write_reg(wdt.swd_wprotect, wdt.swd_wkey, None)?;
        connection.update_reg(wdt.swd_config, wdt.swd_auto_feed_en, 1)?;
        connection.write_reg(wdt.swd_wprotect, 0, None)?;

        Ok(())
    }

    fn power_on_flash(&mut self) -> Result<(), Error> {
        if self.chip != Chip::Esp32p4 || self.connection.secure_download_mode {
            return Ok(());
        }

        // Flash power-on related registers and bits needed for ESP32-P4
        // ECO6/ECO7.
        const EFUSE_RD_REPEAT_DATA1_REG: u32 = 0x5012_D034;
        const EFUSE_DOWNLOAD_MODE_XPD_ON_MASK: u32 = 1 << 16;
        const LP_SYSTEM_REG_ANA_XPD_PAD_GROUP_REG: u32 = 0x5011_010C;
        const PMU_EXT_LDO_P0_0P1A_REG: u32 = 0x5011_51B8;
        const PMU_EXT_LDO_P0_0P1A_ANA_REG: u32 = 0x5011_51BC;
        const PMU_DATE_REG: u32 = 0x5011_53FC;
        const PMU_ANA_0P1A_EN_CUR_LIM_0: u32 = 1 << 27;
        const PMU_0P1A_FORCE_TIEH_SEL_0: u32 = 1 << 7;
        const PMU_0P1A_TARGET0_0: u32 = 0xFF << 23;

        let Some((major, minor)) = self.chip_revision()? else {
            debug!("Skipping ESP32-P4 flash power-on: chip revision is unknown");
            return Ok(());
        };

        let revision = major * 100 + minor;
        // Flash defaults off on ECO6/ECO7 after the 1.8 V -> 3.3 V default
        // change. Other silicon revisions do not need this sequence.
        if !matches!(revision, 301 | 302) {
            return Ok(());
        }

        // On ECO7, skip the power-up sequence when DOWNLOAD_MODE_XPD_ON is
        // programmed: ROM already asserts flash XPD in download mode. Clear the
        // PMU date register to release the force-on state left by the ROM path.
        if revision == 302
            && (self.connection.read_reg(EFUSE_RD_REPEAT_DATA1_REG)?
                & EFUSE_DOWNLOAD_MODE_XPD_ON_MASK)
                != 0
        {
            debug!("Clearing ESP32-P4 ECO7 flash force-on state");
            self.connection.write_reg(PMU_DATE_REG, 0, None)?;
            return Ok(());
        }

        debug!("Powering on ESP32-P4 flash");

        // Power up pad group.
        self.connection
            .write_reg(LP_SYSTEM_REG_ANA_XPD_PAD_GROUP_REG, 1, None)?;
        sleep(Duration::from_millis(10));

        // Flash power-up sequence.
        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_ANA_REG)?;
        self.connection.write_reg(
            PMU_EXT_LDO_P0_0P1A_ANA_REG,
            value | PMU_ANA_0P1A_EN_CUR_LIM_0,
            None,
        )?;

        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_REG)?;
        self.connection.write_reg(
            PMU_EXT_LDO_P0_0P1A_REG,
            value | PMU_0P1A_FORCE_TIEH_SEL_0,
            None,
        )?;

        let value = self.connection.read_reg(PMU_DATE_REG)?;
        self.connection.write_reg(PMU_DATE_REG, value | 3, None)?;
        sleep(Duration::from_micros(50));

        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_ANA_REG)?;
        self.connection.write_reg(
            PMU_EXT_LDO_P0_0P1A_ANA_REG,
            value & !PMU_ANA_0P1A_EN_CUR_LIM_0,
            None,
        )?;

        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_REG)?;
        self.connection
            .write_reg(PMU_EXT_LDO_P0_0P1A_REG, value & !PMU_0P1A_TARGET0_0, None)?;

        // Update eFuse voltage to PMU.
        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_REG)?;
        self.connection
            .write_reg(PMU_EXT_LDO_P0_0P1A_REG, value | 0x80, None)?;

        let value = self.connection.read_reg(PMU_EXT_LDO_P0_0P1A_REG)?;
        self.connection.write_reg(
            PMU_EXT_LDO_P0_0P1A_REG,
            value & !PMU_0P1A_FORCE_TIEH_SEL_0,
            None,
        )?;

        sleep(Duration::from_micros(1_800));

        Ok(())
    }

    /// Returns the flash stub for the connected chip and revision.
    fn stub(&mut self) -> FlashStub {
        // Get chip revision for ESP32-P4 (needed to select correct stub)
        let revision = if matches!(self.chip, Chip::Esp32p4) {
            match self.chip_revision() {
                Ok(Some((major, minor))) => {
                    // Calculate revision as major * 100 + minor (matching
                    // esptool format)
                    let rev = major * 100 + minor;
                    debug!("ESP32-P4 revision: v{major}.{minor} (calculated: {rev})");
                    Some(rev)
                }
                Ok(None) => None,
                Err(e) => {
                    debug!("Failed to get ESP32-P4 revision: {e:?}, using default stub");
                    None
                }
            }
        } else {
            None
        };

        FlashStub::get_with_rev(self.chip, revision)
    }

    /// Uploads and starts the flash stub.
    ///
    /// With `greeting_baud`, switches the port to that baud rate for the
    /// stub's greeting, because the ROM loader changes back to it when it
    /// starts the stub.
    fn load_stub(&mut self, greeting_baud: Option<u32>) -> Result<(), Error> {
        debug!("Loading flash stub for chip: {:?}", self.chip);

        let stub = self.stub();

        let mut ram_target = self
            .chip
            .ram_target(Some(stub.entry()), self.chip.max_ram_block_size());
        ram_target.begin(&mut self.connection).flashing()?;

        let (text_addr, text) = stub.text();
        debug!("Write {} byte stub text", text.len());

        ram_target
            .write_segment(
                &mut self.connection,
                Segment {
                    addr: text_addr,
                    data: Cow::Borrowed(&text),
                },
                &mut DefaultProgressCallback,
            )
            .flashing()?;

        let (data_addr, data) = stub.data();
        debug!("Write {} byte stub data", data.len());

        ram_target
            .write_segment(
                &mut self.connection,
                Segment {
                    addr: data_addr,
                    data: Cow::Borrowed(&data),
                },
                &mut DefaultProgressCallback,
            )
            .flashing()?;

        debug!("Finish stub write");
        ram_target.finish(&mut self.connection, true).flashing()?;

        debug!("Stub written!");

        if let Some(baud) = greeting_baud {
            self.connection.set_baud(baud)?;
        }

        match self.connection.read(EXPECTED_STUB_HANDSHAKE.len())? {
            Some(resp) if resp == EXPECTED_STUB_HANDSHAKE.as_bytes() => Ok(()),
            resp => {
                debug!("Unexpected stub handshake response: {resp:02x?}");
                Err(Error::Connection(Box::new(
                    ConnectionError::InvalidStubHandshake,
                )))
            }
        }?;
        self.use_stub = true;

        // Re-detect chip to check stub is up
        let chip = self.connection.detect_chip(self.use_stub)?;
        debug!("Re-detected chip: {chip:?}");

        Ok(())
    }

    fn spi_autodetect(&mut self) -> Result<(), Error> {
        // Loop over all available SPI parameters until we find one that
        // successfully reads the flash size.
        for spi_params in TRY_SPI_PARAMS.iter().copied() {
            debug!("Attempting flash enable with: {spi_params:?}");

            // Send `SpiAttach` to enable flash, in some instances this command
            // may fail while the flash connection succeeds
            if let Err(_e) = self.enable_flash(spi_params) {
                debug!("Flash enable failed");
            }

            if let Some(flash_id) = self.read_flash_id()? {
                debug!("Flash detect OK!");

                // Flash detection was successful, so save the flash size and
                // SPI parameters and return. An unrecognized size stays
                // unknown, so that range checks don't reject a larger flash.
                self.flash_size = flash_size_from_id(flash_id);
                self.spi_params = spi_params;

                let spi_set_params =
                    SpiSetParams::default(self.flash_size.unwrap_or_default().size());
                self.connection.with_timeout(
                    CommandType::SpiSetParams.timeout(),
                    |connection| {
                        connection.command(Command::SpiSetParams {
                            spi_params: spi_set_params,
                        })
                    },
                )?;

                return Ok(());
            }

            debug!("Flash detect failed");
        }

        debug!("SPI flash autodetection failed");

        // None of the SPI parameters were successful.
        Err(Error::FlashConnect)
    }

    /// Detect the flash size of the connected device.
    pub fn flash_detect(&mut self) -> Result<Option<FlashSize>, Error> {
        Ok(self
            .read_flash_id()?
            .map(|flash_id| flash_size_from_id(flash_id).unwrap_or_default()))
    }

    /// Reads the ID of the flash chip, or `None` if the flash did not respond
    /// and other SPI parameters should be tried.
    fn read_flash_id(&mut self) -> Result<Option<u32>, Error> {
        const FLASH_RETRY: u8 = 0xFF;

        let flash_id = self.spi_command(CommandType::FlashDetect, &[], 24)?;
        Ok(((flash_id >> 16) as u8 != FLASH_RETRY).then_some(flash_id))
    }

    /// Fails if the `size` bytes at `offset` extend past the end of the flash.
    ///
    /// Flash chips wrap addresses around, so such an access would reach the
    /// start of the flash, where the bootloader lives. Nothing is checked when
    /// the flash size is unknown, e.g. in Secure Download Mode.
    fn check_flash_region(&self, offset: u32, size: u32) -> Result<(), Error> {
        match self.flash_size {
            Some(flash_size)
                if u64::from(offset) + u64::from(size) > u64::from(flash_size.size()) =>
            {
                Err(Error::FlashRegionOutOfBounds {
                    offset,
                    size,
                    flash_size,
                })
            }
            _ => Ok(()),
        }
    }

    fn enable_flash(&mut self, spi_params: SpiAttachParams) -> Result<(), Error> {
        self.connection
            .with_timeout(CommandType::SpiAttach.timeout(), |connection| {
                connection.command(if self.use_stub {
                    Command::SpiAttachStub { spi_params }
                } else {
                    Command::SpiAttach { spi_params }
                })
            })?;

        Ok(())
    }

    fn spi_command(
        &mut self,
        command: CommandType,
        data: &[u8],
        read_bits: u32,
    ) -> Result<u32, Error> {
        // Same limits as esptool:
        // https://github.com/espressif/esptool/blob/5031d94/esptool/loader.py#L2032-L2040
        assert!(read_bits <= 32);
        assert!(data.len() <= 64);

        let spi_registers = self.chip.spi_registers();

        let old_spi_usr = self.connection.read_reg(spi_registers.usr())?;
        let old_spi_usr2 = self.connection.read_reg(spi_registers.usr2())?;

        let mut flags = 1 << 31;
        if !data.is_empty() {
            flags |= 1 << 27;
        }
        if read_bits > 0 {
            flags |= 1 << 28;
        }

        self.connection
            .write_reg(spi_registers.usr(), flags, None)?;
        self.connection
            .write_reg(spi_registers.usr2(), (7 << 28) | command as u32, None)?;

        if let (Some(mosi_data_length), Some(miso_data_length)) =
            (spi_registers.mosi_length(), spi_registers.miso_length())
        {
            if !data.is_empty() {
                self.connection
                    .write_reg(mosi_data_length, data.len() as u32 * 8 - 1, None)?;
            }
            if read_bits > 0 {
                self.connection
                    .write_reg(miso_data_length, read_bits - 1, None)?;
            }
        } else {
            let mosi_mask = if data.is_empty() {
                0
            } else {
                data.len() as u32 * 8 - 1
            };
            let miso_mask = if read_bits == 0 { 0 } else { read_bits - 1 };
            self.connection.write_reg(
                spi_registers.usr1(),
                (miso_mask << 8) | (mosi_mask << 17),
                None,
            )?;
        }

        if data.is_empty() {
            self.connection.write_reg(spi_registers.w0(), 0, None)?;
        } else {
            for (i, bytes) in data.chunks(4).enumerate() {
                let mut data_bytes = [0; 4];
                data_bytes[0..bytes.len()].copy_from_slice(bytes);
                let data = u32::from_le_bytes(data_bytes);
                self.connection
                    .write_reg(spi_registers.w0() + (i as u32 * 4), data, None)?;
            }
        }

        self.connection
            .write_reg(spi_registers.cmd(), 1 << 18, None)?;

        // SPI_CMD owns the operation's busy bit; SPI_USR stores transaction
        // configuration.
        let mut i = 0;
        loop {
            sleep(Duration::from_millis(1));
            if self.connection.read_reg(spi_registers.cmd())? & (1 << 18) == 0 {
                break;
            }
            i += 1;
            if i > 10 {
                return Err(Error::Connection(Box::new(ConnectionError::Timeout(
                    command.into(),
                ))));
            }
        }

        let result = self.connection.read_reg(spi_registers.w0())?;
        self.connection
            .write_reg(spi_registers.usr(), old_spi_usr, None)?;
        self.connection
            .write_reg(spi_registers.usr2(), old_spi_usr2, None)?;

        Ok(result)
    }

    /// The active serial connection being used by the flasher
    pub fn connection(&mut self) -> &mut Connection {
        &mut self.connection
    }

    /// The chip type that the flasher is connected to
    pub fn chip(&self) -> Chip {
        self.chip
    }

    /// Whether the connected device is in Secure Download Mode.
    pub fn secure_download_mode(&self) -> bool {
        self.connection.secure_download_mode
    }

    /// Whether the flash stub is in use, rather than the ROM loader.
    ///
    /// A stub that was already running is used even if `use_stub` was false
    /// when connecting, and none is used in Secure Download Mode.
    pub fn uses_stub(&self) -> bool {
        self.use_stub
    }

    /// Read and print any information we can about the connected device
    pub fn device_info(&mut self) -> Result<DeviceInfo, Error> {
        let chip = self.chip();
        let revision = self.chip_revision()?;

        let crystal_frequency = chip.xtal_frequency(self.connection())?;
        // Like esptool, report no features in Secure Download Mode, where the
        // ROM loader does not allow reading the eFuses they come from
        let features = if self.connection.secure_download_mode {
            Vec::new()
        } else {
            chip.chip_features(self.connection())?
                .iter()
                .map(|s| s.to_string())
                .collect()
        };

        let mac_address = (!self.connection.secure_download_mode)
            .then(|| chip.mac_address(self.connection()))
            .transpose()?;

        let info = DeviceInfo {
            chip,
            revision,
            crystal_frequency,
            flash_size: self.flash_size.unwrap_or_default(),
            features,
            mac_address,
        };

        Ok(info)
    }

    /// Load an ELF image to RAM and execute it
    ///
    /// Note that this will not touch the flash on the device. The baud rate is
    /// set back to 115,200 before the image starts, because it inherits the
    /// UART configuration.
    pub fn load_elf_to_ram(
        &mut self,
        elf_data: &[u8],
        progress: &mut dyn ProgressCallbacks,
    ) -> Result<(), Error> {
        let elf = ElfFile::parse(elf_data)?;
        if rom_segments(self.chip, &elf).next().is_some() {
            return Err(Error::ElfNotRamLoadable);
        }

        // Loading a segment over the running stub would overwrite it
        if self.use_stub {
            let stub_ranges = self.stub().resident_ranges();
            for segment in ram_segments(self.chip, &elf) {
                let segment = segment.addr..segment.addr + segment.data.len() as u32;
                if let Some(stub) = stub_ranges
                    .iter()
                    .find(|stub| stub.start < segment.end && segment.start < stub.end)
                {
                    return Err(Error::RamSegmentOverlapsStub {
                        segment,
                        stub: stub.clone(),
                    });
                }
            }
        }

        let mut target = self.chip.ram_target(
            Some(elf.elf_header().e_entry.get(Endianness::Little)),
            self.chip.max_ram_block_size(),
        );
        target.begin(&mut self.connection).flashing()?;

        for segment in ram_segments(self.chip, &elf) {
            target
                .write_segment(&mut self.connection, segment, progress)
                .flashing()?;
        }

        if self.connection.baud()? != 115_200 {
            self.change_baud(115_200)?;
        }

        target.finish(&mut self.connection, true).flashing()
    }

    /// Validate flash arguments when in secure download mode.
    /// Prevent a user from accidentally flashing over a secure boot enabled
    /// bootloader and bricking their device.
    fn validate_secure_download_args(&self) -> Result<(), Error> {
        if self.verify || self.skip {
            warn!(
                "Secure Download Mode enabled: `--verify` and `--skip` options are not available (flash read operations are restricted)"
            );
        }
        Ok(())
    }

    /// Load an ELF image to flash and execute it
    pub fn load_image_to_flash<'a>(
        &mut self,
        progress: &mut dyn ProgressCallbacks,
        image_format: ImageFormat<'a>,
    ) -> Result<(), Error> {
        // When the `cli` feature is enabled, display the image size
        // information.
        #[cfg(feature = "cli")]
        {
            let metadata = image_format.metadata();
            if let Some(app_size) = metadata.get("app_size") {
                let app_size = app_size.parse::<u32>()?;
                let part_size = metadata
                    .get("part_size")
                    .map(|s| s.parse::<u32>())
                    .transpose()?;

                crate::cli::display_image_size(app_size, part_size);
            }
        }

        // Check every segment before writing any, so that an image which does
        // not fit leaves the flash untouched.
        let segments = image_format.flash_segments();
        for segment in &segments {
            self.check_flash_region(segment.addr, segment.size())?;
        }

        let (mut verify, mut skip) = (self.verify, self.skip);

        if self.connection.secure_download_mode {
            self.validate_secure_download_args()?;
            (verify, skip) = (false, false);
        }

        let mut target = self
            .chip
            .flash_target(self.spi_params, self.use_stub, verify, skip);
        target.begin(&mut self.connection).flashing()?;

        for segment in segments {
            target
                .write_segment(&mut self.connection, segment, progress)
                .flashing()?;
        }

        target.finish(&mut self.connection, true).flashing()?;

        Ok(())
    }

    /// Load an bin image to flash at a specific address
    pub fn write_bin_to_flash(
        &mut self,
        addr: u32,
        data: &[u8],
        progress: &mut dyn ProgressCallbacks,
    ) -> Result<(), Error> {
        let mut segment = Segment {
            addr,
            data: Cow::from(data),
        };

        // If the file size is not divisible by 4, we need to pad `FF` bytes to
        // the end
        let size = segment.data.len();
        if !size.is_multiple_of(4) {
            let padded_bytes = 4 - (size % 4);
            segment
                .data
                .to_mut()
                .extend(std::iter::repeat_n(0xFF, padded_bytes));
        }

        self.write_bins_to_flash(&[segment], progress)?;

        info!("Binary successfully written to flash!");

        Ok(())
    }

    /// Load multiple bin images to flash at specific addresses
    pub fn write_bins_to_flash(
        &mut self,
        segments: &[Segment<'_>],
        progress: &mut dyn ProgressCallbacks,
    ) -> Result<(), Error> {
        for segment in segments {
            self.check_flash_region(segment.addr, segment.size())?;
        }

        let (mut verify, mut skip) = (self.verify, self.skip);

        if self.connection.secure_download_mode {
            self.validate_secure_download_args()?;
            (verify, skip) = (false, false);
        }

        let mut target = self
            .chip
            .flash_target(self.spi_params, self.use_stub, verify, skip);

        target.begin(&mut self.connection).flashing()?;

        for segment in segments {
            target.write_segment(&mut self.connection, segment.borrow(), progress)?;
        }

        target.finish(&mut self.connection, true).flashing()?;

        Ok(())
    }

    /// Get MD5 of region
    pub fn checksum_md5(&mut self, addr: u32, length: u32) -> Result<u128, Error> {
        self.check_flash_region(addr, length)?;

        self.connection.with_timeout(
            CommandType::FlashMd5.timeout_for_size(length),
            |connection| {
                connection
                    .command(Command::FlashMd5 {
                        offset: addr,
                        size: length,
                    })?
                    .try_into()
            },
        )
    }

    /// Get security info.
    // TODO: Deprecate this method in the next major release
    pub fn security_info(&mut self) -> Result<SecurityInfo, Error> {
        self.connection.security_info(self.use_stub)
    }

    /// Change the baud rate of the connection.
    pub fn change_baud(&mut self, baud: u32) -> Result<(), Error> {
        debug!("Change baud to: {baud}");

        let prior_baud = match self.use_stub {
            true => self.connection.baud()?,
            false => 0,
        };

        let xtal_freq = self.chip.xtal_frequency(&mut self.connection)?;

        // Probably this is just a temporary solution until the next chip
        // revision.
        //
        // The ROM code thinks it uses a 40 MHz XTAL. Recompute the baud rate in
        // order to trick the ROM code to set the correct baud rate for
        // a 26 MHz XTAL.
        let mut new_baud = baud;
        if self.chip == Chip::Esp32c2 && !self.use_stub && xtal_freq == XtalFrequency::_26Mhz {
            new_baud = new_baud * 40 / 26;
        }

        self.connection
            .with_timeout(CommandType::ChangeBaudrate.timeout(), |connection| {
                connection.command(Command::ChangeBaudrate {
                    new_baud,
                    prior_baud,
                })
            })?;
        self.connection.set_baud(baud)?;
        sleep(Duration::from_secs_f32(0.05));
        self.connection.flush()?;

        Ok(())
    }

    /// Erase a region of flash.
    pub fn erase_region(&mut self, offset: u32, size: u32) -> Result<(), Error> {
        debug!("Erasing region of 0x{size:x}B at 0x{offset:08x}");
        self.check_flash_region(offset, size)?;

        self.connection.with_timeout(
            CommandType::EraseRegion.timeout_for_size(size),
            |connection| connection.command(Command::EraseRegion { offset, size }),
        )?;
        std::thread::sleep(Duration::from_secs_f32(0.05));
        self.connection.flush()?;
        Ok(())
    }

    /// Erase entire flash.
    pub fn erase_flash(&mut self) -> Result<(), Error> {
        debug!("Erasing the entire flash");

        self.connection
            .with_timeout(CommandType::EraseFlash.timeout(), |connection| {
                connection.command(Command::EraseFlash)
            })?;
        sleep(Duration::from_secs_f32(0.05));
        self.connection.flush()?;

        Ok(())
    }

    /// Read the flash ROM and write it to a file.
    pub fn read_flash_rom(
        &mut self,
        offset: u32,
        size: u32,
        block_size: u32,
        max_in_flight: u32,
        file_path: PathBuf,
    ) -> Result<(), Error> {
        // ROM read limit per command
        const BLOCK_LEN: usize = 64;

        self.check_flash_region(offset, size)?;

        let mut data: Vec<u8> = Vec::new();

        while data.len() < size as usize {
            let block_len = std::cmp::min(BLOCK_LEN, size as usize - data.len());
            let block_offset = offset + data.len() as u32;

            let response = self.connection.with_timeout(
                CommandType::ReadFlashSlow.timeout(),
                |connection| {
                    connection.command(Command::ReadFlashSlow {
                        offset: block_offset,
                        size: block_len as u32,
                        block_size,
                        max_in_flight,
                    })
                },
            )?;

            let payload: Vec<u8> = response.try_into()?;

            assert!(payload.len() >= block_len);

            // command always returns 64 byte buffer,
            // regardless of how many bytes were actually read from flash
            data.append(&mut payload[..block_len].to_vec());
        }

        std::fs::write(&file_path, &data)
            .map_err(|e| Error::FileOpenError(file_path.display().to_string(), e))?;

        info!(
            "Flash content successfully read and written to '{}'!",
            file_path.display()
        );

        Ok(())
    }

    /// Read the flash and write it to a file.
    ///
    /// Returns [Error::ReadBlockSizeTooLarge] if `block_size` is above 0x1000,
    /// the largest block the flash stub accepts.
    pub fn read_flash(
        &mut self,
        offset: u32,
        size: u32,
        block_size: u32,
        max_in_flight: u32,
        file_path: PathBuf,
    ) -> Result<(), Error> {
        debug!("Reading 0x{size:x}B from 0x{offset:08x}");
        check_read_block_size(block_size)?;
        self.check_flash_region(offset, size)?;

        let mut data = Vec::new();

        self.connection
            .with_timeout(CommandType::ReadFlash.timeout(), |connection| {
                connection.command(Command::ReadFlash {
                    offset,
                    size,
                    block_size,
                    max_in_flight,
                })
            })?;

        while data.len() < size as usize {
            let response = self.connection.read_flash_response()?;
            let chunk: Vec<u8> = if let Some(response) = response {
                response.value.try_into()?
            } else {
                return Err(Error::IncorrectResponse);
            };

            data.extend_from_slice(&chunk);

            if data.len() < size as usize && chunk.len() < block_size as usize {
                return Err(Error::CorruptData(block_size as usize, chunk.len()));
            }

            self.connection.write_raw(data.len() as u32)?;
        }

        if data.len() > size as usize {
            return Err(Error::ReadMoreThanExpected);
        }

        let response = self.connection.read_flash_response()?;
        let digest: Vec<u8> = if let Some(response) = response {
            response.value.try_into()?
        } else {
            return Err(Error::IncorrectResponse);
        };

        if digest.len() != 16 {
            return Err(Error::IncorrectDigestLength(digest.len()));
        }

        let mut md5_hasher = Md5::new();
        md5_hasher.update(&data);
        let checksum_md5 = md5_hasher.finalize();

        if digest != checksum_md5[..] {
            return Err(Error::DigestMismatch(digest, checksum_md5.to_vec()));
        }

        std::fs::write(&file_path, &data)
            .map_err(|e| Error::FileOpenError(file_path.display().to_string(), e))?;

        info!(
            "Flash content successfully read and written to '{}'!",
            file_path.display()
        );

        Ok(())
    }

    /// Verify the minimum chip revision.
    pub fn verify_minimum_revision(&mut self, minimum: u16) -> Result<(), Error> {
        let chip = self.chip;
        let (major, minor) = match self.chip_revision()? {
            Some(revision) => revision,
            None => chip.revision(self.connection())?,
        };
        let revision = (major * 100 + minor) as u16;
        if revision < minimum {
            return Err(Error::UnsupportedChipRevision {
                major: minimum / 100,
                minor: minimum % 100,
                found_major: revision / 100,
                found_minor: revision % 100,
            });
        }

        Ok(())
    }

    /// Consume self and return the underlying connection.
    pub fn into_connection(self) -> Connection {
        self.connection
    }
}

/// Checks that the flash stub accepts `block_size` for reading the flash. It
/// answers a larger one with a bare `Other (0x0)` error.
#[cfg(feature = "serialport")]
fn check_read_block_size(block_size: u32) -> Result<(), Error> {
    if block_size > FLASH_SECTOR_SIZE as u32 {
        return Err(Error::ReadBlockSizeTooLarge(block_size));
    }
    Ok(())
}

/// Returns the size encoded in a flash chip ID, if it is a known one.
#[cfg(feature = "serialport")]
fn flash_size_from_id(flash_id: u32) -> Option<FlashSize> {
    let size_id = (flash_id >> 16) as u8;
    let flash_size = FlashSize::from_detected(size_id).ok();
    if flash_size.is_none() {
        warn!(
            "Could not detect flash size (FlashID=0x{flash_id:02X}, SizeID=0x{size_id:02X}), defaulting to 4MB"
        );
    }
    flash_size
}

#[cfg(feature = "serialport")]
fn detect_sdm(connection: &mut Connection) -> Result<(), Error> {
    if let Ok(security_info) = connection.security_info(false) {
        // Newer chips tell us if SDM is enabled.
        connection.secure_download_mode =
            security_info.security_flag_status("SECURE_DOWNLOAD_ENABLE");
        return Ok(());
    }

    // On older chips, we have to guess by reading something that is always
    // readable. Like esptool, only a ROM loader that does not support the
    // command means Secure Download Mode. Other errors, such as a failed read
    // or no answer, are returned.
    match connection.read_reg(CHIP_DETECT_MAGIC_REG_ADDR) {
        Ok(_) => {}
        Err(Error::RomError(err)) if err.is::<UnsupportedCommand>() => {
            warn!("Secure Download Mode is enabled on this chip");
            connection.secure_download_mode = true;
        }
        Err(e) => return Err(e),
    }

    Ok(())
}

#[cfg(feature = "serialport")]
impl From<Flasher> for Connection {
    fn from(flasher: Flasher) -> Self {
        flasher.into_connection()
    }
}

#[cfg(feature = "serialport")]
impl From<Flasher> for Port {
    fn from(flasher: Flasher) -> Self {
        // Enables `monitor(flasher.into(), …)`
        let connection: Connection = flasher.into();
        connection.into()
    }
}

#[cfg(all(test, feature = "serialport"))]
mod read_flash_tests {
    use super::*;

    #[test]
    fn read_block_size_is_limited_to_a_sector() {
        for block_size in [1, 0x800, 0x1000] {
            assert!(check_read_block_size(block_size).is_ok(), "{block_size:#x}");
        }
        for block_size in [0x1001, 0x2000, u32::MAX] {
            assert!(
                matches!(
                    check_read_block_size(block_size),
                    Err(Error::ReadBlockSizeTooLarge(size)) if size == block_size
                ),
                "{block_size:#x}"
            );
        }
    }
}

#[cfg(all(test, unix, feature = "serialport"))]
mod tests {
    use std::{
        fs,
        io::{Read, Write},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    use serialport::{SerialPort, UsbPortInfo};

    use super::*;
    use crate::connection::reset::ResetAfterOperation;

    struct TestOutput(PathBuf);

    impl TestOutput {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "espflash-read-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            file.write_all(b"old backup").unwrap();
            Self(path)
        }
    }

    impl Drop for TestOutput {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn write_stub_frame(device: &mut Port, payload: &[u8]) {
        let mut frame = vec![0xc0];
        for &byte in payload {
            match byte {
                0xc0 => frame.extend_from_slice(&[0xdb, 0xdc]),
                0xdb => frame.extend_from_slice(&[0xdb, 0xdd]),
                _ => frame.push(byte),
            }
        }
        frame.push(0xc0);
        device.write_all(&frame).unwrap();
    }

    // Each chunk may be followed by an expected cumulative byte-count ACK.
    fn read_flash_from_stub(
        chunks: &[(&[u8], Option<u32>)],
        digest: Option<&[u8]>,
    ) -> (Result<(), Error>, Vec<u8>) {
        let (mut device_port, mut host_port) = Port::pair().unwrap();
        device_port.set_timeout(DEFAULT_TIMEOUT).unwrap();
        host_port.set_timeout(DEFAULT_TIMEOUT).unwrap();
        let port_info = UsbPortInfo {
            vid: 0,
            pid: 0,
            serial_number: None,
            manufacturer: None,
            product: None,
        };
        let mut connection = Connection::new(
            host_port,
            port_info,
            ResetAfterOperation::HardReset,
            ResetBeforeOperation::NoReset,
            115_200,
        );
        connection.stub_running = true;
        let mut flasher = Flasher {
            connection,
            chip: Chip::Esp32c6,
            chip_revision: None,
            flash_size: Some(FlashSize::_4Mb),
            spi_params: SpiAttachParams::default(),
            use_stub: true,
            verify: true,
            skip: false,
        };
        let output = TestOutput::new();
        let result = thread::scope(|scope| {
            let device = scope.spawn(move || {
                let mut decoder = slip_codec::SlipDecoder::new();
                let mut request = Vec::new();
                decoder.decode(&mut device_port, &mut request).unwrap();
                assert_eq!(request[1], CommandType::ReadFlash as u8);
                assert_eq!(
                    &request[8..],
                    &[0, 0x10, 0, 0, 6, 0, 0, 0, 4, 0, 0, 0, 1, 0, 0, 0]
                );

                write_stub_frame(
                    &mut device_port,
                    &[1, CommandType::ReadFlash as u8, 2, 0, 0, 0, 0, 0, 0, 0],
                );
                for &(chunk, ack) in chunks {
                    write_stub_frame(&mut device_port, chunk);
                    if let Some(count) = ack {
                        let mut ack = Vec::new();
                        decoder.decode(&mut device_port, &mut ack).unwrap();
                        assert_eq!(ack, count.to_le_bytes());
                    }
                }
                if let Some(digest) = digest {
                    write_stub_frame(&mut device_port, digest);
                }
                // Keep the PTY open until the host has processed its last
                // frame.
                device_port
            });
            let result = flasher.read_flash(0x1000, 6, 4, 1, output.0.clone());
            drop(device.join().unwrap());
            result
        });
        (result, fs::read(&output.0).unwrap())
    }

    #[test]
    fn read_flash_writes_only_verified_data() {
        let data = [1, 0xc0, 0xdb, 4, 5, 6];
        let digest = Md5::digest(data);
        let (result, file) = read_flash_from_stub(
            &[(&data[..4], Some(4)), (&data[4..], Some(6))],
            Some(&digest),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(file, data);
    }

    #[test]
    fn read_flash_preserves_existing_file_on_invalid_transfer() {
        let (result, file) = read_flash_from_stub(&[(&[1, 2, 3], None)], None);
        assert!(
            matches!(result, Err(Error::CorruptData(4, 3))),
            "{result:?}"
        );
        assert_eq!(file, b"old backup");

        let (result, file) =
            read_flash_from_stub(&[(&[1, 2, 3, 4], Some(4)), (&[5, 6, 7], None)], None);
        assert!(
            matches!(result, Err(Error::ReadMoreThanExpected)),
            "{result:?}"
        );
        assert_eq!(file, b"old backup");

        let chunks = [(&[1, 2, 3, 4][..], Some(4)), (&[5, 6][..], Some(6))];
        let (result, file) = read_flash_from_stub(&chunks, Some(&[0; 15]));
        assert!(
            matches!(result, Err(Error::IncorrectDigestLength(15))),
            "{result:?}"
        );
        assert_eq!(file, b"old backup");

        let (result, file) = read_flash_from_stub(&chunks, Some(&[0; 16]));
        assert!(
            matches!(result, Err(Error::DigestMismatch(_, _))),
            "{result:?}"
        );
        assert_eq!(file, b"old backup");
    }

    #[test]
    fn flash_sizes_below_1mb_have_their_own_error() {
        for (size, name) in [(FlashSize::_256Kb, "256KB"), (FlashSize::_512Kb, "512KB")] {
            let error = size.encode_flash_size().unwrap_err();
            assert!(matches!(error, Error::UnsupportedImageFlashSize(s) if s == size));
            assert!(error.to_string().contains(name), "{error}");
        }
        assert_eq!(FlashSize::_1Mb.encode_flash_size().unwrap(), 0);
    }

    /// Reads one SLIP frame from the device end of the port.
    fn read_frame(device: &mut Port) {
        let mut ends = 0;
        while ends < 2 {
            let mut byte = [0];
            device.read_exact(&mut byte).unwrap();
            ends += usize::from(byte[0] == 0xc0);
        }
    }

    /// A ROM loader response frame for `ty` with the given status.
    fn response(ty: CommandType, status: u8, error: u8) -> Vec<u8> {
        vec![
            0xc0, 0x01, ty as u8, 0x04, 0x00, 0, 0, 0, 0, status, error, 0, 0, 0xc0,
        ]
    }

    /// Rejects a command like the ESP32 ROM loader rejects `GetSecurityInfo`
    /// after `Sync`: 8 copies, 1 ms apart, of a reply with the opcode of the
    /// last supported command, status 1 and error 0x05 (invalid message).
    fn reject(device: &mut Port) {
        read_frame(device);
        for _ in 0..8 {
            device
                .write_all(&response(CommandType::Sync, 1, 0x05))
                .unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Runs `detect_sdm` against a device that rejects `GetSecurityInfo`, as
    /// the ESP32 ROM loader does, and then runs `read_reg`.
    fn detect_sdm_with(
        read_reg: impl FnOnce(&mut Port) + Send + 'static,
    ) -> (Result<(), Error>, bool) {
        let (mut device_port, host_port) = Port::pair().unwrap();
        // Outlasts the host draining a rejection before its next command
        device_port.set_timeout(DEFAULT_TIMEOUT).unwrap();
        let port_info = UsbPortInfo {
            vid: 0,
            pid: 0,
            serial_number: None,
            manufacturer: None,
            product: None,
        };
        let mut connection = Connection::new(
            host_port,
            port_info,
            ResetAfterOperation::HardReset,
            ResetBeforeOperation::NoReset,
            115_200,
        );
        // The thread returns its port to keep it open until detection finishes
        let device = thread::spawn(move || {
            reject(&mut device_port);
            read_reg(&mut device_port);
            device_port
        });

        let result = detect_sdm(&mut connection);
        drop(device.join().unwrap());
        (result, connection.secure_download_mode)
    }

    #[test]
    fn unsupported_read_reg_means_secure_download_mode() {
        let (result, sdm) = detect_sdm_with(reject);
        assert!(result.is_ok(), "{result:?}");
        assert!(sdm);
    }

    #[test]
    fn answered_read_reg_is_not_secure_download_mode() {
        let (result, sdm) = detect_sdm_with(|device| {
            read_frame(device);
            device
                .write_all(&response(CommandType::ReadReg, 0, 0))
                .unwrap();
        });
        assert!(result.is_ok(), "{result:?}");
        assert!(!sdm);
    }

    #[test]
    fn failed_read_reg_is_not_secure_download_mode() {
        let (result, sdm) = detect_sdm_with(|device| {
            read_frame(device);
            device
                .write_all(&response(CommandType::ReadReg, 1, 0x05))
                .unwrap();
        });
        assert!(
            matches!(&result, Err(Error::RomError(err)) if !err.is::<UnsupportedCommand>()),
            "expected a ROM error, got {result:?}"
        );
        assert!(!sdm);
    }

    #[test]
    fn read_reg_timeout_is_a_connection_error() {
        let (result, sdm) = detect_sdm_with(|_| {});
        assert!(
            matches!(
                &result,
                Err(Error::Connection(err))
                    if matches!(err.downcast_ref(), Some(ConnectionError::Timeout(_)))
            ),
            "expected a timeout, got {result:?}"
        );
        assert!(!sdm);
    }

    #[test]
    fn unsupported_command_error_mentions_secure_download_mode() {
        for (sdm, message) in [
            (false, "The bootloader does not support the ReadReg command"),
            (
                true,
                "The ReadReg command is not available in Secure Download Mode",
            ),
        ] {
            let (mut device_port, host_port) = Port::pair().unwrap();
            device_port.set_timeout(DEFAULT_TIMEOUT).unwrap();
            let port_info = UsbPortInfo {
                vid: 0,
                pid: 0,
                serial_number: None,
                manufacturer: None,
                product: None,
            };
            let mut connection = Connection::new(
                host_port,
                port_info,
                ResetAfterOperation::HardReset,
                ResetBeforeOperation::NoReset,
                115_200,
            );
            connection.secure_download_mode = sdm;
            let device = thread::spawn(move || {
                reject(&mut device_port);
                device_port
            });

            let result = connection.read_reg(CHIP_DETECT_MAGIC_REG_ADDR);
            drop(device.join().unwrap());
            let Err(Error::RomError(error)) = result else {
                panic!("expected a ROM error, got {result:?}");
            };
            assert_eq!(error.to_string(), message);
        }
    }
}
