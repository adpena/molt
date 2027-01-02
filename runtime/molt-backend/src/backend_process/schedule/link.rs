//! The link of one program, and what the linker read.

use molt_source_capture::host;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use molt_build_record::writer::{Found, Reads, Unrecorded, generation};
use molt_codegen_abi::MODULE_SOURCE_DIGESTS_SYMBOL;
use molt_ir::content_digest::{CompilationCacheKey, bytes_to_lower_hex};
use object::write::{MachOBuildVersion, Object, StandardSection, Symbol, SymbolSection};
use object::{BinaryFormat, Object as _, SectionKind, SymbolFlags, SymbolKind, SymbolScope};
use serde::Deserialize;

use super::{Library, Link, Staged, finished};

/// Where the linker writes the files that it read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadList {
    /// The argument that stands for the list of one build.
    path: String,
    format: ReadFormat,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ReadFormat {
    /// One rule of Make: `--dependency-file` of the ELF linkers.
    Make,
    /// A byte that says what the path is, the path and a zero:
    /// `-dependency_info` of the Mach-O linkers.
    Darwin,
}

impl ReadFormat {
    /// Each path that the linker looked for, and if it found a file.
    fn parse(self, list: &[u8]) -> io::Result<Vec<(PathBuf, bool)>> {
        let rows = match self {
            Self::Make => make_inputs(list)
                .into_iter()
                .map(|path| (path, true))
                .collect(),
            Self::Darwin => list
                .split(|&byte| byte == 0)
                // The first record names the linker's version, and its kind is
                // also a zero.
                .skip(2)
                .filter_map(|row| match row.split_first()? {
                    (0x10, path) => Some((path.to_vec(), true)),
                    (0x11, path) => Some((path.to_vec(), false)),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        };
        rows.into_iter()
            .map(|(path, found)| Ok((host_path(path)?, found)))
            .collect()
    }
}

#[cfg(unix)]
fn host_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    Ok(std::ffi::OsString::from_vec(bytes).into())
}

#[cfg(not(unix))]
fn host_path(bytes: Vec<u8>) -> io::Result<PathBuf> {
    String::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(io::Error::other)
}

/// The prerequisites of the first rule. A backslash hides a space, a `#` and a
/// backslash before one of them, and it joins two lines. `$$` is one `$`.
fn make_inputs(list: &[u8]) -> Vec<Vec<u8>> {
    let mut words = vec![Vec::new()];
    let mut bytes = list.iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        let word = words.last_mut().expect("one word is open");
        match (byte, bytes.peek()) {
            (b'\\', Some(b'\n')) => {
                bytes.next();
                words.push(Vec::new());
            }
            (b'\\', Some(&next @ (b' ' | b'#' | b'\\'))) | (b'$', Some(&next @ b'$')) => {
                bytes.next();
                word.push(next);
            }
            (b' ', _) => words.push(Vec::new()),
            (b'\n', _) => break,
            _ => word.push(byte),
        }
    }
    words.retain(|word| !word.is_empty());
    // The target, which ends with the colon of the rule.
    let target = words.iter().position(|word| word.ends_with(b":"));
    words.split_off(target.map_or(words.len(), |target| target + 1))
}

impl Link {
    /// Every input of one link, by content.
    pub(super) fn fingerprint(
        &self,
        object_sha256: &str,
        source_digests: &[u8],
        library: Option<&Library>,
    ) -> String {
        let mut key = CompilationCacheKey::new(b"molt-program-link-v1");
        key.field(b"link", self.sha256.as_bytes());
        key.field(b"object", object_sha256.as_bytes());
        key.field(b"source_digests", source_digests);
        if let Some(library) = library {
            key.field(b"library", library.content.sha256.as_bytes());
        }
        bytes_to_lower_hex(&key.finish_bytes())
    }

    /// The source digests are an object of their own after the program's. The
    /// library comes next, for the program asks for its members, and before the
    /// runtime, which they ask for theirs. `reads` takes each file that the
    /// linker read.
    pub(super) fn run(
        &self,
        program: &Staged,
        source_digests: &[u8],
        library: Option<&Library>,
        reads: &mut Reads,
    ) -> io::Result<()> {
        let object = program.object();
        let digests = program.directory.path().join("source_digests.o");
        std::fs::write(
            &digests,
            source_digests_object(&host::read(&object).required(&object)?, source_digests)?,
        )?;
        let list = program.directory.path().join("reads");
        let before: BTreeMap<_, _> = self
            .command
            .iter()
            // An option and its path can be one argument.
            .filter_map(|argument| Some(Path::new(&argument[argument.find('/')?..])))
            .filter_map(|path| Some((path, generation(path)?)))
            .collect();
        let mut arguments = self.command.iter().flat_map(|argument| {
            let is_object = *argument == self.object;
            let (argument, library) = if is_object {
                (object.as_os_str(), library)
            } else if *argument == self.executable {
                (program.file.as_os_str(), None)
            } else if self
                .reads
                .as_ref()
                .is_some_and(|reads| reads.path == *argument)
            {
                (list.as_os_str(), None)
            } else {
                (argument.as_ref(), None)
            };
            [argument]
                .into_iter()
                .chain(is_object.then_some(digests.as_os_str()))
                .chain(library.map(|library| library.archive.as_os_str()))
        });
        let linker = arguments
            .next()
            .ok_or_else(|| io::Error::other("the toolchain receipt has no link command"))?;
        let mut command = Command::new(linker);
        let result = command.args(arguments).stdin(Stdio::null()).output()?;
        finished("the linker", &result)?;
        // The linker opened the archive by its path, and a maker can replace it.
        if let Some(library) = library
            && !library.has_its_archive()?
        {
            return Err(io::Error::other("the library changed before its link"));
        }
        for tool in &self.tools {
            reads.tool_file(tool, None);
        }
        let Some(format) = self.reads.as_ref().map(|reads| reads.format) else {
            reads.refuse(Unrecorded::Linker);
            return Ok(());
        };
        let rows = format.parse(&host::read(&list).required(&list)?)?;
        // The linker can spell a directory in another way than this build does.
        let made = host::physical(&object).required(&object)?;
        let digests = host::physical(&digests).required(&digests)?;
        let archive = library
            .map(|library| host::physical(&library.archive).required(&library.archive))
            .transpose()?;
        let mut has_object = false;
        for (path, found) in rows {
            let path = std::path::absolute(path)?;
            if !found {
                reads.lookup(&path, false, Found::Absent);
                continue;
            }
            let physical = host::physical(&path).required(&path)?;
            if physical == made {
                has_object = true;
            } else if physical != digests && Some(&physical) != archive.as_ref() {
                // The two objects and the library are what this compiler makes
                // from inputs that the record has.
                reads.tool_file(&path, before.get(path.as_path()));
            }
        }
        if !has_object {
            return Err(io::Error::other(
                "the linker's list of the files that it read lacks the program's object",
            ));
        }
        Ok(())
    }
}

