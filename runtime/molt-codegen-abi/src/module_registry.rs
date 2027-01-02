//! Borrowed storage layout of a compiler-produced module registry.
//!
//! The same layout is used before relocation by the compiler and after
//! relocation by the interpreter. A row's storage slots come from this
//! image, never from a second list of Python names.

pub use crate::{
    MODULE_REGISTRY_MAGIC, MODULE_REGISTRY_SCHEMA_VERSION, MODULE_SOURCE_DIGESTS_SYMBOL,
    NO_MODULE_ID, NO_RUNTIME_ROOT, RegistryFlag, RegistryFlags, RegistryInitializerWord,
    RegistryKind, RegistryWireDisplacement, RegistryWireHeader, RegistryWireNameLength,
    RegistryWireRow, RegistryWireSlot, RegistryWireSourceDigest, RegistryWireSourceDigests,
};
use core::fmt;
use core::ops::Range;

/// The entry of a module body: no operand and no result.
pub type ModuleBodyEntry = unsafe extern "C" fn(context: u64);
/// The entry of an extension: its boxed spec and module, and a boxed module back.
pub type ExtensionEntry = unsafe extern "C" fn(context: u64, spec: u64, module: u64) -> u64;

/// An entry that a registry row relocates. The runtime calls through the type,
/// and a back end declares the entry from the two constants, which come from the
/// same type.
///
/// # Safety
/// `OPERANDS` and `RESULT` describe the type after its execution context.
pub unsafe trait InitializerEntry: Copy {
    /// The boxed operands.
    const OPERANDS: usize;
    /// Whether it gives a boxed result.
    const RESULT: bool;

    /// # Safety
    /// `address` is the entry of a row whose initializer has this type.
    unsafe fn from_address(address: *const ()) -> Self;
}

/// What an entry gives back.
pub trait EntryResult {
    const BOXED: bool;
}

impl EntryResult for () {
    const BOXED: bool = false;
}

impl EntryResult for u64 {
    const BOXED: bool = true;
}

unsafe impl<R: EntryResult> InitializerEntry for unsafe extern "C" fn(u64) -> R {
    const OPERANDS: usize = 0;
    const RESULT: bool = R::BOXED;

    unsafe fn from_address(address: *const ()) -> Self {
        unsafe { core::mem::transmute::<*const (), Self>(address) }
    }
}

unsafe impl<R: EntryResult> InitializerEntry for unsafe extern "C" fn(u64, u64, u64) -> R {
    const OPERANDS: usize = 2;
    const RESULT: bool = R::BOXED;

