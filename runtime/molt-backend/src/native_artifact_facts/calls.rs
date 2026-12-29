//! Optional linked-call view. Keep raw names borrowed until bounded serialization.
//! A pointer slot and a code address belong to different namespaces.
use super::{BoundedResponse, invalid, json};
use molt_ir::deterministic_hash::HashMap;
use object::read::macho::{Fixup, MachOFile64, Section};
use object::{
    Architecture, Object, ObjectKind, ObjectSection, ObjectSegment, ObjectSymbol, SectionKind,
    SymbolIndex, SymbolKind, macho,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::io;

// None is absorbing. Even an undecodable alias must prevent another record
// from claiming that address. Compare raw names before ABI decoration removal.
type Candidates<'a> = BTreeMap<u64, Option<&'a str>>;
fn observe<'a>(map: &mut Candidates<'a>, address: u64, value: Option<&'a str>) {
    map.entry(address)
        .and_modify(|prior| {
            if *prior != value {
                *prior = None;
            }
        })
        .or_insert(value);
}

#[derive(Serialize)]
struct Targets<'a> {
    format: &'static str,
    arch: &'static str,
    // Selector -> plain name, entry, exclusive bound, known symbol extent.
    entries: BTreeMap<&'a str, (&'a str, u64, u64, bool)>,
    code: Candidates<'a>,
    got: Candidates<'a>,
}

fn raw_name(bytes: &[u8]) -> Option<&str> {
    std::str::from_utf8(bytes).ok().filter(|s| !s.is_empty())
}

fn plain<'a>(format: &str, raw: &'a str) -> &'a str {
    if format == "macho" {
        raw.strip_prefix('_').unwrap_or(raw)
    } else {
        raw
    }
}

impl<'a> Targets<'a> {
    fn finish(&mut self) -> io::Result<()> {
        for (&raw, &(_, address, _, _)) in &self.entries {
            if self.code.get(&address) != Some(&Some(raw)) {
                return Err(invalid("ambiguous module entry address"));
            }
        }
        for table in [&mut self.code, &mut self.got] {
            table.retain(|_, name| {
                *name = name.map(|s| plain(self.format, s));
                name.is_some_and(|s| !s.is_empty())
            });
        }
        Ok(())
    }

    fn mach(&mut self, file: &MachOFile64<'a>, data: &'a [u8]) -> io::Result<()> {
        let endian = file.endian();
        let mut indirect = None;
        let mut chained = None;
        for command in file.macho_load_commands().map_err(invalid)? {
            let command = command.map_err(invalid)?;
            if let Some(table) = command.dysymtab().map_err(invalid)?
                && indirect
                    .replace(table.indirect_symbols(endian, data).map_err(invalid)?)
                    .is_some()
            {
                return Err(invalid("duplicate Mach-O indirect symbol table"));
            }
            if let Some(table) = command.dyld_chained_fixups().map_err(invalid)?
                && chained
                    .replace(table.chained_fixups(endian, data).map_err(invalid)?)
                    .is_some()
            {
                return Err(invalid("duplicate Mach-O chained fixups"));
            }
        }
        for section in file.sections() {
            let raw = section.macho_section();
            if raw.section_type(endian) != macho::S_SYMBOL_STUBS {
                continue;
            }
            let stride = u64::from(raw.symbol_stub_size(endian));
            if stride == 0 || !section.size().is_multiple_of(stride) {
                return Err(invalid("invalid Mach-O stub stride"));
            }
            let entries = raw
                .indirect_symbols(endian, indirect.unwrap_or_default())
                .map_err(invalid)?;
            for (index, symbol) in entries.iter().enumerate() {
                let address = section
                    .address()
                    .checked_add(index as u64 * stride)
                    .ok_or_else(|| invalid("stub address overflow"))?;
                let name = match symbol.get(endian).index() {
                    Some(id) => file
                        .symbol_by_index(SymbolIndex(id as usize))
                        .map_err(invalid)?
                        .name_bytes()
                        .map_err(invalid)?,
                    None => b"".as_slice(),
                };
                observe(&mut self.code, address, raw_name(name));
            }
        }

        // Only chained fixups prove the value read by the supported GOT load.
        // The indirect-symbol table by itself cannot distinguish a rebase.
        let (Some(table), Some(got)) = (chained, file.section_by_name("__got")) else {
            return Ok(());
        };
        let segments: Vec<_> = file.segments().collect();
        let base = segments
            .iter()
            .find(|s| s.name() == Ok(Some("__TEXT")))
            .ok_or_else(|| invalid("missing Mach-O text segment"))?
            .address();
        let imports = table
            .imports(endian)
            .map_err(invalid)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        for chain in table.segments(endian).map_err(invalid)? {
            let chain = chain.map_err(invalid)?;
            let seg = segments
                .get(chain.index() as usize)
                .ok_or_else(|| invalid("invalid chained segment index"))?;
            if seg.address().checked_sub(base) != Some(chain.header().segment_offset.get(endian)) {
                return Err(invalid("inconsistent chained segment address"));
            }
            let Some(start) = got
                .address()
                .checked_sub(seg.address())
                .filter(|&n| n < seg.size())
            else {
                continue;
            };
            if !matches!(
                chain.header().pointer_format.get(endian),
                macho::DYLD_CHAINED_PTR_64
                    | macho::DYLD_CHAINED_PTR_64_OFFSET
                    | macho::DYLD_CHAINED_PTR_ARM64E
                    | macho::DYLD_CHAINED_PTR_ARM64E_USERLAND
                    | macho::DYLD_CHAINED_PTR_ARM64E_USERLAND24
            ) {
                return Err(invalid("expected a 64-bit userland GOT pointer format"));
            }
            let end = start
                .checked_add(got.size())
                .filter(|&n| n <= seg.size())
                .ok_or_else(|| invalid("GOT outside segment"))?;
            for fixup in chain.fixups(endian, base, seg.data().map_err(invalid)?) {
                let (offset, fixup) = fixup.map_err(invalid)?;
                if !(start..end).contains(&offset) {
                    continue;
                }
                let slot = seg
                    .address()
                    .checked_add(offset)
                    .ok_or_else(|| invalid("GOT address overflow"))?;
                if !slot.is_multiple_of(8) || end - offset < 8 {
                    return Err(invalid("invalid GOT slot"));
                }
                let name = match fixup {
                    Fixup::Rebase(ptr) => base
                        .checked_add(ptr.target_offset)
                        .and_then(|addr| self.code.get(&addr).copied().flatten()),
                    Fixup::Bind(ptr) => {
                        let import = imports
                            .get(ptr.ordinal as usize)
                            .ok_or_else(|| invalid("invalid chained import ordinal"))?;
                        std::str::from_utf8(import.name)
                            .ok()
                            .filter(|s| !s.is_empty() && import.addend == 0 && ptr.addend == 0)
                    }
                    _ => None,
                };
                observe(&mut self.got, slot, name);
            }
        }
        Ok(())
    }
}

