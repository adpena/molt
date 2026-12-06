use molt_artifact_publish::file_identity_facts;
use molt_lang_obj_model::{
    text_storage::{code_points, push_code_point},
    unicode::{CaseOperation, UnicodeData},
};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE,
};

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

fn map_case(unicode: &UnicodeData, value: &OsStr, operation: CaseOperation) -> OsString {
    let mut bytes = Vec::new();
    for unit in char::decode_utf16(value.encode_wide()) {
        let scalar = unit
            .map(u32::from)
            .unwrap_or_else(|error| u32::from(error.unpaired_surrogate()));
        push_code_point(&mut bytes, scalar);
    }
    let mapped = unicode.transform(&bytes, operation);
    let mut wide = Vec::new();
    for code in code_points(&mapped) {
        if code <= 0xffff {
            wide.push(code as u16);
        } else {
            wide.extend(
                char::from_u32(code)
                    .expect("admitted Unicode scalar")
                    .encode_utf16(&mut [0; 2])
                    .iter()
                    .copied(),
            );
        }
    }
    OsString::from_wide(&wide)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Identity(u64, u128);

fn identity(path: &Path) -> io::Result<Identity> {
    // The standard Windows opener admits long absolute paths. The metadata
    // flags hold the named final entry, including reparse points and directories.
    let file = OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let facts = file_identity_facts(&file)?;
    if facts.file_id == 0 {
        return Err(invalid(format!(
            "unavailable Windows entry identity: {}",
            path.display()
        )));
    }
    Ok(Identity(facts.volume_serial, facts.file_id))
}

struct Observation {
    requested: PathBuf,
    actual: PathBuf,
    identity: Identity,
}

impl Observation {
    fn revalidate(&self) -> io::Result<()> {
        if self.identity != identity(&self.requested)? || self.identity != identity(&self.actual)? {
            return Err(invalid(format!(
                "Windows lexical entry changed: {}",
                self.requested.display()
            )));
        }
        Ok(())
    }
}

struct Directory {
    entries: BTreeSet<OsString>,
    folded: BTreeMap<OsString, Vec<OsString>>,
}

impl Directory {
    fn read(path: &Path) -> io::Result<Self> {
        let entries = fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            entries,
            folded: BTreeMap::new(),
        })
    }

    fn select(
        &mut self,
        parent: &Path,
        name: &OsStr,
        before: Identity,
        unicode: &UnicodeData,
    ) -> io::Result<OsString> {
        if self.entries.contains(name) {
            return Ok(name.to_os_string());
        }
        let folded = map_case(unicode, name, CaseOperation::Fold);
        let candidates = self.folded.entry(folded.clone()).or_insert_with(|| {
            self.entries
                .iter()
                .filter(|entry| map_case(unicode, entry, CaseOperation::Fold) == folded)
                .cloned()
                .collect()
        });
        let mut matched = None;
        for candidate in candidates {
            if identity(&parent.join(&candidate))? == before
                && matched.replace(candidate.clone()).is_some()
            {
                return Err(invalid("Windows lexical entry spelling is ambiguous"));
            }
        }
        matched.ok_or_else(|| invalid("Windows lexical entry spelling is absent"))
    }
}

pub(crate) struct Batch {
    unicode: &'static UnicodeData,
    directories: BTreeMap<OsString, Directory>,
    entries: BTreeMap<OsString, Observation>,
    anchors: BTreeMap<OsString, Observation>,
    verbatim: Vec<Observation>,
}

impl Batch {
    pub(crate) fn new(version: (i64, i64)) -> io::Result<Self> {
        let unicode = UnicodeData::for_version(version)
            .ok_or_else(|| invalid("unsupported host Python Unicode version"))?;
        Ok(Self {
            unicode,
            directories: BTreeMap::new(),
            entries: BTreeMap::new(),
            anchors: BTreeMap::new(),
            verbatim: Vec::new(),
        })
    }

    fn anchor(&mut self, requested: PathBuf) -> io::Result<PathBuf> {
        let actual = PathBuf::from(map_case(
            self.unicode,
            requested.as_os_str(),
            CaseOperation::Lower,
        ));
        if let Entry::Vacant(place) = self.anchors.entry(requested.as_os_str().to_os_string()) {
            let observation = Observation {
                identity: identity(&requested)?,
                requested,
                actual: actual.clone(),
            };
            observation.revalidate()?;
            place.insert(observation);
        }
        Ok(actual)
    }

    fn entry(&mut self, parent: &Path, name: &OsStr) -> io::Result<PathBuf> {
        let requested = parent.join(name);
        if let Some(previous) = self.entries.get(requested.as_os_str()) {
            return Ok(previous.actual.clone());
        }
        let before = identity(&requested)?;
        let directory = directory(&mut self.directories, parent)?;
        let actual = parent.join(directory.select(parent, name, before, self.unicode)?);
        let key = requested.as_os_str().to_os_string();
        let observation = Observation {
            requested,
            actual: actual.clone(),
            identity: before,
        };
        observation.revalidate()?;
        self.entries.insert(key, observation);
        Ok(actual)
    }

