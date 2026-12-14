//! Binary application image formats

use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::HashMap,
    fmt::{Debug, Formatter},
    mem::take,
    ops::AddAssign,
};

use object::{
    Endianness,
    Object as _,
    ObjectSection as _,
    elf::{PT_LOAD, SHT_INIT_ARRAY, SHT_PROGBITS},
    read::elf::{ElfFile32 as ElfFile, ProgramHeader as _, SectionHeader},
};
use serde::{Deserialize, Serialize};

pub use self::metadata::Metadata;
use crate::{
    Error,
    image_format::{direct_boot::DirectBootFormat, idf::IdfBootloaderFormat},
    target::Chip,
};

pub mod direct_boot;
pub mod idf;
mod metadata;

/// Supported binary application image formats
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ImageFormatKind {
    /// ESP-IDF application image format
    ///
    /// See: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html>
    #[default]
    #[serde(alias = "esp-idf")]
    EspIdf,
    /// Direct boot image format, started by the ROM without a second-stage
    /// bootloader
    ///
    /// See: <https://docs.espressif.com/projects/rust/esp-bootloader-direct-boot/latest/>
    #[serde(alias = "direct-boot")]
    DirectBoot,
}

impl std::fmt::Display for ImageFormatKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ImageFormatKind::EspIdf => f.write_str("esp-idf"),
            ImageFormatKind::DirectBoot => f.write_str("direct-boot"),
        }
    }
}

/// Binary application image format data
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[non_exhaustive]
pub enum ImageFormat<'a> {
    /// ESP-IDF application image format
    ///
    /// See: <https://docs.espressif.com/projects/esp-idf/en/stable/esp32/api-reference/system/app_image_format.html>
    EspIdf(IdfBootloaderFormat<'a>),
    /// Direct boot image format
    DirectBoot(DirectBootFormat<'a>),
}

impl<'a> ImageFormat<'a> {
    /// Returns all flashable data segments
    pub fn flash_segments(self) -> Vec<Segment<'a>> {
        match self {
            ImageFormat::EspIdf(idf) => idf.flash_segments().collect(),
            ImageFormat::DirectBoot(direct_boot) => direct_boot.flash_segments().collect(),
        }
    }

    /// Returns all data segments required for OTA updates
    pub fn ota_segments(self) -> Vec<Segment<'a>> {
        match self {
            ImageFormat::EspIdf(idf) => idf.ota_segments().collect(),
            ImageFormat::DirectBoot(direct_boot) => direct_boot.ota_segments().collect(),
        }
    }

    /// Returns metadata about the application image
    pub fn metadata(&self) -> HashMap<&str, String> {
        match self {
            ImageFormat::EspIdf(idf) => idf.metadata(),
            ImageFormat::DirectBoot(direct_boot) => direct_boot.metadata(),
        }
    }
}

impl<'a> From<IdfBootloaderFormat<'a>> for ImageFormat<'a> {
    fn from(idf: IdfBootloaderFormat<'a>) -> Self {
        Self::EspIdf(idf)
    }
}

impl<'a> From<DirectBootFormat<'a>> for ImageFormat<'a> {
    fn from(direct_boot: DirectBootFormat<'a>) -> Self {
        Self::DirectBoot(direct_boot)
    }
}

/// A segment of code from the source ELF
#[derive(Default, Clone, Eq, Deserialize, Serialize)]
pub struct Segment<'a> {
    /// Base address of the code segment
    pub addr: u32,
    /// Segment data
    pub data: Cow<'a, [u8]>,
}

impl<'a> Segment<'a> {
    /// Creates a new [`Segment`].
    pub fn new(addr: u32, data: &'a [u8]) -> Self {
        // Do not pad the data here, as it might result in overlapping segments
        // in the ELF file. The padding should be done after merging adjacent
        // segments.
        Segment {
            addr,
            data: Cow::Borrowed(data),
        }
    }

    /// Splits off the first `count` bytes into a new segment, adjusting the
    /// remaining segment as needed.
    pub fn split_off(&mut self, count: usize) -> Self {
        if count < self.data.len() {
            let (head, tail) = match take(&mut self.data) {
                Cow::Borrowed(data) => {
                    let (head, tail) = data.split_at(count);
                    (Cow::Borrowed(head), Cow::Borrowed(tail))
                }
                Cow::Owned(mut data) => {
                    let tail = data.split_off(count);
                    (Cow::Owned(data), Cow::Owned(tail))
                }
            };
            let new = Segment {
                addr: self.addr,
                data: head,
            };
            self.addr += count as u32;
            self.data = tail;
            new
        } else {
            let new = self.clone();
            self.addr += self.size();
            self.data = Cow::Borrowed(&[]);
            new
        }
    }