    unsafe fn from_address(address: *const ()) -> Self {
        unsafe { core::mem::transmute::<*const (), Self>(address) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryLayoutError {
    TruncatedHeader,
    Magic(u64),
    Schema(u32),
    NoHashBuckets,
    SizeOverflow(&'static str),
    ImageLength { expected: usize, actual: usize },
    UnknownRow(u32),
    UnknownKind { row: u32, kind: u8 },
    UnknownFlags { row: u32, flags: u8 },
    RowSpan(u32, &'static str),
    InvalidName(u32),
    NameOrder(u32),
    InvalidGlobalLayout(u32),
}

impl fmt::Display for RegistryLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader => f.write_str("truncated module registry header"),
            Self::Magic(value) => write!(
                f,
                "module registry blob magic mismatch: 0x{value:016x} (artifact mixing?)"
            ),
            Self::Schema(value) => write!(
                f,
                "module registry schema {value} does not match runtime schema {MODULE_REGISTRY_SCHEMA_VERSION}; the binary and runtime come from different molt builds"
            ),
            Self::NoHashBuckets => f.write_str("module registry perfect hash has no buckets"),
            Self::SizeOverflow(section) => write!(
                f,
                "module registry {section} exceeds the target address space"
            ),
            Self::ImageLength { expected, actual } => write!(
                f,
                "module registry image has {actual} bytes, expected {expected}"
            ),
            Self::UnknownRow(id) => write!(f, "module registry row {id} is out of range"),
            Self::UnknownKind { row, kind } => {
                write!(f, "module registry row {row} has unknown kind {kind}")
            }
            Self::UnknownFlags { row, flags } => {
                write!(
                    f,
                    "module registry row {row} has unknown flags 0x{flags:02x}"
                )
            }
            Self::RowSpan(id, section) => write!(
                f,
                "module registry row {id} {section} span exceeds the {section} table"
            ),
            Self::InvalidName(id) => write!(f, "module registry row {id} name is not UTF-8"),
            Self::NameOrder(id) => write!(
                f,
                "module registry rows are not in sorted-name order at row {id}"
            ),
            Self::InvalidGlobalLayout(id) => write!(
                f,
                "module registry row {id} globals must be strictly sorted non-dunder UTF-8 names"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryLayout {
    pub count: u32,
    pub digest: [u8; 16],
    pub roots_fingerprint: u64,
    pub manifest_fingerprint: u64,
    pub phf_seed: u64,
    pub phf_buckets: u32,
    pub phf_displacements: Range<usize>,
    pub phf_slots: Range<usize>,
    pub names: Range<usize>,
    pub origins: Range<usize>,
    pub portions: Range<usize>,
    pub globals: Range<usize>,
}

impl RegistryLayout {
    /// Read section boundaries without using any row offsets. The interpreter
    /// uses this at its existing linker-owned pointer boundary.
    pub fn read(header: &[u8]) -> Result<Self, RegistryLayoutError> {
        let (header, _) = header
            .split_first_chunk()
            .ok_or(RegistryLayoutError::TruncatedHeader)?;
        let header = RegistryWireHeader::decode(header);
        if header.magic != MODULE_REGISTRY_MAGIC {
            return Err(RegistryLayoutError::Magic(header.magic));
        }
        if header.schema != MODULE_REGISTRY_SCHEMA_VERSION {
            return Err(RegistryLayoutError::Schema(header.schema));
        }
        if header.phf_buckets == 0 {
            return Err(RegistryLayoutError::NoHashBuckets);
        }
        let mut end = RegistryWireHeader::BYTES;
        let mut section =
            |count: u64, size: usize, name| -> Result<Range<usize>, RegistryLayoutError> {
                let start = end;
                end = usize::try_from(count)
                    .ok()
                    .and_then(|count| count.checked_mul(size))
                    .and_then(|size| start.checked_add(size))
                    .ok_or(RegistryLayoutError::SizeOverflow(name))?;
                Ok(start..end)
            };
        section(u64::from(header.count), RegistryWireRow::BYTES, "row table")?;
        let phf_displacements = section(
            u64::from(header.phf_buckets),
            RegistryWireDisplacement::BYTES,
            "perfect hash displacements",
        )?;
        let phf_slots = section(
            u64::from(header.count),
            RegistryWireSlot::BYTES,
            "perfect hash slots",
        )?;
        let names = section(header.names_length, 1, "name table")?;
        let origins = section(header.origins_length, 1, "origin table")?;
        let portions = section(header.portions_length, 1, "portions table")?;
        let globals = section(header.globals_length, 1, "globals table")?;
        Ok(Self {
            count: header.count,
            digest: header.digest,
            roots_fingerprint: header.roots_fingerprint,
            manifest_fingerprint: header.manifest_fingerprint,
            phf_seed: header.phf_seed,
            phf_buckets: header.phf_buckets,
            phf_displacements,
            phf_slots,
            names,
            origins,
            portions,
            globals,
        })
    }

    pub fn image_size(&self) -> usize {
        self.globals.end
    }

    fn bind<'a>(&self, image: &'a [u8]) -> Result<RegistryImage<'a>, RegistryLayoutError> {
        if image.len() != self.image_size() {
            return Err(RegistryLayoutError::ImageLength {
                expected: self.image_size(),
                actual: image.len(),
            });
        }
        let (rows, _) = image[RegistryWireHeader::BYTES..self.phf_displacements.start].as_chunks();
        let (displacements, _) = image[self.phf_displacements.clone()].as_chunks();
        let (slots, _) = image[self.phf_slots.clone()].as_chunks();
        let mut image = RegistryImage {
            rows,
            displacements,
            slots,
            names: &image[self.names.clone()],
            origins: &image[self.origins.clone()],
            portions: &image[self.portions.clone()],
            globals: &image[self.globals.clone()],
            unbound_words: 1,
        };
        let mut previous = None;
        for id in 0..self.count {
            let name = image.name(id)?;
            if previous.is_some_and(|previous| previous >= name) {
                return Err(RegistryLayoutError::NameOrder(id));
            }
            previous = Some(name);
            let width = image.global_names(id)?.validate(id)?;
            image.unbound_words = image.unbound_words.max(width);
        }
        Ok(image)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RegistryImage<'a> {
    rows: &'a [[u8; RegistryWireRow::BYTES]],
    displacements: &'a [[u8; RegistryWireDisplacement::BYTES]],
    slots: &'a [[u8; RegistryWireSlot::BYTES]],
    names: &'a [u8],
    origins: &'a [u8],
    portions: &'a [u8],
    globals: &'a [u8],
    unbound_words: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct AdmittedRegistryRow {
    pub initializer: RegistryInitializerWord,
    pub parent: Option<u32>,
    /// The provider of an alias, or the module that `__main__` runs by name.
    pub alias_target: Option<u32>,
    pub kind: RegistryKind,
    pub module_flags: RegistryFlags,
    pub runtime_root: Option<u8>,
}

impl<'a> RegistryImage<'a> {
    pub fn parse(image: &'a [u8]) -> Result<Self, RegistryLayoutError> {
        RegistryLayout::read(image)?.bind(image)
    }

    /// One word per slot in the widest layout. An empty image still needs
    /// a stable, aligned base when no activation matches the requested slot.
    pub fn unbound_words(&self) -> usize {
        self.unbound_words
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn wire_row(&self, id: u32) -> Result<RegistryWireRow, RegistryLayoutError> {
        self.rows
            .get(id as usize)
            .map(RegistryWireRow::decode)
            .ok_or(RegistryLayoutError::UnknownRow(id))
    }

    pub fn row(&self, id: u32) -> Result<AdmittedRegistryRow, RegistryLayoutError> {
        let row = self.wire_row(id)?;
        let kind = RegistryKind::from_abi(row.kind).ok_or(RegistryLayoutError::UnknownKind {
            row: id,
            kind: row.kind,
        })?;
        let module_flags =
            RegistryFlags::from_abi(row.flags).ok_or(RegistryLayoutError::UnknownFlags {
                row: id,
                flags: row.flags,
            })?;
        Ok(AdmittedRegistryRow {
            initializer: RegistryInitializerWord::from_abi(row.init_ptr),
            parent: (row.parent != NO_MODULE_ID).then_some(row.parent),
            alias_target: (row.alias_target != NO_MODULE_ID).then_some(row.alias_target),
            kind,
            module_flags,
            runtime_root: (row.runtime_root != NO_RUNTIME_ROOT).then_some(row.runtime_root),
        })
    }

    pub fn displacement(&self, bucket: usize) -> RegistryWireDisplacement {
        RegistryWireDisplacement::decode(&self.displacements[bucket])
    }

    pub fn slot(&self, slot: usize) -> u32 {
        RegistryWireSlot::decode(&self.slots[slot]).row
    }

    fn span(
        table: &'a [u8],
        start: u32,
        length: u32,
        id: u32,
        section: &'static str,
    ) -> Result<&'a [u8], RegistryLayoutError> {
        table
            .get(start as usize..)
            .and_then(|tail| tail.get(..length as usize))
            .ok_or(RegistryLayoutError::RowSpan(id, section))
    }

    pub fn name_bytes(&self, id: u32) -> Result<&'a [u8], RegistryLayoutError> {
        let row = self.wire_row(id)?;
        Self::span(self.names, row.name_offset, row.name_length, id, "name")
    }

    pub fn name(&self, id: u32) -> Result<&'a str, RegistryLayoutError> {
        core::str::from_utf8(self.name_bytes(id)?).map_err(|_| RegistryLayoutError::InvalidName(id))
    }

    pub fn origin_bytes(&self, id: u32) -> Result<&'a [u8], RegistryLayoutError> {
        let row = self.wire_row(id)?;
        Self::span(
            self.origins,
            row.origin_offset,
            row.origin_length,
            id,
            "origin",
        )
    }

    pub fn portions_bytes(&self, id: u32) -> Result<&'a [u8], RegistryLayoutError> {
        let row = self.wire_row(id)?;
        Self::span(
            self.portions,
            row.portions_offset,
            row.portions_length,
            id,
            "portions",
        )
    }

    pub fn has_body(&self, id: u32) -> Result<bool, RegistryLayoutError> {
        Ok(self.row(id)?.module_flags.contains(RegistryFlag::HasBody))
    }

    pub fn global_names(&self, id: u32) -> Result<GlobalNames<'a>, RegistryLayoutError> {
        let row = self.wire_row(id)?;
        Self::span(
            self.globals,
            row.globals_offset,
            row.globals_length,
            id,
            "globals",
        )
        .map(GlobalNames)
    }
}

pub fn split_name(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, bytes) = bytes.split_first_chunk()?;
    bytes.split_at_checked(RegistryWireNameLength::decode(length).length as usize)
}

