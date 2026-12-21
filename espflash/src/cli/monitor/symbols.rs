use std::error::Error;

use addr2line::{
    Context,
    LookupResult,
    gimli::{self, Dwarf, EndianSlice, LittleEndian, SectionId},
};
use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol, SymbolKind, read::File};

/// Returns the name of a symbol table entry that can name a function or an
/// object.
///
/// Section and file symbols, mapping symbols such as the RISC-V `$x` and `$d`
/// (whose names start with `$`), and assembler-local labels such as `.L0`
/// don't name code or data.
fn meaningful_name<'data, S: ObjectSymbol<'data>>(symbol: &S) -> Option<&'data str> {
    if matches!(symbol.kind(), SymbolKind::Section | SymbolKind::File) {
        return None;
    }
    match symbol.name() {
        Ok(name) if !name.is_empty() && !name.starts_with('$') && !name.starts_with(".L") => {
            Some(name)
        }
        _ => None,
    }
}

/// A function found at some address, see [`Symbols::frames`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SymbolFrame {
    /// The demangled name of the function, if known.
    pub name: Option<String>,
    /// The file name and line number, if known.
    pub location: Option<(String, u32)>,
}

// Wrapper around addr2line that allows to look up function names and
// locations from a given address.
pub(crate) struct Symbols<'sym> {
    object: File<'sym, &'sym [u8]>,
    ctx: Context<EndianSlice<'sym, LittleEndian>>,
}

impl<'sym> Symbols<'sym> {
    /// Tries to create a new `Symbols` instance from the given ELF file bytes.
    pub fn try_from(bytes: &'sym [u8]) -> Result<Self, Box<dyn Error>> {
        let object = File::parse(bytes)?;
        let dwarf = Dwarf::load(
            |id: SectionId| -> Result<EndianSlice<'sym, LittleEndian>, gimli::Error> {
                let data = object
                    .section_by_name(id.name())
                    .and_then(|section| section.data().ok())
                    .unwrap_or(&[][..]);
                Ok(EndianSlice::new(data, LittleEndian))
            },
        )?;

        let ctx = Context::from_dwarf(dwarf)?;

