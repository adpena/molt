//! Borrowed storage layout of a compiler-produced module registry.
//!
//! The same layout is used before relocation by the compiler and after
//! relocation by the interpreter. A row's storage slots come from this
//! image, never from a second list of Python names.

use core::fmt;
use core::ops::Range;

pub const MODULE_REGISTRY_SCHEMA_VERSION: u32 = 8;
pub const MODULE_REGISTRY_MAGIC: u64 = u64::from_le_bytes(*b"MOLTMOD8");
pub const MODULE_REGISTRY_HEADER_BYTES: usize = 96;
pub const MODULE_REGISTRY_ROW_BYTES: usize = 56;

pub const MODULE_KIND_SOURCE: u8 = 0;
pub const MODULE_KIND_EXTENSION: u8 = 1;
pub const MODULE_KIND_ALIAS: u8 = 2;
pub const MODULE_KIND_NAMESPACE_PARENT: u8 = 3;
pub const MODULE_KIND_RUNTIME_BUILTIN: u8 = 4;
pub const MODULE_FLAG_HAS_BODY: u8 = 0x04;

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum RegistryKind {
    Source = MODULE_KIND_SOURCE,
    Extension = MODULE_KIND_EXTENSION,
    Alias = MODULE_KIND_ALIAS,
    NamespaceParent = MODULE_KIND_NAMESPACE_PARENT,
    RuntimeBuiltin = MODULE_KIND_RUNTIME_BUILTIN,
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

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("checked registry field"),
    )
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("checked registry field"),
    )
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
        let header = header
            .get(..MODULE_REGISTRY_HEADER_BYTES)
            .ok_or(RegistryLayoutError::TruncatedHeader)?;
        let magic = u64_at(header, 0);
        if magic != MODULE_REGISTRY_MAGIC {
            return Err(RegistryLayoutError::Magic(magic));
        }
        let schema = u32_at(header, 8);
        if schema != MODULE_REGISTRY_SCHEMA_VERSION {
            return Err(RegistryLayoutError::Schema(schema));
        }
        let count = u32_at(header, 12);
        let phf_buckets = u32_at(header, 88);
        if phf_buckets == 0 {
            return Err(RegistryLayoutError::NoHashBuckets);
        }
        let mut end = MODULE_REGISTRY_HEADER_BYTES;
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
        section(u64::from(count), MODULE_REGISTRY_ROW_BYTES, "row table")?;
        let phf_displacements = section(u64::from(phf_buckets), 8, "perfect hash displacements")?;
        let phf_slots = section(u64::from(count), 4, "perfect hash slots")?;
        let names = section(u64_at(header, 32), 1, "name table")?;
        let origins = section(u64_at(header, 40), 1, "origin table")?;
        let portions = section(u64_at(header, 48), 1, "portions table")?;
        let globals = section(u64_at(header, 56), 1, "globals table")?;
        Ok(Self {
            count,
            digest: header[16..32].try_into().expect("checked registry digest"),
            roots_fingerprint: u64_at(header, 64),
            manifest_fingerprint: u64_at(header, 72),
            phf_seed: u64_at(header, 80),
            phf_buckets,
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
        let image = RegistryImage {
            rows: &image[MODULE_REGISTRY_HEADER_BYTES..self.phf_displacements.start],
            names: &image[self.names.clone()],
            globals: &image[self.globals.clone()],
        };
        let mut previous = None;
        for id in 0..self.count {
            let name = image.name(id)?;
            if previous.is_some_and(|previous| previous >= name) {
                return Err(RegistryLayoutError::NameOrder(id));
            }
            previous = Some(name);
            image.global_names(id)?.validate(id)?;
        }
        Ok(image)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RegistryImage<'a> {
    rows: &'a [u8],
    names: &'a [u8],
    globals: &'a [u8],
}

impl<'a> RegistryImage<'a> {
    pub fn parse(image: &'a [u8]) -> Result<Self, RegistryLayoutError> {
        RegistryLayout::read(image)?.bind(image)
    }

    pub fn len(&self) -> usize {
        self.rows.len() / MODULE_REGISTRY_ROW_BYTES
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn row(&self, id: u32) -> Result<&'a [u8], RegistryLayoutError> {
        if (id as usize) >= self.len() {
            return Err(RegistryLayoutError::UnknownRow(id));
        }
        let start = (id as usize) * MODULE_REGISTRY_ROW_BYTES;
        Ok(&self.rows[start..start + MODULE_REGISTRY_ROW_BYTES])
    }

    fn span(
        table: &'a [u8],
        row: &[u8],
        offset: usize,
        id: u32,
        section: &'static str,
    ) -> Result<&'a [u8], RegistryLayoutError> {
        let start = u32_at(row, offset) as usize;
        let length = u32_at(row, offset + 4) as usize;
        table
            .get(start..)
            .and_then(|tail| tail.get(..length))
            .ok_or(RegistryLayoutError::RowSpan(id, section))
    }

    pub fn name_bytes(&self, id: u32) -> Result<&'a [u8], RegistryLayoutError> {
        Self::span(self.names, self.row(id)?, 0, id, "name")
    }

    pub fn name(&self, id: u32) -> Result<&'a str, RegistryLayoutError> {
        core::str::from_utf8(self.name_bytes(id)?).map_err(|_| RegistryLayoutError::InvalidName(id))
    }

    pub fn kind(&self, id: u32) -> Result<u8, RegistryLayoutError> {
        Ok(self.row(id)?[24])
    }

    pub fn has_body(&self, id: u32) -> Result<bool, RegistryLayoutError> {
        Ok(self.row(id)?[25] & MODULE_FLAG_HAS_BODY != 0)
    }

    pub fn global_names(&self, id: u32) -> Result<GlobalNames<'a>, RegistryLayoutError> {
        Self::span(self.globals, self.row(id)?, 48, id, "globals").map(GlobalNames)
    }
}

fn split_name(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, bytes) = bytes.split_at_checked(4)?;
    bytes.split_at_checked(u32::from_le_bytes(length.try_into().ok()?) as usize)
}

/// One canonical dense global slot layout. Iteration preserves the exact
/// indices consumed by the backend and runtime, without allocating strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalNames<'a>(&'a [u8]);

impl<'a> GlobalNames<'a> {
    fn validate(self, id: u32) -> Result<(), RegistryLayoutError> {
        let mut remaining = self.0;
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
            previous = Some(name);
            remaining = rest;
        }
        Ok(())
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

pub const MODULE_REGISTRY_ROW_INIT_PTR_OFFSET: usize = 8;
pub const MODULE_REGISTRY_PHF_BUCKET_SIZE: usize = 5;