/// One canonical dense global slot layout. Iteration preserves the exact
/// indices consumed by the backend and runtime, without allocating strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalNames<'a>(&'a [u8]);

impl<'a> GlobalNames<'a> {
    fn validate(self, id: u32) -> Result<usize, RegistryLayoutError> {
        let mut remaining = self.0;
        let mut width = 0;
        let mut previous = None;
        while !remaining.is_empty() {
            let (name, rest) =
                split_name(remaining).ok_or(RegistryLayoutError::InvalidGlobalLayout(id))?;
            let dunder = name.len() > 4 && name.starts_with(b"__") && name.ends_with(b"__");
            if name.is_empty()
                || dunder
                || core::str::from_utf8(name).is_err()
                || previous.is_some_and(|previous| previous >= name)
            {
                return Err(RegistryLayoutError::InvalidGlobalLayout(id));
            }
            width += 1;
            previous = Some(name);
            remaining = rest;
        }
        Ok(width)
    }

    pub fn iter(self) -> impl Iterator<Item = &'a [u8]> {
        let mut remaining = self.0;
        core::iter::from_fn(move || {
            let (name, rest) = split_name(remaining)?;
            remaining = rest;
            Some(name)
        })
    }

    pub fn index(self, name: &str) -> Option<u32> {
        let position = self
            .iter()
            .take_while(|entry| *entry <= name.as_bytes())
            .enumerate()
            .find_map(|(index, entry)| (entry == name.as_bytes()).then_some(index))?;
        u32::try_from(position).ok()
    }
}