        Ok(Self { object, ctx })
    }

    /// Returns the name of the function at the given address, if one can be
    /// found.
    pub fn name(&self, addr: u64) -> Option<String> {
        // No need to try an address not contained in any segment:
        if !self.contains(addr) {
            return None;
        }

        // The basic steps here are:
        //   1. Find which frame `addr` is in
        //   2. Look up and demangle the function name
        //   3. If no function name is found, try to look it up in the object
        //      file directly
        //   4. Return a demangled function name, if one was found
        let mut frames = match self.ctx.find_frames(addr) {
            LookupResult::Output(result) => result.unwrap(),
            LookupResult::Load { .. } => unimplemented!(),
        };

        frames
            .next()
            .ok()
            .flatten()
            .and_then(|frame| {
                frame
                    .function
                    .and_then(|name| name.demangle().map(|s| s.into_owned()).ok())
            })
            .or_else(|| self.symbol_table_name(addr))
    }

    /// Returns the chain of functions at the given address, innermost first:
    /// the function containing the address, followed by the functions it was
    /// inlined into. Each entry comes with the location of the address in the
    /// innermost function, resp. of the inlined call in the outer ones.
    ///
    /// Empty if nothing is known about the address.
    pub fn frames(&self, addr: u64) -> Vec<SymbolFrame> {
        if !self.contains(addr) {
            return Vec::new();
        }

        let mut result = Vec::new();

        if let Ok(mut frames) = self.ctx.find_frames(addr).skip_all_loads() {
            while let Ok(Some(frame)) = frames.next() {
                result.push(SymbolFrame {
                    name: frame
                        .function
                        .and_then(|name| name.demangle().map(|s| s.into_owned()).ok()),
                    location: frame
                        .location
                        .and_then(|location| Some((location.file?.to_string(), location.line?))),
                });
            }
        }

        if result.is_empty()
            && let Some(name) = self.symbol_table_name(addr)
        {
            result.push(SymbolFrame {
                name: Some(name),
                location: self.location(addr),
            });
        }

        result
    }

    /// Returns the address of the symbol with the given name, if any.
    pub fn symbol_address(&self, name: &str) -> Option<u64> {
        self.object
            .symbol_by_name(name)
            .map(|symbol| symbol.address())
    }

    /// Whether the address is part of one of the object's segments.
    fn contains(&self, addr: u64) -> bool {
        self.object.segments().any(|segment| {
            (segment.address()..(segment.address() + segment.size())).contains(&addr)
        })
    }

    /// Looks up the (demangled) name of the symbol containing the address in
    /// the symbol table.
    fn symbol_table_name(&self, addr: u64) -> Option<String> {
        // Don't use `symbol_map().get(addr)` - it's documentation says
        // "Get the symbol before the given address."
        // which might be totally wrong
        //
        // A symbol with a size contains the address if the address is in
        // `address..address + size`. Labels from assembly, such as `_start`,
        // have no size, so they only match their own address.
        let sized = self.object.symbols().find(|symbol| {
            symbol.size() > 0
                && (symbol.address()..(symbol.address() + symbol.size())).contains(&addr)
                && meaningful_name(symbol).is_some()
        });
        let symbol = sized.or_else(|| {
            self.object
                .symbols()
                .filter(|symbol| {
                    symbol.size() == 0
                        && symbol.address() == addr
                        && meaningful_name(symbol).is_some()
                })
                // Prefer function symbols over other labels at the same
                // address: at `0x40800000`, `_vector_table` (FUNC) wins over
                // `_trap_section_origin` (NOTYPE).
                .min_by_key(|symbol| symbol.kind() != SymbolKind::Text)
        })?;

        let name = meaningful_name(&symbol)?;
        Some(addr2line::demangle_auto(std::borrow::Cow::Borrowed(name), None).to_string())
    }

    /// Returns the file name and line number of the function at the given
    /// address, if one can be.
    pub fn location(&self, addr: u64) -> Option<(String, u32)> {
        // Find the location which `addr` is in. If we can dedetermine a file
        // name and line number for this function we will return them
        // both in a tuple.
        self.ctx.find_location(addr).ok()?.map(|location| {
            let file = location.file.map(|f| f.to_string());
            let line = location.line;

            match (file, line) {
                (Some(file), Some(line)) => Some((file, line)),
                _ => None,
            }
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name_at(addr: u64) -> Option<String> {
        let bytes = std::fs::read("tests/data/esp32c6_backtrace").unwrap();
        let symbols = Symbols::try_from(&bytes).unwrap();
        symbols.symbol_table_name(addr)
    }

    #[test]
    fn symbol_table_name_skips_mapping_symbols_and_local_labels() {
        // `$x` and `.L0` are at the start of `main`, before it in the symbol
        // table.
        assert_eq!(name_at(0x4201_0224).as_deref(), Some("main"));
        // `$x` is at the start of the vector table, before it in the symbol
        // table.
        assert_eq!(name_at(0x4080_0000).as_deref(), Some("_vector_table"));
    }

    #[test]
    fn symbol_table_name_excludes_the_end_of_a_symbol() {
        // `<&str as Display>::fmt` is at `0x42010256` with a size of 16 and
        // comes before `<&dyn Debug as Debug>::fmt` in the symbol table, so
        // this is the first byte of the next function.
        assert_eq!(
            name_at(0x4201_0266).as_deref(),
            Some("<&dyn core::fmt::Debug as core::fmt::Debug>::fmt")
        );
        assert_eq!(
            name_at(0x4201_0265).as_deref(),
            Some("<&str as core::fmt::Display>::fmt")
        );
    }

    #[test]
    fn symbol_table_name_finds_labels_without_a_size() {
        assert_eq!(name_at(0x4201_0072).as_deref(), Some("_start"));
    }
}