    /// Return the size of the segment
    pub fn size(&self) -> u32 {
        self.data.len() as u32
    }

    /// Return the data of the segment
    pub fn data(&self) -> &[u8] {
        self.data.as_ref()
    }

    /// Return mutable access to the data of the segment
    pub fn data_mut(&mut self) -> &mut [u8] {
        self.data.to_mut()
    }

    /// Pad the segment to the given alignment
    pub fn pad_align(&mut self, align: usize) {
        let padding = (align - self.data.len() % align) % align;
        if padding > 0 {
            let mut data = take(&mut self.data).into_owned();
            data.extend_from_slice(&[0; 4][0..padding]);
            self.data = Cow::Owned(data);
        }
    }

    /// Borrow the segment for the given lifetime
    pub fn borrow<'b>(&'b self) -> Segment<'b>
    where
        'a: 'b,
    {
        Segment {
            addr: self.addr,
            data: Cow::Borrowed(self.data.as_ref()),
        }
    }
}

impl AddAssign<&'_ [u8]> for Segment<'_> {
    fn add_assign(&mut self, rhs: &'_ [u8]) {
        let mut data = take(&mut self.data).into_owned();
        data.extend_from_slice(rhs);
        self.data = Cow::Owned(data);
    }
}

#[allow(clippy::suspicious_op_assign_impl)]
impl AddAssign<&'_ Segment<'_>> for Segment<'_> {
    fn add_assign(&mut self, rhs: &'_ Segment<'_>) {
        let mut data = take(&mut self.data).into_owned();
        // Pad or truncate:
        data.resize((rhs.addr - self.addr) as usize, 0);
        data.extend_from_slice(rhs.data());
        self.data = Cow::Owned(data);
    }
}

impl Debug for Segment<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeSegment")
            .field("addr", &self.addr)
            .field("size", &self.size())
            .finish()
    }
}

impl PartialEq for Segment<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.addr.eq(&other.addr)
    }
}

impl PartialOrd for Segment<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Segment<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.addr.cmp(&other.addr)
    }
}

/// Returns all RAM segments for a given chip and ELF file.
pub(crate) fn ram_segments<'a>(
    chip: Chip,
    elf: &'a ElfFile<'a>,
) -> Result<Vec<Segment<'a>>, Error> {
    let mut segments = segments(chip, elf)?;
    segments.retain(|segment| !chip.addr_is_flash(segment.addr));
    Ok(segments)
}

/// Returns all ROM segments for a given chip and ELF file.
pub(crate) fn rom_segments<'a>(
    chip: Chip,
    elf: &'a ElfFile<'a>,
) -> Result<Vec<Segment<'a>>, Error> {
    let mut segments = segments(chip, elf)?;
    segments.retain(|segment| chip.addr_is_flash(segment.addr));
    Ok(segments)
}

fn segments<'a>(chip: Chip, elf: &'a ElfFile<'a>) -> Result<Vec<Segment<'a>>, Error> {
    let sections = elf.sections().filter(|section| {
        let header = section.elf_section_header();
        let sh_type = header.sh_type(Endianness::Little);

        section.size() > 0
            && (sh_type == SHT_PROGBITS || sh_type == SHT_INIT_ARRAY)
            && header.sh_offset.get(Endianness::Little) > 0
            && section.address() > 0
            && !is_empty(section.flags())
    });

    let mut segments = Vec::new();
    for section in sections {
        let Ok(data) = section.data() else {
            continue;
        };

        let vaddr = section.address() as u32;
        let addr = load_address(chip, elf, vaddr)?;
        if addr != vaddr {
            log::info!(
                "Placing section `{}` at its load address {addr:#010x} instead of {vaddr:#010x}",
                section.name().unwrap_or("<unknown>"),
            );
        }
        segments.push(Segment::new(addr, data));
    }

    Ok(segments)
}