/// The SHA-256 of each program source file that the build compiled, by registry
/// row. It is a data object of its own beside the registry image, so an edit
/// that changes no code compiles nothing again.
#[derive(Debug, Clone, Copy, Default)]
pub struct RegistrySourceDigests<'a> {
    rows: &'a [[u8; RegistryWireSourceDigest::BYTES]],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceDigestsError {
    /// The object belongs to another registry image.
    Registry,
    SizeOverflow,
    ImageLength {
        expected: usize,
        actual: usize,
    },
    /// A pair names a row that the registry does not have.
    UnknownRow(u32),
}

impl fmt::Display for SourceDigestsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registry => f.write_str(
                "module source digests belong to another module registry (artifact mixing?)",
            ),
            Self::SizeOverflow => {
                f.write_str("module source digests exceed the target address space")
            }
            Self::ImageLength { expected, actual } => write!(
                f,
                "module source digests have {actual} bytes, expected {expected}"
            ),
            Self::UnknownRow(id) => {
                write!(
                    f,
                    "module source digest names row {id}, which is out of range"
                )
            }
        }
    }
}

impl<'a> RegistrySourceDigests<'a> {
    /// The whole object's size, from its header alone.
    pub fn image_size(
        header: &[u8; RegistryWireSourceDigests::BYTES],
        registry: &[u8; 16],
    ) -> Result<usize, SourceDigestsError> {
        let header = RegistryWireSourceDigests::decode(header);
        if header.registry != *registry {
            return Err(SourceDigestsError::Registry);
        }
        usize::try_from(header.count)
            .ok()
            .and_then(|count| count.checked_mul(RegistryWireSourceDigest::BYTES))
            .and_then(|rows| rows.checked_add(RegistryWireSourceDigests::BYTES))
            .filter(|size| isize::try_from(*size).is_ok())
            .ok_or(SourceDigestsError::SizeOverflow)
    }

    pub fn parse(
        image: &'a [u8],
        registry: &[u8; 16],
        rows: u32,
    ) -> Result<Self, SourceDigestsError> {
        let (header, pairs) = image
            .split_first_chunk()
            .ok_or(SourceDigestsError::ImageLength {
                expected: RegistryWireSourceDigests::BYTES,
                actual: image.len(),
            })?;
        let expected = Self::image_size(header, registry)?;
        if image.len() != expected {
            return Err(SourceDigestsError::ImageLength {
                expected,
                actual: image.len(),
            });
        }
        let digests = Self {
            rows: pairs.as_chunks().0,
        };
        for pair in digests.iter() {
            if pair.row >= rows {
                return Err(SourceDigestsError::UnknownRow(pair.row));
            }
        }
        Ok(digests)
    }

    /// One pair for each registry row that has a program source file.
    pub fn iter(self) -> impl Iterator<Item = RegistryWireSourceDigest> + 'a {
        self.rows.iter().map(RegistryWireSourceDigest::decode)
    }
}

/// The app registry's CHD hash admits the same name before and after relocation.
pub fn name_hash(name: &[u8]) -> u64 {
    name.iter().fold(0xCBF2_9CE4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01B3)
    })
}

pub fn phf_hashes_from_hash(name: u64, seed: u64, count: u32) -> (u64, u64, u64) {
    fn splitmix64(mut value: u64) -> u64 {
        value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ (value >> 31)
    }
    let first = splitmix64(name ^ seed);
    let second = splitmix64(first);
    let count = u64::from(count);
    (
        first >> 32,
        (first & 0xFFFF_FFFF) % count,
        (second & 0xFFFF_FFFF) % count,
    )
}

pub fn phf_hashes(name: &[u8], seed: u64, count: u32) -> (u64, u64, u64) {
    phf_hashes_from_hash(name_hash(name), seed, count)
}

pub const MODULE_REGISTRY_PHF_BUCKET_SIZE: usize = 5;