// A section flag alone is not loader evidence. Check the VA -> file offset
// translation once per section, including linkage stubs and the GOT.
fn mapped_sections(
    file: &object::File<'_>,
    len: usize,
) -> io::Result<HashMap<object::SectionIndex, std::ops::Range<u64>>> {
    let mut text = HashMap::default();
    for section in file.sections() {
        let code = section.kind() == SectionKind::Text;
        if section.size() == 0 || (!code && section.name() != Ok("__got")) {
            continue;
        }
        let start = section.address();
        let end = start
            .checked_add(section.size())
            .ok_or_else(|| invalid("section VA overflow"))?;
        let mut mappings = file
            .segments()
            .filter(|s| start < s.address().saturating_add(s.size()) && s.address() < end);
        let segment = mappings
            .next()
            .ok_or_else(|| invalid("unmapped call section"))?;
        let (offset, size) = segment.file_range();
        let relative = start
            .checked_sub(segment.address())
            .ok_or_else(|| invalid("section begins outside mapping"))?;
        let expected = offset
            .checked_add(relative)
            .ok_or_else(|| invalid("section offset overflow"))?;
        let executable = segment.permissions().executable()
            && !matches!(segment.flags(),object::SegmentFlags::MachO{initprot,..} if !initprot.contains(macho::VM_PROT_EXECUTE));
        if mappings.next().is_some()
            || (code && !executable)
            || section.file_range() != Some((expected, section.size()))
            || relative
                .checked_add(section.size())
                .is_none_or(|n| n > size || n > segment.size())
            || offset.checked_add(size).is_none_or(|n| n > len as u64)
        {
            return Err(invalid("ambiguous or invalid call section mapping"));
        }
        if code {
            text.insert(section.index(), start..end);
        }
    }
    if text.is_empty() {
        return Err(invalid("no mapped executable text"));
    }
    Ok(text)
}

pub(super) fn write(out: &mut BoundedResponse, data: &[u8], prefix: &str) -> io::Result<()> {
    let file = object::File::parse(data).map_err(invalid)?;
    if !file.is_little_endian()
        || !matches!(file.kind(), ObjectKind::Executable | ObjectKind::Dynamic)
    {
        return Err(invalid("call targets require a linked little-endian image"));
    }
    let mut targets = Targets {
        format: match &file {
            object::File::MachO64(_) => "macho",
            object::File::Elf64(_) => "elf",
            _ => return Err(invalid("select a single 64-bit Mach-O or ELF image")),
        },
        arch: match file.architecture() {
            Architecture::Aarch64 => "arm64",
            Architecture::X86_64 => "x86_64",
            _ => return Err(invalid("unsupported disassembly architecture")),
        },
        entries: BTreeMap::new(),
        code: BTreeMap::new(),
        got: BTreeMap::new(),
    };
    let text = mapped_sections(&file, data.len())?;
    let mut selectors = BTreeMap::new();
    for symbol in file.symbols().chain(file.dynamic_symbols()) {
        if symbol.kind() != SymbolKind::Text || !symbol.is_definition() {
            continue;
        }
        let Some(section) = symbol.section_index().and_then(|idx| text.get(&idx)) else {
            continue;
        };
        let address = symbol.address();
        if section.contains(&address) {
            let name = raw_name(symbol.name_bytes().map_err(invalid)?);
            observe(&mut targets.code, address, name);
            if let Some(raw) = name {
                let plain = plain(targets.format, raw);
                if plain.starts_with(prefix) {
                    let size = symbol.size();
                    let end = if size == 0 {
                        section.end
                    } else {
                        address
                            .checked_add(size)
                            .filter(|&end| end <= section.end)
                            .ok_or_else(|| invalid("symbol exceeds text mapping"))?
                    };
                    let row = (plain, address, end, size != 0);
                    if raw.contains(',')
                        || selectors
                            .insert(plain, raw)
                            .is_some_and(|previous| previous != raw)
                        || raw.chars().any(char::is_control)
                        || targets
                            .entries
                            .insert(raw, row)
                            .is_some_and(|old| old != row)
                    {
                        return Err(invalid("ambiguous or unrepresentable module selector"));
                    }
                }
            }
        }
    }
    if let object::File::MachO64(mach) = &file {
        targets.mach(mach, data)?;
    }
    targets.finish()?;
    json(out, &targets)
}