    pub(crate) fn lexical(&mut self, requested: &Path) -> io::Result<PathBuf> {
        let projected = verbatim_projection(requested)?;
        let path = projected.as_deref().unwrap_or(requested);
        let mut components = path.components();
        let Some(Component::Prefix(prefix)) = components.next() else {
            return Err(invalid(
                "Windows path custody requires an absolute coordinate",
            ));
        };
        if components.next() != Some(Component::RootDir) || !path.is_absolute() {
            return Err(invalid(
                "Windows path custody requires an absolute coordinate",
            ));
        }
        let mut anchor = prefix.as_os_str().to_os_string();
        anchor.push("\\");
        let before = projected
            .as_ref()
            .map(|_| identity(requested))
            .transpose()?;
        if let Some(before) = before
            && before != identity(path)?
        {
            return Err(invalid("Windows prefix projection changed its entry"));
        }
        let mut selected = self.anchor(PathBuf::from(anchor))?;
        for component in components {
            let Component::Normal(name) = component else {
                return Err(invalid("unsupported traversal in Windows proof path"));
            };
            selected = self.entry(&selected, name)?;
        }
        if let Some(before) = before {
            let observation = Observation {
                requested: requested.to_path_buf(),
                actual: selected.clone(),
                identity: before,
            };
            observation.revalidate()?;
            self.verbatim.push(observation);
        }
        Ok(selected)
    }

    pub(crate) fn event(&mut self, requested: &Path) -> io::Result<PathBuf> {
        let mut path = requested;
        let mut suffix = Vec::new();
        loop {
            match self.lexical(path) {
                Ok(mut selected) => {
                    selected.extend(suffix.into_iter().rev());
                    return Ok(selected);
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    let name = path.file_name().ok_or(error)?;
                    if name.encode_wide().any(|unit| unit == u16::from(b'~')) {
                        return Err(invalid("vanished Windows watch event may be a short name"));
                    }
                    suffix.push(name);
                    path = path
                        .parent()
                        .ok_or_else(|| invalid("Windows watch event has no custody key"))?;
                }
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        let mut directories = BTreeMap::new();
        for observation in self.entries.values() {
            observation.revalidate()?;
            let parent = observation
                .requested
                .parent()
                .expect("selected entry has parent");
            let name = observation
                .requested
                .file_name()
                .expect("selected entry has name");
            let current = directory(&mut directories, parent)?.select(
                parent,
                name,
                observation.identity,
                self.unicode,
            )?;
            if Some(current.as_os_str()) != observation.actual.file_name() {
                return Err(invalid(
                    "Windows lexical entry spelling changed during lookup",
                ));
            }
        }
        for observation in self.anchors.values().chain(&self.verbatim) {
            observation.revalidate()?;
        }
        Ok(())
    }
}

fn directory<'a>(
    owners: &'a mut BTreeMap<OsString, Directory>,
    parent: &Path,
) -> io::Result<&'a mut Directory> {
    match owners.entry(parent.as_os_str().to_os_string()) {
        Entry::Occupied(existing) => Ok(existing.into_mut()),
        Entry::Vacant(slot) => Ok(slot.insert(Directory::read(parent)?)),
    }
}

fn verbatim_projection(path: &Path) -> io::Result<Option<PathBuf>> {
    let units: Vec<u16> = path.as_os_str().encode_wide().collect();
    let prefix: Vec<u16> = "\\\\?\\".encode_utf16().collect();
    let Some(tail) = units.strip_prefix(prefix.as_slice()) else {
        return Ok(None);
    };
    if tail.split(|unit| *unit == u16::from(b'\\')).any(|part| {
        part.last()
            .is_some_and(|unit| *unit == u16::from(b'.') || *unit == u16::from(b' '))
    }) {
        return Err(invalid(
            "unsupported verbatim trailing-dot or space component",
        ));
    }
    let supported = match path.components().next() {
        Some(Component::Prefix(prefix)) => prefix.kind(),
        _ => return Err(invalid("invalid Windows verbatim coordinate")),
    };
    let ordinary = match supported {
        std::path::Prefix::VerbatimDisk(_) => OsString::from_wide(tail),
        std::path::Prefix::VerbatimUNC(_, _) if tail.len() >= 4 => {
            let mut ordinary = OsString::from("\\\\");
            ordinary.push(OsString::from_wide(&tail[4..]));
            ordinary
        }
        _ => {
            return Err(invalid(
                "Windows path custody requires a drive or UNC coordinate",
            ));
        }
    };
    Ok(Some(PathBuf::from(ordinary)))
}