/// Returns the ELF load address of the section at `vaddr` if it differs from
/// `vaddr` and is not in flash, and `vaddr` otherwise.
///
/// A load address that does not fit in 32 bits is malformed, so this returns
/// [`Error::InvalidElf`] for it, like the direct boot format does.
///
/// The bootloader cannot place a segment in flash, so a load address in flash
/// marks data that the application copies at startup.
fn load_address(chip: Chip, elf: &ElfFile<'_>, vaddr: u32) -> Result<u32, Error> {
    let endian = Endianness::Little;
    let phdr = elf
        .elf_program_headers()
        .iter()
        .filter(|phdr| phdr.p_type(endian) == PT_LOAD)
        .find(|phdr| {
            let start = phdr.p_vaddr(endian);
            (start..start.saturating_add(phdr.p_memsz(endian))).contains(&vaddr)
        });

    let Some(phdr) = phdr else {
        return Ok(vaddr);
    };

    let lma = phdr
        .p_paddr(endian)
        .checked_add(vaddr - phdr.p_vaddr(endian))
        .ok_or_else(|| {
            Error::InvalidElf(
                format!("The load address of the section at {vaddr:#010x} does not fit in 32 bits")
                    .into(),
            )
        })?;

    if lma != vaddr && !chip.addr_is_flash(lma) {
        Ok(lma)
    } else {
        Ok(vaddr)
    }
}

fn is_empty(flags: object::SectionFlags) -> bool {
    match flags {
        object::SectionFlags::None => true,
        object::SectionFlags::Elf { sh_flags, .. } => sh_flags.0 == 0,
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod test {
    use object::read::elf::ElfFile;

    use super::segments;
    use crate::{Error, target::Chip};

    #[test]
    fn test_overlapping_sections_are_removed() {
        let elf_data: Vec<u8> = std::fs::read(
            "tests/data/esp_hal_binary_with_overlapping_defmt_and_embedded_test_sections",
        )
        .unwrap();

        let elf = ElfFile::parse(elf_data.as_slice()).unwrap();
        let segments = segments(Chip::Esp32, &elf).unwrap();

        let expected = [
            // (address, size)
            (0x3F400020, 256),   // .rodata_desc
            (0x3F400120, 29152), // .rodata
            (0x3FFB0000, 3716),  // .data
            (0x40080000, 1024),  // .vectors
            (0x40080400, 5088),  // .rwtext
            (0x400D0020, 62654), // .text
        ];

        assert_eq!(segments.len(), expected.len());

        for seg in segments {
            let addr_and_len = (seg.addr, seg.size());
            assert!(
                expected.contains(&addr_and_len),
                "Unexpected section: {addr_and_len:x?}"
            )
        }
    }

    #[test]
    fn test_load_address_outside_flash_is_used() {
        let elf_data: Vec<u8> = std::fs::read("tests/data/esp_hal_uncached_data_p4.elf").unwrap();

        let elf = ElfFile::parse(elf_data.as_slice()).unwrap();
        let segments = segments(Chip::Esp32p4, &elf)
            .unwrap()
            .into_iter()
            .map(|seg| (seg.addr, seg.size()))
            .collect::<Vec<_>>();

        // `.uncached.data` runs at 0x8FF40000 and loads at 0x4FF40000.
        assert!(segments.contains(&(0x4FF40000, 4)), "{segments:x?}");
        assert!(!segments.iter().any(|&(addr, _)| addr == 0x8FF40000));

        // `.rtc_fast.text` and `.rtc_fast.data` load in flash, so they stay at
        // their run address.
        assert!(segments.contains(&(0x50108100, 0x14)), "{segments:x?}");
        assert!(segments.contains(&(0x50108114, 4)), "{segments:x?}");
    }

    #[test]
    fn test_load_address_past_the_end_of_the_address_space_is_an_error() {
        let mut elf_data: Vec<u8> = std::fs::read("tests/data/esp32c6").unwrap();
        // The first program header loads `.trap` and, 0x650 bytes after it,
        // `.rwtext`
        let program_headers = u32::from_le_bytes(elf_data[0x1C..0x20].try_into().unwrap());
        let paddr = program_headers as usize + 12;
        elf_data[paddr..][..4].copy_from_slice(&0xFFFF_FF00u32.to_le_bytes());

        let elf = ElfFile::parse(elf_data.as_slice()).unwrap();

        assert!(matches!(
            segments(Chip::Esp32c6, &elf),
            Err(Error::InvalidElf(_))
        ));
    }
}