/// An object for the target of `program` that defines the source digests.
fn source_digests_object(program: &[u8], digests: &[u8]) -> io::Result<Vec<u8>> {
    let program = object::File::parse(program).map_err(io::Error::other)?;
    let mut made = Object::new(
        program.format(),
        program.architecture(),
        program.endianness(),
    );
    made.set_sub_architecture(program.sub_architecture());
    if let object::File::MachO64(program) = &program
        && let Some((built, _)) = program.build_version().map_err(io::Error::other)?
    {
        let endian = program.endian();
        let mut version = MachOBuildVersion::default();
        version.platform = built.platform.get(endian);
        version.minos = built.minos.get(endian);
        version.sdk = built.sdk.get(endian);
        made.set_macho_build_version(version);
    }
    if program.format() == BinaryFormat::Elf {
        // An object without this section asks for a stack that can execute.
        let name = b".note.GNU-stack".to_vec();
        made.add_section(Vec::new(), name, SectionKind::Other);
    }
    let section = made.section_id(StandardSection::ReadOnlyData);
    let symbol = made.add_symbol(Symbol {
        name: MODULE_SOURCE_DIGESTS_SYMBOL.as_bytes().to_vec(),
        value: 0,
        size: 0,
        kind: SymbolKind::Data,
        scope: SymbolScope::Linkage,
        weak: false,
        section: SymbolSection::Undefined,
        flags: SymbolFlags::None,
    });
    made.add_symbol_data(symbol, section, digests, 1);
    made.write().map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The linker opens the archive by its path, so only a check after it can say
    /// that the program has the archive of its facts.
    /// Two writes can have one time stamp, so the script writes another size.
    #[cfg(unix)]
    #[test]
    fn an_archive_that_changes_during_the_link_makes_no_program() {
        use object::{Architecture, Endianness};
        let directory = tempfile::tempdir().unwrap();
        let archive = directory.path().join("library.a");
        let run = |script: &str| {
            std::fs::write(&archive, b"members").unwrap();
            let library = Library::of_archive(&archive, [1; 32]);
            let program = Staged::beside(directory.path().join("program")).unwrap();
            let object = Object::new(BinaryFormat::Elf, Architecture::Aarch64, Endianness::Little);
            std::fs::write(program.object(), object.write().unwrap()).unwrap();
            // The arguments of the script are the object, the digests and the archive.
            let link = Link {
                command: ["/bin/sh", "-c", script, "OBJECT"].map(String::from).into(),
                object: "OBJECT".to_owned(),
                executable: "EXECUTABLE".to_owned(),
                reads: None,
                tools: Vec::new(),
                sha256: String::new(),
                hides_source_lines: false,
            };
            link.run(&program, &[], Some(&library), &mut Reads::default())
        };
        run("test -f \"$2\"").unwrap();
        let error = run("printf other-members > \"$2\"")
            .unwrap_err()
            .to_string();
        assert_eq!(error, "the library changed before its link");
    }

    /// The lists that `ld.lld` 23.1.7 and Apple `ld` 1267 wrote.
    #[test]
    fn a_list_gives_the_files_that_the_linker_read() {
        let make = b"out: \\\n a\\ b/m\\#.o \\\n a.a\n\na\\ b/m\\#.o:\n\na.a:\n";
        let darwin = b"\0ld-1267\n\0\x10/lib/a.tbd\0\x11/no/b.tbd\0\x40/out\0";
        let rows = |format: ReadFormat, list: &[u8]| {
            let rows = format.parse(list).unwrap().into_iter();
            rows.map(|(path, found)| (path.to_str().unwrap().to_owned(), found))
                .collect::<Vec<_>>()
        };
        let row = |path: &str, found| (path.to_owned(), found);
        assert_eq!(
            rows(ReadFormat::Make, make),
            [row("a b/m#.o", true), row("a.a", true)]
        );
        assert_eq!(
            rows(ReadFormat::Darwin, darwin),
            [row("/lib/a.tbd", true), row("/no/b.tbd", false)]
        );
    }
}
