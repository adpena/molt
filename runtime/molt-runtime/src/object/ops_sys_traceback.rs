use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::exceptions::{
    ExceptionFieldSlot, ExceptionStorage, ExceptionValue, exception_class, exception_field,
    exception_is_instance,
};
use crate::builtins::type_names::object_type_name;
use crate::object::ops_format::{format_obj_str_bytes, string_obj_bytes};
use num_bigint::Sign;
use rustpython_parser::ast::Ranged;
use rustpython_parser::{Mode as ParseMode, ast as pyast, parse as parse_python};
use std::collections::HashSet;

const TRACEBACK_HEADER: &[u8] = b"Traceback (most recent call last):\n";

pub(crate) fn traceback_limit_from_bits(
    _py: &PyToken<'_>,
    limit_bits: u64,
) -> Result<Option<usize>, u64> {
    let obj = obj_from_bits(limit_bits);
    if obj.is_none() {
        return Ok(None);
    }
    let Some(limit) = to_i64(obj) else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "limit must be an integer",
        ));
    };
    if limit < 0 {
        return Ok(Some(0));
    }
    Ok(Some(limit as usize))
}

/// Attribute dispatch owns representation and descriptor behavior for both
/// managed and native traceback/frame objects. Each result stays owned across
/// later lookups, which may call Python and replace neighboring fields.
fn traceback_attribute<'a, 'py>(
    py: &'a PyToken<'py>,
    value: u64,
    name: u64,
) -> Result<Option<ExceptionValue<'a, 'py>>, ()> {
    let Some(ptr) = obj_from_bits(value).as_ptr() else {
        return Ok(None);
    };
    crate::builtins::attr::lookup_attribute(py, MoltObject::from_ptr(ptr).bits(), name)
        .into_result()
        .map(|value| value.map(|bits| ExceptionValue::adopt(py, bits)))
}

/// Set (`Some`) or delete (`None`) a field of a traceback, as CPython's
/// traceback type does (`Objects/traceback.c`): `tb_next` takes None or a
/// traceback that does not lead back to this one and cannot be deleted;
/// `tb_frame`, `tb_lasti` and `tb_lineno` are read-only. `Ok(false)` means
/// `name` is not a traceback field.
pub(crate) fn traceback_mutate_field(
    py: &PyToken<'_>,
    tb_ptr: *mut u8,
    name: Option<crate::NameId>,
    value: Option<u64>,
) -> Result<bool, ()> {
    match name {
        Some(crate::NameId::TbFrame | crate::NameId::TbLasti) => {
            raise_exception::<()>(py, BuiltinExc::AttributeError, "readonly attribute");
            return Err(());
        }
        Some(crate::NameId::TbLineno) => {
            raise_exception::<()>(
                py,
                BuiltinExc::AttributeError,
                "attribute 'tb_lineno' of 'traceback' objects is not writable",
            );
            return Err(());
        }
        Some(crate::NameId::TbNext) => {}
        _ => return Ok(false),
    }
    let Some(next) = value else {
        raise_exception::<()>(py, BuiltinExc::TypeError, "can't delete tb_next attribute");
        return Err(());
    };
    let self_bits = MoltObject::from_ptr(tb_ptr).bits();
    let projection = molt_cpython_abi::bridge::GLOBAL_BRIDGE
        .prepare_traceback_next(self_bits, next)
        .ok_or(())?;
    let retired = traceback_store_next(py, tb_ptr, next)?;
    projection.publish();
    drop(retired);
    Ok(true)
}

pub(crate) fn traceback_store_next<'a, 'py>(
    py: &'a PyToken<'py>,
    tb_ptr: *mut u8,
    next: u64,
) -> Result<crate::object::ops::DetachedDictReferences<'a, 'py>, ()> {
    let traceback_type = crate::builtins::classes::builtin_classes(py).traceback;
    if !obj_from_bits(next).is_none()
        && !unsafe { crate::object::class_layout::is_real_instance(py, next, traceback_type) }
    {
        let message = format!(
            "expected traceback object, got '{}'",
            object_type_name(py, TypeNameForm::TpName, next)
        );
        raise_exception::<()>(py, BuiltinExc::TypeError, &message);
        return Err(());
    }
    let self_bits = MoltObject::from_ptr(tb_ptr).bits();
    let next_name = crate::NameId::TbNext.bits(py);
    if next_name == 0 {
        return Err(());
    }
    let mut cursor = ExceptionValue::pin(py, next);
    while !obj_from_bits(cursor.bits()).is_none() {
        if cursor.bits() == self_bits {
            raise_exception::<()>(py, BuiltinExc::ValueError, "traceback loop detected");
            return Err(());
        }
        let Some(following) = traceback_attribute(py, cursor.bits(), next_name)? else {
            break;
        };
        cursor = following;
    }
    let dict_bits = unsafe { instance_dict_bits(tb_ptr) };
    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
        raise_exception::<()>(py, BuiltinExc::AttributeError, "readonly attribute");
        return Err(());
    };
    unsafe { crate::object::ops::dict_set_deferred(py, dict_ptr, next_name, next) }
}

pub(crate) type TracebackFrameInfo = (Vec<u8>, i64, Vec<u8>);

fn traceback_frame_info(py: &PyToken<'_>, frame: u64) -> Result<Option<TracebackFrameInfo>, ()> {
    let code_name = crate::NameId::FCode.bits(py);
    let line_name = crate::NameId::FLineno.bits(py);
    let code = traceback_attribute(py, frame, code_name)?;
    let line = traceback_attribute(py, frame, line_name)?;
    if code.is_none() && line.is_none() {
        return Ok(None);
    }
    let lineno = line
        .as_ref()
        .and_then(|value| to_i64(obj_from_bits(value.bits())))
        .unwrap_or(0);
    let mut filename = b"<unknown>".to_vec();
    let mut function = b"<module>".to_vec();
    if let Some(code) = code {
        let filename_name =
            ExceptionValue::adopt(py, crate::NameId::CoFilename.owned_bits(py).ok_or(())?);
        let function_name =
            ExceptionValue::adopt(py, crate::NameId::CoName.owned_bits(py).ok_or(())?);
        let file = traceback_attribute(py, code.bits(), filename_name.bits())?;
        let name = traceback_attribute(py, code.bits(), function_name.bits())?;
        if let Some(file) = file.and_then(|value| string_obj_bytes(obj_from_bits(value.bits()))) {
            filename = file;
        }
        if let Some(name) = name.and_then(|value| string_obj_bytes(obj_from_bits(value.bits())))
            && !name.is_empty()
        {
            function = name;
        }
    }
    Ok(Some((filename, lineno, function)))
}

pub(crate) fn traceback_frames(
    py: &PyToken<'_>,
    tb_bits: u64,
    limit: Option<usize>,
) -> Vec<TracebackFrameInfo> {
    let frame_name = crate::NameId::TbFrame.bits(py);
    let line_name = crate::NameId::TbLineno.bits(py);
    let next_name = crate::NameId::TbNext.bits(py);
    let mut out = Vec::new();
    let mut current = ExceptionValue::pin(py, tb_bits);
    let mut seen = HashSet::new();
    let mut owners = Vec::new();
    while !obj_from_bits(current.bits()).is_none() {
        if limit.is_some_and(|max| out.len() >= max) || !seen.insert(current.bits()) {
            break;
        }
        let Some(frame) = (match traceback_attribute(py, current.bits(), frame_name) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        }) else {
            break;
        };
        let line = match traceback_attribute(py, current.bits(), line_name) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        };
        let next = match traceback_attribute(py, current.bits(), next_name) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        };
        let info = match traceback_frame_info(py, frame.bits()) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        };
        let (filename, frame_line, name) =
            info.unwrap_or_else(|| (b"<unknown>".to_vec(), 0, b"<module>".to_vec()));
        let lineno = line
            .as_ref()
            .and_then(|value| to_i64(obj_from_bits(value.bits())))
            .filter(|line| *line > 0)
            .unwrap_or(frame_line);
        out.push((filename, lineno, name));
        let Some(next) = next else {
            break;
        };
        owners.push(current);
        current = next;
    }
    out
}

/// What one read of a source file gave. The bytes are those that the digest
/// covers, so the answer and a shown line come from one version of the file.
#[derive(Debug, PartialEq, Eq)]
enum SourceRead {
    /// The bytes that the build compiled. They need no grant.
    /// `text_is_bytes`: the build read them as themselves in UTF-8.
    Same {
        bytes: Vec<u8>,
        text_is_bytes: bool,
    },
    /// Other bytes than the build compiled, with the grant.
    Differs(Vec<u8>),
    /// The build recorded no digest for the path, with the grant.
    Unknown(Vec<u8>),
    /// Other bytes than the build compiled, and no grant to show them.
    DiffersWithoutGrant,
    /// Neither a digest nor a grant: the file was not opened.
    NotAllowed,
    Absent,
    /// A directory, a FIFO or a device.
    NotRegular,
    ReadFailed,
    NoMemory,
}

/// Read `path` once, by the route of `os.stat`. A mounted path needs the grants
/// of its mount in each case, and a miss there never reaches the host. No
/// Python exception is left behind. The GIL is free while the file system
/// works, and no other lock is held then.
fn read_source(py: &PyToken<'_>, path: &str) -> SourceRead {
    use sha2::{Digest, Sha256};
    let digest = crate::builtins::module_table::module_registry()
        .and_then(|registry| registry.source_digest(path));
    let audit = |capability, allowed| {
        audit_capability_decision(
            "traceback.source_line",
            capability,
            AuditArgs::Path(path.to_string()),
            allowed,
        );
    };
    let Ok(route) = crate::builtins::io::selected_vfs_route(py, std::path::Path::new(path)) else {
        clear_exception(py);
        return SourceRead::ReadFailed;
    };
    let granted = has_capability(py, crate::CapabilityId::FsRead);
    if granted || digest.is_none() || route.is_some() {
        audit(crate::CapabilityId::FsRead.as_str(), granted);
        if !granted {
            return SourceRead::NotAllowed;
        }
    }
    let mounted = match route {
        Some((prefix, backend, path)) => {
            let Ok(mount) = crate::vfs::caps::mount_requirements(&prefix, true, false) else {
                return SourceRead::ReadFailed;
            };
            for capability in mount.capabilities().map(|capability| capability.token()) {
                let granted = crate::async_rt::channels::has_named_capability(py, capability);
                audit(capability, granted);
                if !granted {
                    return SourceRead::ReadFailed;
                }
            }
            Some((backend, path))
        }
        None => None,
    };
    let suspended = crate::concurrency::gil::GilReleaseGuard::suspend();
    let read = match &mounted {
        Some((backend, path)) => read_mounted_source(&**backend, path),
        None => read_host_source(path),
    };
    let read = read.map_or_else(
        |refused| refused,
        |bytes| match digest {
            None => SourceRead::Unknown(bytes),
            Some(digest) if Sha256::digest(&bytes).as_slice() == digest.sha256 => {
                SourceRead::Same {
                    bytes,
                    text_is_bytes: digest.text_is_bytes != 0,
                }
            }
            Some(_) if granted => SourceRead::Differs(bytes),
            Some(_) => SourceRead::DiffersWithoutGrant,
        },
    );
    drop(suspended);
    if !granted {
        audit("compiled-source", matches!(read, SourceRead::Same { .. }));
    }
    read
}

fn read_mounted_source(
    backend: &dyn crate::vfs::VfsBackend,
    path: &str,
) -> Result<Vec<u8>, SourceRead> {
    use crate::vfs::VfsError;
    match backend.stat(path) {
        Ok(stat) if !stat.is_file => Err(SourceRead::NotRegular),
        Ok(_) => backend.open_read(path).map_err(|_| SourceRead::ReadFailed),
        Err(VfsError::NotFound) => Err(SourceRead::Absent),
        Err(_) => Err(SourceRead::ReadFailed),
    }
}

fn read_host_source(path: &str) -> Result<Vec<u8>, SourceRead> {
    use std::io::{ErrorKind, Read};
    let refused = |error: std::io::Error| match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => SourceRead::Absent,
        ErrorKind::OutOfMemory => SourceRead::NoMemory,
        _ => SourceRead::ReadFailed,
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // A FIFO with no writer would stop a blocking open.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    #[cfg(not(unix))]
    if !std::fs::metadata(path).map_err(refused)?.is_file() {
        return Err(SourceRead::NotRegular);
    }
    let mut file = options.open(path).map_err(refused)?;
    let metadata = file.metadata().map_err(refused)?;
    if !metadata.is_file() {
        return Err(SourceRead::NotRegular);
    }
    let mut bytes = Vec::new();
    usize::try_from(metadata.len())
        .ok()
        .and_then(|size| bytes.try_reserve_exact(size).ok())
        .ok_or(SourceRead::NoMemory)?;
    // It starts an interrupted read again.
    file.read_to_end(&mut bytes).map_err(refused)?;
    Ok(bytes)
}

/// The text of a source file by the encoding that it declares: the shared source
/// decoder, or the codec registry for a codec outside its table. That lookup can
/// run Python, as it does in CPython. A codec that the program does not have
/// gives no text. No Python exception is left behind.
fn decode_declared(py: &PyToken<'_>, mut bytes: Vec<u8>) -> Option<String> {
    use molt_stdlib_text::tokenize::{decode_source, detect_source_encoding};
    match decode_source(&mut bytes) {
        Ok((text, _)) => return Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {}
        Err(_) => return None,
    }
    let mut lines = bytes.split_inclusive(|byte| *byte == b'\n');
    let declared = detect_source_encoding(
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    );
    let mut text = None;
    crate::builtins::exceptions::with_saved_raised_exception(py, || {
        let own = |ptr: *mut u8| {
            (!ptr.is_null()).then(|| ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits()))
        };
        let data = own(alloc_bytes(py, &bytes));
        let encoding = own(alloc_string(py, declared.encoding.as_bytes()));
        if let (Some(data), Some(encoding)) = (data, encoding) {
            let decoded = ExceptionValue::adopt(
                py,
                crate::object::ops_bytes::molt_bytes_decode_attached_body(
                    py,
                    data.bits(),
                    encoding.bits(),
                    missing_bits(py),
                ),
            );
            text = string_obj_bytes(obj_from_bits(decoded.bits()))
                .and_then(|text| String::from_utf8(text).ok());
        }
        if exception_pending(py) {
            clear_exception(py);
        }
        true
    });
    text
}

/// The lines of a source text without their ends: `\n`, `\r\n` and a lone `\r`
/// end a line, and nothing else does.
fn source_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.find(['\n', '\r']).unwrap_or(rest.len());
        let (line, tail) = rest.split_at(end);
        rest = tail
            .strip_prefix("\r\n")
            .or_else(|| tail.get(1..))
            .unwrap_or_default();
        Some(line)
    })
}

/// The source files of one print, each read once. The print makes the map, hands
/// it to each frame, chained exceptions included, and drops it at its end: the
/// answer about a file holds for one print only.
#[derive(Default)]
pub(crate) struct PrintedSources {
    /// The decoded text at each path, or `None` when the print shows no line.
    files: HashMap<String, Option<String>>,
    /// The first file whose bytes are not those that the build compiled.
    changed: Option<String>,
}

impl PrintedSources {
    fn text(&mut self, py: &PyToken<'_>, path: &str) -> Option<&str> {
        if !self.files.contains_key(path) {
            let read = read_source(py, path);
            if self.changed.is_none()
                && matches!(
                    read,
                    SourceRead::Differs(_) | SourceRead::DiffersWithoutGrant
                )
            {
                self.changed = Some(path.to_string());
            }
            let text = match read {
                SourceRead::Same {
                    bytes,
                    text_is_bytes: true,
                } => String::from_utf8(bytes).ok(),
                SourceRead::Same { bytes, .. }
                | SourceRead::Differs(bytes)
                | SourceRead::Unknown(bytes) => decode_declared(py, bytes),
                SourceRead::DiffersWithoutGrant
                | SourceRead::NotAllowed
                | SourceRead::Absent
                | SourceRead::NotRegular
                | SourceRead::ReadFailed
                | SourceRead::NoMemory => None,
            };
            self.files.insert(path.to_string(), text);
        }
        self.files[path].as_deref()
    }

    /// Hand `text` to a writer of `sys.stderr`, behind the notice of a changed
    /// file, once in each process. `write` says whether the stream took it. A
    /// refused text gives the notice back, so the first print that a stream takes
    /// carries it.
    pub(crate) fn write_behind_notice(
        &self,
        py: &PyToken<'_>,
        text: &[u8],
        write: impl FnOnce(&[u8]) -> bool,
    ) -> bool {
        let state = &runtime_state(py).exceptions;
        let Some(path) = self
            .changed
            .as_deref()
            .filter(|_| state.claim_source_notice())
        else {
            return write(text);
        };
        let mut behind =
            format!("molt: {path} is not the file that this program was built from\n").into_bytes();
        behind.extend_from_slice(text);
        let written = write(&behind);
        if !written {
            state.release_source_notice();
        }
        written
    }

    pub(crate) fn line(&mut self, py: &PyToken<'_>, filename: &[u8], lineno: i64) -> Vec<u8> {
        self.span(py, filename, lineno, lineno)
    }

    fn span(&mut self, py: &PyToken<'_>, filename: &[u8], lineno: i64, end_lineno: i64) -> Vec<u8> {
        let Some(first) = lineno
            .checked_sub(1)
            .and_then(|index| usize::try_from(index).ok())
        else {
            return Vec::new();
        };
        let Some(text) = std::str::from_utf8(filename)
            .ok()
            .and_then(|path| self.text(py, path))
        else {
            return Vec::new();
        };
        let full_span = runtime_target_at_least(py, 3, 13);
        let count = if full_span {
            usize::try_from(end_lineno.saturating_sub(lineno)).unwrap_or(0) + 1
        } else {
            1
        };
        let mut source = String::new();
        for line in source_lines(text).skip(first).take(count) {
            // 3.12 observes the raw linecache line, including its normalized EOF
            // newline. 3.13+ FrameSummary._set_lines strips each captured source
            // line before joining the span. Explicitly supplied lines bypass this.
            source.push_str(if full_span { line.trim_end() } else { line });
            source.push('\n');
        }
        source.into_bytes()
    }
}

fn traceback_chars(bytes: &[u8]) -> impl Iterator<Item = u32> + '_ {
    molt_obj_model::text_storage::code_points(bytes)
}

fn traceback_whitespace(data: &molt_obj_model::unicode::UnicodeData, code: u32) -> bool {
    data.is_space(code)
}

fn traceback_trim<'a>(data: &molt_obj_model::unicode::UnicodeData, bytes: &'a [u8]) -> &'a [u8] {
    let mut start = 0;
    let mut end = bytes.len();
    while start < end {
        let (next, code) = molt_obj_model::text_storage::step(bytes, start, false).unwrap();
        if !traceback_whitespace(data, code) {
            break;
        }
        start = next;
    }
    while end > start {
        let (previous, code) = molt_obj_model::text_storage::step(bytes, end, true).unwrap();
        if !traceback_whitespace(data, code) {
            break;
        }
        end = previous;
    }
    &bytes[start..end]
}

fn traceback_slice(bytes: &[u8], start: usize, end: usize) -> &[u8] {
    let mut byte_start = 0;
    let mut byte_end = 0;
    let mut cursor = 0;
    let mut index = 0;
    while let Some((next, _)) = molt_obj_model::text_storage::step(bytes, cursor, false) {
        if index < start {
            byte_start = next;
        }
        if index < end {
            byte_end = next;
        }
        cursor = next;
        index += 1;
    }
    &bytes[byte_start..byte_end.max(byte_start)]
}

fn traceback_text_lines(bytes: &[u8]) -> Vec<&[u8]> {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(|line| {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            line.strip_suffix(b"\r").unwrap_or(line)
        })
        .collect()
}

fn traceback_display_width(line: impl AsRef<[u8]>, offset: usize, target: (i64, i64)) -> usize {
    let line = line.as_ref();
    if line.is_ascii() {
        return offset;
    }
    let data = molt_obj_model::unicode::UnicodeData::for_version(target)
        .expect("unsupported target Python Unicode facts");
    traceback_chars(line)
        .take(offset)
        .map(|code| match data.east_asian_width(code) {
            "W" | "F" => 2,
            _ => 1,
        })
        .sum()
}

/// Return the CPython caret anchor as character offsets in the selected source
/// segment. AST ranges and lexer token ranges are UTF-8 byte offsets.
fn traceback_caret_anchor(
    data: &molt_obj_model::unicode::UnicodeData,
    segment: &str,
    include_calls: bool,
) -> Option<(usize, usize)> {
    let wrapped = if include_calls {
        format!("(\n{segment}\n)")
    } else {
        segment.to_owned()
    };
    let pyast::Mod::Module(module) =
        parse_python(&wrapped, ParseMode::Module, "<traceback>").ok()?
    else {
        return None;
    };
    let [pyast::Stmt::Expr(statement)] = module.body.as_slice() else {
        return None;
    };
    let expression = statement.value.as_ref();
    let chars: Vec<char> = segment.chars().collect();
    let normalize =
        |byte: usize| traceback_byte_offset_to_char_offset(segment, byte as i64) as usize;
    // 3.12 parses the unwrapped segment and uses AST columns. Its BinOp
    // algorithm intentionally mixes byte columns and character-indexed scanning
    // before a second byte conversion. Preserve that observable versioned rule,
    // including its non-ASCII placement, rather than guessing a token anchor.
    if !include_calls {
        let column = |offset| {
            let byte = u32::from(offset) as usize;
            wrapped[..byte].rsplit('\n').next().unwrap_or("").len()
        };
        return match expression {
            pyast::Expr::BinOp(node) => {
                let left = column(node.left.range().end());
                let right = column(node.right.range().start());
                let gap = chars.get(normalize(left)..normalize(right))?;
                let whitespace = gap
                    .iter()
                    .take_while(|ch| data.is_space(**ch as u32))
                    .count();
                let mut start = left + whitespace;
                let mut end = start + 1;
                if gap
                    .get(whitespace + 1)
                    .is_some_and(|ch| !data.is_space(*ch as u32))
                {
                    end += 1;
                }
                while chars
                    .get(start)
                    .is_some_and(|ch| data.is_space(*ch as u32) || matches!(ch, ')' | '#'))
                {
                    start += 1;
                    end += 1;
                }
                Some((normalize(start), normalize(end)))
            }
            pyast::Expr::Subscript(node) => {
                let mut start = normalize(column(node.value.range().end()));
                let mut end = normalize(column(node.slice.range().end()) + 1);
                while chars.get(start).is_some_and(|ch| *ch != '[') {
                    start += 1;
                }
                while chars.get(end).is_some_and(|ch| *ch != ']') {
                    end += 1;
                }
                if end < chars.len() {
                    end += 1;
                }
                Some((start, end))
            }
            _ => None,
        };
    }
    let position = |offset| normalize((u32::from(offset) as usize).saturating_sub(2));
    fn scan(chars: &[char], mut index: usize, stop: impl Fn(char) -> bool) -> Option<usize> {
        while let Some(&ch) = chars.get(index) {
            if matches!(ch, '\\' | '#') {
                while chars.get(index).is_some_and(|ch| *ch != '\n') {
                    index += 1;
                }
            } else if stop(ch) {
                return Some(index);
            }
            index += 1;
        }
        None
    }
    match expression {
        pyast::Expr::BinOp(node) => {
            let start = scan(&chars, position(node.left.range().end()), |ch| {
                !data.is_space(ch as u32) && ch != ')'
            })?;
            let mut end = start + 1;
            if end < position(node.right.range().start())
                && chars
                    .get(end)
                    .is_some_and(|ch| !data.is_space(*ch as u32) && !matches!(ch, '\\' | '#'))
            {
                end += 1;
            }
            Some((start, end))
        }
        pyast::Expr::Subscript(node) => Some((
            scan(&chars, position(node.value.range().end()), |ch| ch == '[')?,
            position(node.range.end()),
        )),
        pyast::Expr::Call(node) => Some((
            scan(&chars, position(node.func.range().end()), |ch| ch == '(')?,
            position(node.range.end()),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod traceback_format_tests {
    use super::{
        PythonVersionInfo, TracebackPayloadFrame, format_sys_version, traceback_caret_anchor,
        traceback_payload_format_frame, traceback_payload_frame_source_lines_for_target,
        traceback_payload_to_formatted_entries, traceback_summary_caret_plan,
    };

    #[test]
    fn formatted_traceback_entries_keep_each_frame_together() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let mut payload = [
                TracebackPayloadFrame {
                    filename: "<first>".to_string().into_bytes(),
                    lineno: 3,
                    end_lineno: 3,
                    colno: 8,
                    end_colno: 14,
                    name: "first".to_string().into_bytes(),
                    line: "value = source".to_string().into_bytes(),
                },
                TracebackPayloadFrame {
                    filename: "<second>".to_string().into_bytes(),
                    lineno: 9,
                    end_lineno: 9,
                    colno: -1,
                    end_colno: -1,
                    name: "second".to_string().into_bytes(),
                    line: Vec::new(),
                },
            ];
            let state = crate::runtime_state(py);
            let saved_version = state.sys_version_info.get();
            for (minor, expected) in [
                (
                    12,
                    "  File \"<first>\", line 3, in first\n    value = source\n             ^^^^^^\n",
                ),
                (
                    13,
                    "  File \"<first>\", line 3, in first\n    value = source\n            ^^^^^^\n",
                ),
                (
                    14,
                    "  File \"<first>\", line 3, in first\n    value = source\n            ^^^^^^\n",
                ),
            ] {
                state.sys_version_info.replace(Some(PythonVersionInfo {
                    major: 3,
                    minor,
                    micro: 0,
                    releaselevel: molt_obj_model::python_version::PythonReleaseLevel::Final,
                    serial: 0,
                }));
                let entries = traceback_payload_to_formatted_entries(py, &payload)
                    .unwrap()
                    .into_iter()
                    .map(|line| String::from_utf8(line).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0], expected, "target Python 3.{minor}");
                assert_eq!(entries[1], "  File \"<second>\", line 9, in second\n");
                payload[0].line.push(b'\n');
                let captured = traceback_payload_to_formatted_entries(py, &payload)
                    .unwrap()
                    .into_iter()
                    .map(|line| String::from_utf8(line).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(
                    captured[0],
                    "  File \"<first>\", line 3, in first\n    value = source\n            ^^^^^^\n",
                    "newline retained in captured source for Python 3.{minor}"
                );
                payload[0].line.pop();
            }
            state.sys_version_info.replace(saved_version);
            crate::MoltObject::none().bits()
        });
    }

    #[test]
    fn explicit_source_without_columns_is_trimmed_without_inferred_caret() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let frame = TracebackPayloadFrame {
                filename: "<explicit>".to_string().into_bytes(),
                lineno: 4,
                end_lineno: 4,
                colno: -1,
                end_colno: -1,
                name: "plain".to_string().into_bytes(),
                line: "    x = 1".to_string().into_bytes(),
            };
            assert_eq!(
                String::from_utf8(traceback_payload_format_frame(py, &frame).unwrap()).unwrap(),
                "  File \"<explicit>\", line 4, in plain\n    x = 1\n"
            );
            crate::MoltObject::none().bits()
        });
    }

    #[test]
    fn source_columns_reject_surrogates_while_plain_python_text_is_lossless() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let mut frame = TracebackPayloadFrame {
                filename: b"\xed\xa0\x80.py".to_vec(),
                lineno: 3,
                end_lineno: 3,
                colno: -1,
                end_colno: -1,
                name: b"\xed\xbf\xbf".to_vec(),
                line: b"  x = '\xed\xa0\x80'".to_vec(),
            };
            let expected =
                b"  File \"\xed\xa0\x80.py\", line 3, in \xed\xbf\xbf\n    x = '\xed\xa0\x80'\n";
            assert_eq!(
                traceback_payload_format_frame(py, &frame).unwrap(),
                expected
            );
            assert!(!crate::exception_pending(py));
            frame.colno = 2;
            frame.end_colno = 9;
            assert!(traceback_payload_to_formatted_entries(py, &[frame]).is_err());
            let error = crate::molt_exception_last_attached_body(py);
            assert!(crate::builtins::exceptions::exception_matches_kind(
                py,
                error,
                crate::BuiltinExc::UnicodeEncodeError
            ));
            crate::molt_exception_clear_attached_body(py);
            let rendered = crate::molt_str_from_obj_attached_body(py, error);
            assert_eq!(crate::object::ops_format::string_obj_bytes(crate::obj_from_bits(rendered)).unwrap(),
                b"'utf-8' codec can't encode character '\\ud800' in position 7: surrogates not allowed");
            crate::dec_ref_bits(py, rendered);
            crate::dec_ref_bits(py, error);
        });
    }

    #[test]
    fn public_summary_span_is_first_line_only_in_312_and_multiline_in_313() {
        let frame = TracebackPayloadFrame {
            filename: "<multiline>".to_string().into_bytes(),
            lineno: 1,
            end_lineno: 3,
            colno: 8,
            end_colno: 5,
            name: "demo".to_string().into_bytes(),
            line: "alpha = (\n    1 +\n    2".to_string().into_bytes(),
        };
        let lines_312 = traceback_payload_frame_source_lines_for_target(&frame, (3, 12))
            .into_iter()
            .map(|line| String::from_utf8(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(lines_312[0], "    alpha = (\n");
        assert!(!lines_312.iter().any(|line| line.contains("1 +")));
        assert!(!lines_312.iter().any(|line| line.trim() == "2"));
        assert_eq!(
            lines_312.iter().filter(|line| line.contains('^')).count(),
            1
        );

        let lines_313 = traceback_payload_frame_source_lines_for_target(&frame, (3, 13))
            .into_iter()
            .map(|line| String::from_utf8(line).unwrap())
            .collect::<Vec<_>>();
        assert!(lines_313.iter().any(|line| line.trim() == "alpha = ("));
        assert!(lines_313.iter().any(|line| line.trim() == "1 +"));
        assert!(lines_313.iter().any(|line| line.trim() == "2"));
        assert!(lines_313.iter().filter(|line| line.contains('^')).count() >= 2);
    }

    #[test]
    fn public_summary_full_line_without_anchor_has_no_caret() {
        let frame = TracebackPayloadFrame {
            filename: "<tabs>".to_string().into_bytes(),
            lineno: 5,
            end_lineno: 5,
            colno: 1,
            end_colno: 999,
            name: "boom".to_string().into_bytes(),
            line: "\tassert value and (".to_string().into_bytes(),
        };
        for minor in [12, 13, 14] {
            assert_eq!(
                traceback_payload_frame_source_lines_for_target(&frame, (3, minor))
                    .into_iter()
                    .map(|line| String::from_utf8(line).unwrap())
                    .collect::<Vec<_>>(),
                ["    assert value and (\n"]
            );
        }
    }

    #[test]
    fn aggregate_anchors_follow_target_ast_and_offset_semantics() {
        for (text, byte, character) in [("é", 1, 1), ("漢", 1, 1), ("漢", 2, 1), ("漢", 3, 1)] {
            assert_eq!(
                super::traceback_byte_offset_to_char_offset(text, byte),
                character
            );
        }
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "a + b",
                false
            ),
            Some((2, 3))
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "(a+b) * c",
                false
            ),
            Some((6, 7))
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "café / 0",
                false
            ),
            Some((6, 7))
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "café / 0",
                true
            ),
            Some((5, 6))
        );
        for (source, expected) in [
            ("éé / 0", (3, 4)),
            ("漢字 / 0", (3, 4)),
            ("(éé) / 0", (3, 4)),
            ("éé ** 0", (4, 6)),
            ("éé + z + q", (7, 8)),
        ] {
            assert_eq!(
                traceback_caret_anchor(
                    molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                    source,
                    false
                ),
                Some(expected),
                "{source}"
            );
        }
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "a[\"=\"]",
                false
            ),
            Some((1, 6))
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "f(x=1)",
                false
            ),
            None
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "f(x=1)",
                true
            ),
            Some((1, 6))
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "a == b",
                true
            ),
            None
        );
        assert_eq!(
            traceback_caret_anchor(
                molt_obj_model::unicode::UnicodeData::for_version((3, 12)).unwrap(),
                "\"a+b\"",
                true
            ),
            None
        );
    }

    #[test]
    fn aggregate_full_line_suppression_uses_parsed_anchor() {
        let one = |source: &str| [source.as_bytes().to_vec()];
        assert!(
            traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("a + b"),
                0,
                5,
                false
            )
            .0
        );
        assert!(
            traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("a[0]"),
                0,
                4,
                false
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("f(x=1)"),
                0,
                6,
                false
            )
            .0
        );
        assert!(
            traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("f(x=1)"),
                0,
                6,
                true
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("x = y"),
                0,
                5,
                true
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("a == b"),
                0,
                6,
                true
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("obj.attr"),
                0,
                8,
                true
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("\"a+b\""),
                0,
                5,
                true
            )
            .0
        );
        assert!(
            traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("x = a + b"),
                4,
                9,
                true
            )
            .0
        );
        assert!(
            !traceback_summary_caret_plan(
                molt_obj_model::unicode::UnicodeData::for_version((3, 14)).unwrap(),
                &one("x = f()"),
                4,
                7,
                true
            )
            .0
        );
    }

    #[test]
    fn formatted_traceback_entries_compact_consecutive_recursive_frames() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let frame = TracebackPayloadFrame {
                filename: "<recursive>".to_string().into_bytes(),
                lineno: 7,
                end_lineno: 7,
                colno: -1,
                end_colno: -1,
                name: "recurse".to_string().into_bytes(),
                line: "recurse()".to_string().into_bytes(),
            };
            let entries = traceback_payload_to_formatted_entries(py, &vec![frame; 5])
                .unwrap()
                .into_iter()
                .map(|line| String::from_utf8(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(entries.len(), 4);
            assert!(
                entries[..3]
                    .iter()
                    .all(|entry| entry.starts_with("  File \"<recursive>\", line 7, in recurse\n"))
            );
            assert_eq!(entries[3], "  [Previous line repeated 2 more times]\n");
            crate::MoltObject::none().bits()
        });
    }

    #[test]
    fn diagnostic_width_and_public_ucd_version_follow_target_not_host() {
        use molt_obj_model::unicode::UnicodeData;
        for (minor, version, emoji_width) in [
            (12, "15.0.0", "N"),
            (13, "15.1.0", "N"),
            (14, "16.0.0", "W"),
            (15, "17.0.0", "W"),
        ] {
            let data = UnicodeData::for_version((3, minor)).unwrap();
            assert_eq!(data.version, version);
            assert_eq!(data.east_asian_width(0x1fae9), emoji_width);
            assert_eq!(data.east_asian_width(0x231a), "W");
            assert_eq!(data.east_asian_width(0xd800), "N");
            assert_eq!(data.east_asian_width(0xff21), "F");
            assert_eq!(data.east_asian_width(0x0301), "A");
            assert_eq!(
                super::traceback_display_width("\u{1fae9}", 1, (3, minor)),
                if emoji_width == "W" { 2 } else { 1 }
            );
        }
        for target in [(3, 99), (3, 0), (4, 0), (4, 14)] {
            assert!(UnicodeData::for_version(target).is_none());
        }
    }

    #[test]
    fn format_sys_version_final_release() {
        let info = PythonVersionInfo {
            major: 3,
            minor: 12,
            micro: 7,
            releaselevel: molt_obj_model::python_version::PythonReleaseLevel::Final,
            serial: 0,
        };
        assert_eq!(format_sys_version(&info), "3.12.7 (molt)");
    }

    #[test]
    fn format_sys_version_candidate_release() {
        let info = PythonVersionInfo {
            major: 3,
            minor: 13,
            micro: 0,
            releaselevel: molt_obj_model::python_version::PythonReleaseLevel::Candidate,
            serial: 2,
        };
        assert_eq!(format_sys_version(&info), "3.13.0rc2 (molt)");
    }
}

#[cfg(test)]
mod printed_source_tests {
    use super::{PrintedSources, SourceRead, print_c_traceback, read_source};
    use crate::builtins::module_table::tests::{
        TEST_SOURCE, install_test_registry, test_source_path,
    };
    use crate::test_support::RuntimeTestTransaction;

    /// The program file of the test registry, until the drop.
    struct SourceFile;

    impl SourceFile {
        fn with(text: &[u8]) -> Self {
            std::fs::write(test_source_path(), text).unwrap();
            Self
        }
    }

    impl Drop for SourceFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(test_source_path());
        }
    }

    /// What a print of `text` hands to a stream that takes it or refuses it.
    fn printed(py: &crate::PyToken<'_>, sources: &PrintedSources, takes: bool) -> String {
        let mut handed = Vec::new();
        let written = sources.write_behind_notice(py, b"text", |text| {
            handed = text.to_vec();
            takes
        });
        assert_eq!(written, takes);
        String::from_utf8(handed).unwrap()
    }

    #[test]
    fn a_line_without_the_grant_needs_the_bytes_of_the_build() {
        let path = test_source_path();
        RuntimeTestTransaction::with_explicit_capabilities("", |py| {
            install_test_registry();
            assert!(matches!(read_source(py, path), SourceRead::Absent));
            {
                let _same = SourceFile::with(TEST_SOURCE);
                let mut sources = PrintedSources::default();
                assert_eq!(sources.line(py, path.as_bytes(), 2), b"    fail()\n");
                assert_eq!(printed(py, &sources, true), "text");
            }
            let _changed = SourceFile::with(b"def f():\n    changed()\n");
            let mut sources = PrintedSources::default();
            assert_eq!(sources.line(py, path.as_bytes(), 2), b"");
            // A stream that refuses the text leaves the notice for the next.
            let noticed =
                format!("molt: {path} is not the file that this program was built from\ntext");
            assert_eq!(printed(py, &sources, false), noticed);
            assert_eq!(printed(py, &sources, true), noticed);
            assert_eq!(printed(py, &sources, true), "text");
            // A file that the build did not compile is not even opened.
            assert!(matches!(
                read_source(py, &format!("{path}.other")),
                SourceRead::NotAllowed
            ));
        });
        RuntimeTestTransaction::with_explicit_capabilities("fs.read", |py| {
            install_test_registry();
            let _changed = SourceFile::with(b"def f():\n    changed()\n");
            let mut sources = PrintedSources::default();
            assert_eq!(sources.line(py, path.as_bytes(), 2), b"    changed()\n");
            assert!(printed(py, &sources, true).starts_with("molt: "));
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_a_regular_file_ends_the_read_at_once() {
        use std::time::Duration;
        let directory = std::env::temp_dir();
        let fifo = directory.join(format!("molt-test-fifo-{}", std::process::id()));
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let answers = [&fifo, &directory].map(|path| {
            let path = path.to_str().unwrap().to_string();
            let (send, receive) = std::sync::mpsc::channel();
            std::thread::spawn(move || send.send(super::read_host_source(&path)));
            receive.recv_timeout(Duration::from_secs(10))
        });
        std::fs::remove_file(&fifo).unwrap();
        for answer in answers {
            assert!(matches!(answer, Ok(Err(SourceRead::NotRegular))));
        }
    }

    #[test]
    fn one_of_many_threads_gives_the_notice() {
        let state = crate::builtins::exceptions::ExceptionsRuntimeState::new();
        let start = std::sync::Barrier::new(8);
        let claims = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        state.claim_source_notice()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .filter(|claimed| *claimed)
                .count()
        });
        assert_eq!(claims, 1);
    }

    #[test]
    fn the_c_printer_shows_the_line_of_now_and_leaves_the_notice() {
        use crate::MoltObject;
        use crate::builtins::exceptions::ExceptionValue;
        use crate::builtins::frames;
        use crate::builtins::io::{StreamClass, call_stream_class};
        let path = test_source_path();
        RuntimeTestTransaction::with_explicit_capabilities("fs.read", |py| {
            install_test_registry();
            let _changed = SourceFile::with(b"def f():\n    changed()\n");
            let own = |ptr: *mut u8| {
                assert!(!ptr.is_null());
                ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits())
            };
            let filename = own(crate::alloc_string(py, path.as_bytes()));
            let name = own(crate::alloc_string(py, b"f"));
            let table = own(crate::alloc_bytes(py, b"\xe8\x00"));
            let empty = own(crate::alloc_tuple(py, &[]));
            let code = own(crate::alloc_code_obj(
                py,
                crate::object::layout::CodeScopeKind::Function,
                filename.bits(),
                name.bits(),
                2,
                table.bits(),
                empty.bits(),
                empty.bits(),
                0,
                0,
                0,
            ));
            let globals = own(crate::alloc_dict_with_pairs(py, &[]));
            let builtins = own(crate::alloc_dict_with_pairs(py, &[]));
            assert!(frames::frame_stack_enter(
                py,
                frames::OwnedFrameNamespace::adopt(
                    py,
                    [globals.into_bits(), builtins.into_bits(), code.into_bits()]
                ),
                frames::FramePlan::default()
            ));
            frames::frame_stack_top_entry()
                .unwrap()
                .bindings
                .set_location(frames::locations::LocationId::from_word(0));
            let payload = frames::frame_stack_trace_payload_bits(py).unwrap();
            frames::frame_stack_pop(py);
            let payload = ExceptionValue::adopt(py, payload);
            let traceback = ExceptionValue::adopt(
                py,
                frames::traceback_payload_to_traceback_bits(py, payload.bits()).unwrap(),
            );
            let file = ExceptionValue::adopt(py, call_stream_class(py, StreamClass::StringIO, &[]));
            assert_eq!(print_c_traceback(py, traceback.bits(), file.bits()), Ok(()));
            let text = ExceptionValue::adopt(
                py,
                crate::builtins::io::molt_file_getvalue_attached_body(py, file.bits()),
            );
            assert_eq!(
                crate::string_obj_to_owned(crate::obj_from_bits(text.bits())).unwrap(),
                format!(
                    "Traceback (most recent call last):\n  File \"{path}\", line 2, in f\n    changed()\n"
                )
            );
            assert!(crate::runtime_state(py).exceptions.claim_source_notice());
        });
    }
}

/// Where a NameError hint reads the raising frame's namespaces.
#[derive(Clone, Copy)]
pub(crate) enum HintFrame {
    /// The last entry of this traceback (not None).
    Traceback(u64),
    /// The executing frame: the uncaught-exception printer's fallback for an
    /// exception the runtime raised with no traceback object.
    Executing,
}

/// CPython's NameError hint (`traceback.TracebackException`): the name closest
/// to `exc.name` in the raising frame's globals, then its builtins. A failed
/// lookup gives no hint and leaves no pending error. The rest of CPython's
/// hints (locals, `self.`, a forgotten stdlib import, per-version wording)
/// arrive with CPython's own traceback.py (HF-902).
pub(crate) fn name_error_hint(
    py: &PyToken<'_>,
    value_bits: u64,
    frame: HintFrame,
) -> Option<String> {
    if !crate::builtins::exceptions::exception_matches_kind(py, value_bits, BuiltinExc::NameError) {
        return None;
    }
    let search = |globals: u64, builtins: u64, name: &str| -> Result<Option<String>, ()> {
        use crate::builtins::diagnostic_suggestions::namespace_suggestion;
        if let Some(found) = namespace_suggestion(py, globals, name)? {
            return Ok(Some(found));
        }
        namespace_suggestion(py, builtins, name)
    };
    let result = (|| -> Result<Option<String>, ()> {
        let Some(name) = traceback_attribute(py, value_bits, crate::NameId::Name.bits(py))? else {
            return Ok(None);
        };
        let Some(name) = string_obj_to_owned(obj_from_bits(name.bits())) else {
            return Ok(None);
        };
        let tb_bits = match frame {
            // An unmaterialized traceback records the raising frame's
            // namespaces itself; reading them keeps the payload lazy.
            HintFrame::Traceback(tb_bits)
                if crate::builtins::frames::traceback_payload_is_lazy(tb_bits) =>
            {
                let Some((globals, builtins)) =
                    crate::builtins::frames::traceback_payload_last_namespaces(tb_bits)
                else {
                    return Ok(None);
                };
                return search(globals, builtins, &name);
            }
            HintFrame::Traceback(tb_bits) => tb_bits,
            HintFrame::Executing => {
                let Some(entry) = crate::builtins::frames::frame_stack_top_entry() else {
                    return Ok(None);
                };
                return search(entry.globals_bits, entry.builtins_bits, &name);
            }
        };
        let next_name = crate::NameId::TbNext.bits(py);
        let mut last = ExceptionValue::pin(py, tb_bits);
        let mut seen = HashSet::new();
        while seen.insert(last.bits()) {
            match traceback_attribute(py, last.bits(), next_name)? {
                Some(next) if !obj_from_bits(next.bits()).is_none() => last = next,
                _ => break,
            }
        }
        let Some(frame) = traceback_attribute(py, last.bits(), crate::NameId::TbFrame.bits(py))?
        else {
            return Ok(None);
        };
        let field = |id: crate::NameId| traceback_attribute(py, frame.bits(), id.bits(py));
        let (Some(globals), Some(builtins)) = (
            field(crate::NameId::FGlobals)?,
            field(crate::NameId::FBuiltins)?,
        ) else {
            return Ok(None);
        };
        search(globals.bits(), builtins.bits(), &name)
    })();
    match result {
        Ok(hint) => hint,
        Err(()) => {
            clear_exception(py);
            None
        }
    }
}

/// What CPython 3.15 makes of the text of a ModuleNotFoundError. A library
/// module that is absent has a text of its own. Any other name gains the note
/// that `site` did not run, which comes before every suggestion.
fn module_not_found_text(py: &PyToken<'_>, value_bits: u64, message: Vec<u8>) -> Vec<u8> {
    if !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
        || !crate::builtins::exceptions::exception_matches_kind(
            py,
            value_bits,
            BuiltinExc::ModuleNotFoundError,
        )
    {
        return message;
    }
    let field = |id: crate::NameId| {
        traceback_attribute(py, value_bits, id.bits(py)).unwrap_or_else(|()| {
            clear_exception(py);
            None
        })
    };
    if field(crate::NameId::NameFrom).is_some_and(|name| !obj_from_bits(name.bits()).is_none()) {
        return message;
    }
    let name =
        field(crate::NameId::Name).and_then(|name| string_obj_to_owned(obj_from_bits(name.bits())));
    if let Some(name) = name
        && crate::builtins::sys_ext::STDLIB_MODULE_NAMES.contains(&name.as_str())
    {
        return format!("Standard library module '{name}' was not found").into_bytes();
    }
    let mut message = message;
    if crate::object::ops_sys::PROGRAM_NO_SITE {
        message.extend_from_slice(
            b". Site initialization is disabled, did you forget to add the site-packages \
              directory to sys.path or to enable your virtual environment?",
        );
    }
    message
}

/// The last line of a rendered exception. With a frame to read (`hint`), a
/// NameError gains CPython's hint; `format_exception_only` passes None.
pub(crate) fn traceback_format_exception_only_line(
    py: &PyToken<'_>,
    exc_type_bits: u64,
    value_bits: u64,
    hint: Option<HintFrame>,
) -> Vec<u8> {
    let value = obj_from_bits(value_bits);
    let class_bits = if !obj_from_bits(exc_type_bits).is_none() {
        exc_type_bits
    } else if !value.is_none() {
        type_of_bits(py, value_bits)
    } else {
        0
    };
    let mut line = if let Some(storage) = ExceptionStorage::for_exception(py, value_bits) {
        storage.class_name().into_bytes()
    } else {
        obj_from_bits(class_bits)
            .as_ptr()
            .filter(|class| unsafe { object_type_id(*class) } == TYPE_ID_TYPE)
            .and_then(|class| string_obj_bytes(obj_from_bits(unsafe { class_name_bits(class) })))
            .unwrap_or_else(|| b"Exception".to_vec())
    };
    if !value.is_none() {
        // The text always exists: a `__str__` that raises anything gives
        // CPython's placeholder, and the rest of the report is still made.
        let mut message = Vec::new();
        crate::builtins::exceptions::with_saved_raised_exception(py, || {
            message = if let Some(ptr) = value.as_ptr()
                && exception_is_instance(py, value_bits)
            {
                crate::builtins::exceptions::format_exception_message_bytes(py, ptr)
            } else {
                format_obj_str_bytes(py, value)
            };
            if exception_pending(py) {
                clear_exception(py);
                message = b"<exception str() failed>".to_vec();
            }
            true
        });
        let message = module_not_found_text(py, value_bits, message);
        if !message.is_empty() {
            line.extend_from_slice(b": ");
            line.extend_from_slice(&message);
        }
        if let Some(frame) = hint
            && let Some(hint) = name_error_hint(py, value_bits, frame)
        {
            line.extend_from_slice(format!(". Did you mean: '{hint}'?").as_bytes());
        }
    }
    line.push(b'\n');
    line
}

pub(crate) fn traceback_exception_type<'a, 'py>(
    py: &'a PyToken<'py>,
    value_bits: u64,
) -> Option<ExceptionValue<'a, 'py>> {
    if exception_is_instance(py, value_bits) {
        exception_class(py, value_bits)
    } else {
        let bits = if obj_from_bits(value_bits).is_none() {
            MoltObject::none().bits()
        } else {
            type_of_bits(py, value_bits)
        };
        Some(ExceptionValue::pin(py, bits))
    }
}

pub(crate) fn traceback_exception_trace<'a, 'py>(
    py: &'a PyToken<'py>,
    value_bits: u64,
) -> Option<ExceptionValue<'a, 'py>> {
    if exception_is_instance(py, value_bits) {
        exception_field(py, value_bits, ExceptionFieldSlot::Traceback)
    } else {
        Some(ExceptionValue::pin(py, MoltObject::none().bits()))
    }
}

pub(crate) struct TracebackExceptionLink<'a, 'py> {
    pub(crate) value: ExceptionValue<'a, 'py>,
    /// Separator between this exception and the preceding, newer exception.
    pub(crate) separator: Option<&'static str>,
}

/// One CPython chain policy for diagnostic and public traceback rendering.
/// Explicit causes always take precedence; suppression applies only to context.
/// Retain every visited identity so callbacks cannot recycle an identity while
/// rendering, and terminate before a cycle would repeat an exception.
pub(crate) fn traceback_exception_chain<'a, 'py>(
    py: &'a PyToken<'py>,
    value: u64,
) -> Option<Vec<TracebackExceptionLink<'a, 'py>>> {
    let mut chain = vec![TracebackExceptionLink {
        value: ExceptionValue::pin(py, value),
        separator: None,
    }];
    let mut seen = HashSet::from([value]);
    loop {
        let current = chain
            .last()
            .expect("exception chain has its root")
            .value
            .bits();
        let Some(storage) = ExceptionStorage::for_exception(py, current) else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "value must be an exception instance",
            );
        };
        let cause = exception_field(py, current, ExceptionFieldSlot::Cause)?;
        let (next, separator) = if !obj_from_bits(cause.bits()).is_none() {
            (
                cause,
                "\nThe above exception was the direct cause of the following exception:\n\n",
            )
        } else if !storage.suppress_context() {
            (
                exception_field(py, current, ExceptionFieldSlot::Context)?,
                "\nDuring handling of the above exception, another exception occurred:\n\n",
            )
        } else {
            break;
        };
        if obj_from_bits(next.bits()).is_none() || !seen.insert(next.bits()) {
            break;
        }
        if !exception_is_instance(py, next.bits()) {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                "exception chain must contain exception instances",
            );
        }
        chain.push(TracebackExceptionLink {
            value: next,
            separator: Some(separator),
        });
    }
    Some(chain)
}

pub(crate) fn traceback_append_exception_single_lines(
    _py: &PyToken<'_>,
    exc_type_bits: u64,
    value_bits: u64,
    tb_bits: u64,
    limit: Option<usize>,
    out: &mut Vec<Vec<u8>>,
    sources: &mut PrintedSources,
) {
    if exception_pending(_py) {
        return;
    }
    if !obj_from_bits(tb_bits).is_none() {
        out.push(TRACEBACK_HEADER.to_vec());
        let payload = traceback_payload_from_source(_py, tb_bits, limit, sources);
        if exception_pending(_py) {
            return;
        }
        let Ok(entries) = traceback_payload_to_formatted_entries(_py, &payload) else {
            return;
        };
        out.extend(entries);
    }
    out.push(traceback_format_exception_only_line(
        _py,
        exc_type_bits,
        value_bits,
        (!obj_from_bits(tb_bits).is_none()).then_some(HintFrame::Traceback(tb_bits)),
    ));
}

pub(crate) fn print_c_traceback(py: &PyToken<'_>, traceback: u64, file: u64) -> Result<(), ()> {
    let builtins = builtin_classes(py);
    if !unsafe { crate::object::class_layout::is_real_instance(py, traceback, builtins.traceback) }
    {
        raise_exception::<()>(py, BuiltinExc::SystemError, "expected a traceback");
        return Err(());
    }
    let mut limit = 1000;
    if let Some(sys) = crate::builtins::modules::ensure_interpreter_sys_module(py) {
        let module = obj_from_bits(sys).as_ptr().expect("admitted sys module");
        let name = crate::NameId::TracebackLimit.bits(py);
        if name == 0 {
            return Err(());
        }
        if let Some(value) =
            unsafe { crate::object::accessors::instance_attribute_lookup(py, module, name, None) }?
        {
            let value = ExceptionValue::adopt(py, value);
            if let Some(value) = crate::builtins::numbers::bounded_integral_bits(value.bits()) {
                limit = match value {
                    Ok(value) if value <= 0 => return Ok(()),
                    Ok(value) => usize::try_from(value).unwrap_or(usize::MAX),
                    Err(Sign::Minus) => return Ok(()),
                    Err(_) => usize::MAX,
                };
            }
        }
    } else if exception_pending(py) {
        return Err(());
    }
    let payload =
        traceback_payload_from_source(py, traceback, Some(limit), &mut PrintedSources::default());
    if exception_pending(py) {
        return Err(());
    }
    let entries = traceback_payload_to_formatted_entries(py, &payload).map_err(|_| ())?;
    let name = crate::NameId::Write.bits(py);
    if name == 0 {
        return Err(());
    }
    let write = ExceptionValue::adopt(
        py,
        crate::builtins::attributes::get_attr_name(py, file, name)?,
    );
    for bytes in std::iter::once(TRACEBACK_HEADER).chain(entries.iter().map(Vec::as_slice)) {
        let ptr = alloc_string(py, bytes);
        if ptr.is_null() {
            raise_exception::<()>(
                py,
                BuiltinExc::MemoryError,
                "traceback output allocation failed",
            );
            return Err(());
        }
        let line = ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits());
        let result = unsafe { call_callable1(py, write.bits(), line.bits()) };
        dec_ref_bits(py, result);
        if exception_pending(py) {
            return Err(());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn traceback_append_exception_chain_lines(
    _py: &PyToken<'_>,
    exc_type_bits: u64,
    value_bits: u64,
    tb_bits: u64,
    limit: Option<usize>,
    chain: bool,
    out: &mut Vec<Vec<u8>>,
    sources: &mut PrintedSources,
) {
    if exception_pending(_py) {
        return;
    }
    if !exception_is_instance(_py, value_bits) || !chain {
        traceback_append_exception_single_lines(
            _py,
            exc_type_bits,
            value_bits,
            tb_bits,
            limit,
            out,
            sources,
        );
        return;
    }
    let Some(entries) = traceback_exception_chain(_py, value_bits) else {
        return;
    };
    for index in (0..entries.len()).rev() {
        if index + 1 < entries.len() {
            out.push(
                entries[index + 1]
                    .separator
                    .expect("linked exception")
                    .as_bytes()
                    .to_vec(),
            );
        }
        if index == 0 {
            traceback_append_exception_single_lines(
                _py,
                exc_type_bits,
                value_bits,
                tb_bits,
                limit,
                out,
                sources,
            );
        } else {
            let value = entries[index].value.bits();
            let Some(class) = traceback_exception_type(_py, value) else {
                return;
            };
            let Some(traceback) = traceback_exception_trace(_py, value) else {
                return;
            };
            traceback_append_exception_single_lines(
                _py,
                class.bits(),
                value,
                traceback.bits(),
                limit,
                out,
                sources,
            );
        }
        if exception_pending(_py) {
            return;
        }
    }
}

pub(crate) fn traceback_lines_to_list(_py: &PyToken<'_>, lines: &[Vec<u8>]) -> u64 {
    if exception_pending(_py) {
        return MoltObject::none().bits();
    }
    let mut bits_vec: Vec<u64> = Vec::with_capacity(lines.len());
    for line in lines {
        let ptr = alloc_string(_py, line);
        if ptr.is_null() {
            for bits in bits_vec {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        bits_vec.push(MoltObject::from_ptr(ptr).bits());
    }
    let list_ptr = alloc_list(_py, bits_vec.as_slice());
    for bits in bits_vec {
        dec_ref_bits(_py, bits);
    }
    if list_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(list_ptr).bits()
    }
}

#[derive(Clone)]
pub(crate) struct TracebackPayloadFrame {
    pub(crate) filename: Vec<u8>,
    pub(crate) lineno: i64,
    pub(crate) end_lineno: i64,
    pub(crate) colno: i64,
    pub(crate) end_colno: i64,
    pub(crate) name: Vec<u8>,
    pub(crate) line: Vec<u8>,
}

pub(crate) struct TracebackExceptionChainNode<'a, 'py> {
    pub(crate) value: ExceptionValue<'a, 'py>,
    pub(crate) frames: Vec<TracebackPayloadFrame>,
    pub(crate) suppress_context: bool,
    pub(crate) cause_index: Option<usize>,
    pub(crate) context_index: Option<usize>,
}

pub(crate) fn traceback_split_molt_symbol(name: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if let Some(split) = name.windows(2).position(|bytes| bytes == b"__")
        && split != 0
    {
        let module = &name[..split];
        let function = &name[split + 2..];
        return (
            [b"<molt:".as_slice(), module, b">"].concat(),
            if function.is_empty() { name } else { function }.to_vec(),
        );
    }
    (b"<molt>".to_vec(), name.to_vec())
}

pub(crate) fn traceback_payload_from_traceback(
    _py: &PyToken<'_>,
    source_bits: u64,
    limit: Option<usize>,
    sources: &mut PrintedSources,
) -> Vec<TracebackPayloadFrame> {
    let mut out: Vec<TracebackPayloadFrame> = Vec::new();
    for (filename, lineno, name) in traceback_frames(_py, source_bits, limit) {
        let line = sources.line(_py, &filename, lineno);
        out.push(TracebackPayloadFrame {
            filename,
            lineno,
            end_lineno: lineno,
            colno: -1,
            end_colno: -1,
            name,
            line,
        });
    }
    out
}

pub(crate) fn traceback_payload_from_frame_chain(
    py: &PyToken<'_>,
    source_bits: u64,
    limit: Option<usize>,
    sources: &mut PrintedSources,
) -> Vec<TracebackPayloadFrame> {
    let back_name = crate::NameId::FBack.bits(py);
    let mut out = Vec::new();
    let mut current = ExceptionValue::pin(py, source_bits);
    let mut seen = HashSet::new();
    let mut owners = Vec::new();
    while !obj_from_bits(current.bits()).is_none() && seen.insert(current.bits()) {
        let Some((filename, lineno, name)) = (match traceback_frame_info(py, current.bits()) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        }) else {
            break;
        };
        let back = match traceback_attribute(py, current.bits(), back_name) {
            Ok(value) => value,
            Err(()) => return Vec::new(),
        };
        let line = sources.line(py, &filename, lineno);
        out.push(TracebackPayloadFrame {
            filename,
            lineno,
            end_lineno: lineno,
            colno: -1,
            end_colno: -1,
            name,
            line,
        });
        let Some(back) = back else {
            break;
        };
        owners.push(current);
        current = back;
    }
    out.reverse();
    if let Some(max) = limit
        && out.len() > max
    {
        return out[out.len() - max..].to_vec();
    }
    out
}
pub(crate) fn traceback_payload_from_lazy_chain(
    _py: &PyToken<'_>,
    source_bits: u64,
    limit: Option<usize>,
    sources: &mut PrintedSources,
) -> Vec<TracebackPayloadFrame> {
    let mut out: Vec<TracebackPayloadFrame> = Vec::new();
    let mut current_bits = source_bits;
    let mut depth = 0usize;
    while !obj_from_bits(current_bits).is_none() {
        if depth > 1024 {
            break;
        }
        let Some(payload_ptr) = obj_from_bits(current_bits).as_ptr() else {
            break;
        };
        unsafe {
            if object_type_id(payload_ptr) != TYPE_ID_TRACEBACK_PAYLOAD {
                out.extend(traceback_payload_from_traceback(
                    _py,
                    current_bits,
                    None,
                    sources,
                ));
                break;
            }
            let code_bits = traceback_payload_code_bits(payload_ptr);
            let lineno = traceback_payload_line(payload_ptr);
            let mut filename = "<unknown>".as_bytes().to_vec();
            let mut name = "<module>".as_bytes().to_vec();
            if let Some(code_ptr) = obj_from_bits(code_bits).as_ptr()
                && object_type_id(code_ptr) == TYPE_ID_CODE
            {
                let filename_bits = code_filename_bits(code_ptr);
                if let Some(value) = string_obj_bytes(obj_from_bits(filename_bits)) {
                    filename = value;
                }
                let name_bits = code_name_bits(code_ptr);
                if let Some(value) = string_obj_bytes(obj_from_bits(name_bits))
                    && !value.is_empty()
                {
                    name = value;
                }
            }
            let line = sources.line(_py, &filename, lineno);
            let colno = traceback_payload_col(payload_ptr);
            let end_colno = traceback_payload_end_col(payload_ptr);
            out.push(TracebackPayloadFrame {
                filename,
                lineno,
                end_lineno: lineno,
                colno,
                end_colno,
                name,
                line,
            });
            current_bits = traceback_payload_next_bits(payload_ptr);
        }
        depth += 1;
    }
    if let Some(max) = limit
        && out.len() > max
    {
        return out[out.len() - max..].to_vec();
    }
    out
}

pub(crate) fn traceback_payload_from_entry(
    _py: &PyToken<'_>,
    entry_bits: u64,
    sources: &mut PrintedSources,
) -> Result<Option<TracebackPayloadFrame>, ()> {
    if exception_pending(_py) {
        return Err(());
    }
    if obj_from_bits(entry_bits).is_none() {
        return Ok(None);
    }
    let entry_obj = obj_from_bits(entry_bits);
    if let Some(entry_ptr) = entry_obj.as_ptr() {
        unsafe {
            let type_id = object_type_id(entry_ptr);
            if type_id == TYPE_ID_LIST || type_id == TYPE_ID_TUPLE {
                let elems = crate::object::seq_access::snapshot(
                    _py,
                    entry_ptr,
                    "traceback entry snapshot allocation failed",
                )
                .ok_or(())?;
                if elems.is_empty() {
                    return Ok(None);
                }
                if elems.len() == 1 {
                    return traceback_payload_from_entry(_py, elems[0], sources);
                }
                if elems.len() >= 7 {
                    let filename = format_obj_str_bytes(_py, obj_from_bits(elems[0]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let lineno = to_i64(obj_from_bits(elems[1])).unwrap_or(0);
                    let end_lineno = to_i64(obj_from_bits(elems[2])).unwrap_or(lineno);
                    let colno = to_i64(obj_from_bits(elems[3])).unwrap_or(-1);
                    let end_colno = to_i64(obj_from_bits(elems[4])).unwrap_or(-1);
                    let name = format_obj_str_bytes(_py, obj_from_bits(elems[5]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let line = if obj_from_bits(elems[6]).is_none() {
                        sources.span(_py, &filename, lineno, end_lineno)
                    } else {
                        format_obj_str_bytes(_py, obj_from_bits(elems[6]))
                    };
                    if exception_pending(_py) {
                        return Err(());
                    }
                    return Ok(Some(TracebackPayloadFrame {
                        filename,
                        lineno,
                        end_lineno,
                        colno,
                        end_colno,
                        name,
                        line,
                    }));
                }
                if elems.len() >= 4 {
                    let filename = format_obj_str_bytes(_py, obj_from_bits(elems[0]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let lineno = to_i64(obj_from_bits(elems[1])).unwrap_or(0);
                    let name = format_obj_str_bytes(_py, obj_from_bits(elems[2]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let line = if obj_from_bits(elems[3]).is_none() {
                        Vec::new()
                    } else {
                        format_obj_str_bytes(_py, obj_from_bits(elems[3]))
                    };
                    if exception_pending(_py) {
                        return Err(());
                    }
                    return Ok(Some(TracebackPayloadFrame {
                        filename,
                        lineno,
                        end_lineno: lineno,
                        colno: -1,
                        end_colno: -1,
                        name,
                        line,
                    }));
                }
                if elems.len() >= 3 {
                    let filename = format_obj_str_bytes(_py, obj_from_bits(elems[0]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let lineno = to_i64(obj_from_bits(elems[1])).unwrap_or(0);
                    let name = format_obj_str_bytes(_py, obj_from_bits(elems[2]));
                    if exception_pending(_py) {
                        return Err(());
                    }
                    let line = sources.line(_py, &filename, lineno);
                    if exception_pending(_py) {
                        return Err(());
                    }
                    return Ok(Some(TracebackPayloadFrame {
                        filename,
                        lineno,
                        end_lineno: lineno,
                        colno: -1,
                        end_colno: -1,
                        name,
                        line,
                    }));
                }
                if elems.len() == 2 {
                    let first_obj = obj_from_bits(elems[0]);
                    let second_obj = obj_from_bits(elems[1]);
                    if let (Some(filename), Some(lineno)) =
                        (string_obj_bytes(first_obj), to_i64(second_obj))
                    {
                        return Ok(Some(TracebackPayloadFrame {
                            filename,
                            lineno,
                            end_lineno: lineno,
                            colno: 0,
                            end_colno: 0,
                            name: "<module>".as_bytes().to_vec(),
                            line: Vec::new(),
                        }));
                    }
                    if let (Some(lineno), Some(filename)) =
                        (to_i64(first_obj), string_obj_bytes(second_obj))
                    {
                        return Ok(Some(TracebackPayloadFrame {
                            filename,
                            lineno,
                            end_lineno: lineno,
                            colno: 0,
                            end_colno: 0,
                            name: "<module>".as_bytes().to_vec(),
                            line: Vec::new(),
                        }));
                    }
                    if let (Some(symbol), Some(_name)) =
                        (string_obj_bytes(first_obj), string_obj_bytes(second_obj))
                    {
                        let (filename, name) = traceback_split_molt_symbol(&symbol);
                        return Ok(Some(TracebackPayloadFrame {
                            filename,
                            lineno: 0,
                            end_lineno: 0,
                            colno: 0,
                            end_colno: 0,
                            name,
                            line: Vec::new(),
                        }));
                    }
                }
                return Ok(None);
            }
            if type_id == TYPE_ID_DICT {
                let filename_key = crate::NameId::Filename.bits(_py);
                let lineno_key = crate::NameId::Lineno.bits(_py);
                let name_key = crate::NameId::Name.bits(_py);
                let line_key = crate::NameId::Line.bits(_py);
                let end_lineno_key = crate::NameId::EndLineno.bits(_py);
                let colno_key = crate::NameId::Colno.bits(_py);
                let end_colno_key = crate::NameId::EndColno.bits(_py);
                let Some(filename_bits) = dict_get_in_place(_py, entry_ptr, filename_key)? else {
                    return Ok(None);
                };
                let Some(lineno_bits) = dict_get_in_place(_py, entry_ptr, lineno_key)? else {
                    return Ok(None);
                };
                let lineno = to_i64(obj_from_bits(lineno_bits)).unwrap_or(0);
                let filename = format_obj_str_bytes(_py, obj_from_bits(filename_bits));
                if exception_pending(_py) {
                    return Err(());
                }
                let name = dict_get_in_place(_py, entry_ptr, name_key)?
                    .map(|bits| format_obj_str_bytes(_py, obj_from_bits(bits)))
                    .unwrap_or_else(|| "<module>".as_bytes().to_vec());
                if exception_pending(_py) {
                    return Err(());
                }
                let colno = dict_get_in_place(_py, entry_ptr, colno_key)?
                    .and_then(|bits| to_i64(obj_from_bits(bits)))
                    .unwrap_or(-1);
                let end_colno = dict_get_in_place(_py, entry_ptr, end_colno_key)?
                    .and_then(|bits| to_i64(obj_from_bits(bits)))
                    .unwrap_or(-1);
                let end_lineno = dict_get_in_place(_py, entry_ptr, end_lineno_key)?
                    .and_then(|bits| to_i64(obj_from_bits(bits)))
                    .unwrap_or(lineno);
                let line = dict_get_in_place(_py, entry_ptr, line_key)?
                    .filter(|bits| !obj_from_bits(*bits).is_none())
                    .map(|bits| format_obj_str_bytes(_py, obj_from_bits(bits)))
                    .unwrap_or_else(|| sources.span(_py, &filename, lineno, end_lineno));
                if exception_pending(_py) {
                    return Err(());
                }
                return Ok(Some(TracebackPayloadFrame {
                    filename,
                    lineno,
                    end_lineno,
                    colno,
                    end_colno,
                    name,
                    line,
                }));
            }
        }
    }

    if let Some(value) = string_obj_bytes(entry_obj) {
        let (filename, name) = traceback_split_molt_symbol(&value);
        return Ok(Some(TracebackPayloadFrame {
            filename,
            lineno: 0,
            end_lineno: 0,
            colno: 0,
            end_colno: 0,
            name,
            line: Vec::new(),
        }));
    }

    let mut from_tb = traceback_payload_from_traceback(_py, entry_bits, Some(1), sources);
    if let Some(frame) = from_tb.pop() {
        return Ok(Some(frame));
    }
    let mut from_frame = traceback_payload_from_frame_chain(_py, entry_bits, Some(1), sources);
    Ok(from_frame.pop())
}

pub(crate) fn traceback_payload_from_entries(
    _py: &PyToken<'_>,
    source_bits: u64,
    limit: Option<usize>,
    sources: &mut PrintedSources,
) -> Vec<TracebackPayloadFrame> {
    let Some(source_ptr) = obj_from_bits(source_bits).as_ptr() else {
        return Vec::new();
    };
    let type_id = unsafe { object_type_id(source_ptr) };
    if type_id != TYPE_ID_LIST && type_id != TYPE_ID_TUPLE {
        return Vec::new();
    }
    let Some(elems) = (unsafe {
        crate::object::seq_access::snapshot(
            _py,
            source_ptr,
            "traceback source snapshot allocation failed",
        )
    }) else {
        return Vec::new();
    };
    let mut out: Vec<TracebackPayloadFrame> = Vec::new();
    for bits in elems.iter().copied() {
        let frame = match traceback_payload_from_entry(_py, bits, sources) {
            Ok(frame) => frame,
            Err(()) => return Vec::new(),
        };
        if let Some(frame) = frame {
            out.push(frame);
            if let Some(max) = limit
                && out.len() >= max
            {
                break;
            }
        }
    }
    out
}

pub(crate) fn traceback_payload_from_source(
    _py: &PyToken<'_>,
    source_bits: u64,
    limit: Option<usize>,
    sources: &mut PrintedSources,
) -> Vec<TracebackPayloadFrame> {
    if obj_from_bits(source_bits).is_none() {
        return Vec::new();
    }
    if obj_from_bits(source_bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TRACEBACK_PAYLOAD })
    {
        return traceback_payload_from_lazy_chain(_py, source_bits, limit, sources);
    }
    // Real traceback and frame objects have one protocol walk, including an
    // empty result. Reprobing them through fallback shapes would repeat native
    // descriptors and other Python callbacks.
    let builtins = builtin_classes(_py);
    if unsafe {
        crate::object::class_layout::is_real_instance(_py, source_bits, builtins.traceback)
    } {
        return traceback_payload_from_traceback(_py, source_bits, limit, sources);
    }
    if unsafe { crate::object::class_layout::is_real_instance(_py, source_bits, builtins.frame) } {
        return traceback_payload_from_frame_chain(_py, source_bits, limit, sources);
    }
    let from_entries = traceback_payload_from_entries(_py, source_bits, limit, sources);
    if exception_pending(_py) {
        return Vec::new();
    }
    if !from_entries.is_empty() {
        return from_entries;
    }
    let from_tb = traceback_payload_from_traceback(_py, source_bits, limit, sources);
    if exception_pending(_py) {
        return Vec::new();
    }
    if !from_tb.is_empty() {
        return from_tb;
    }
    let from_frame = traceback_payload_from_frame_chain(_py, source_bits, limit, sources);
    if exception_pending(_py) {
        return Vec::new();
    }
    if !from_frame.is_empty() {
        return from_frame;
    }
    match traceback_payload_from_entry(_py, source_bits, sources) {
        Ok(Some(frame)) => vec![frame],
        Ok(None) | Err(()) => Vec::new(),
    }
}

pub(crate) fn traceback_payload_to_list(
    _py: &PyToken<'_>,
    payload: &[TracebackPayloadFrame],
) -> u64 {
    let mut tuples: Vec<u64> = Vec::new();
    for frame in payload {
        let filename_ptr = alloc_string(_py, &frame.filename);
        if filename_ptr.is_null() {
            for bits in tuples {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let name_ptr = alloc_string(_py, &frame.name);
        if name_ptr.is_null() {
            dec_ref_bits(_py, MoltObject::from_ptr(filename_ptr).bits());
            for bits in tuples {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let line_ptr = alloc_string(_py, &frame.line);
        if line_ptr.is_null() {
            dec_ref_bits(_py, MoltObject::from_ptr(filename_ptr).bits());
            dec_ref_bits(_py, MoltObject::from_ptr(name_ptr).bits());
            for bits in tuples {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        let filename_bits = MoltObject::from_ptr(filename_ptr).bits();
        let lineno_bits = MoltObject::from_int(frame.lineno).bits();
        let end_lineno_bits = MoltObject::from_int(frame.end_lineno).bits();
        let colno_bits = MoltObject::from_int(frame.colno).bits();
        let end_colno_bits = MoltObject::from_int(frame.end_colno).bits();
        let name_bits = MoltObject::from_ptr(name_ptr).bits();
        let line_bits = MoltObject::from_ptr(line_ptr).bits();
        let tuple_ptr = alloc_tuple(
            _py,
            &[
                filename_bits,
                lineno_bits,
                end_lineno_bits,
                colno_bits,
                end_colno_bits,
                name_bits,
                line_bits,
            ],
        );
        dec_ref_bits(_py, filename_bits);
        dec_ref_bits(_py, end_lineno_bits);
        dec_ref_bits(_py, colno_bits);
        dec_ref_bits(_py, end_colno_bits);
        dec_ref_bits(_py, name_bits);
        dec_ref_bits(_py, line_bits);
        if tuple_ptr.is_null() {
            for bits in tuples {
                dec_ref_bits(_py, bits);
            }
            return MoltObject::none().bits();
        }
        tuples.push(MoltObject::from_ptr(tuple_ptr).bits());
    }
    let list_ptr = alloc_list(_py, tuples.as_slice());
    for bits in tuples {
        dec_ref_bits(_py, bits);
    }
    if list_ptr.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(list_ptr).bits()
    }
}

fn traceback_summary_caret_plan(
    data: &molt_obj_model::unicode::UnicodeData,
    lines: &[Vec<u8>],
    start: i64,
    end: i64,
    include_calls: bool,
) -> (bool, Option<(usize, usize)>) {
    if start < 0 || end < 0 {
        return (false, None);
    }
    let Some(first_line) = lines.first() else {
        return (false, None);
    };
    let Some(last_line) = lines.last() else {
        return (false, None);
    };
    let start = (start as usize).min(traceback_chars(first_line).count());
    let end = (end as usize).min(traceback_chars(last_line).count());
    let source = lines.join(b"\n".as_slice());
    let source_len = traceback_chars(&source).count();
    let suffix_len = traceback_chars(last_line).count() - end;
    let selected_end = source_len.saturating_sub(suffix_len);
    if selected_end < start {
        return (false, None);
    }
    let segment = traceback_slice(&source, start, selected_end);
    let anchor = std::str::from_utf8(segment)
        .ok()
        .and_then(|segment| traceback_caret_anchor(data, segment, include_calls));
    if anchor.is_some() {
        // CPython suppresses a call that is the entire RHS of a simple
        // assignment, even though the selected segment itself is a Call.
        if include_calls
            && let Ok(source_text) = std::str::from_utf8(&source)
            && let Ok(pyast::Mod::Module(module)) =
                parse_python(source_text, ParseMode::Module, "<traceback>")
            && let [statement] = module.body.as_slice()
        {
            let value = match statement {
                pyast::Stmt::Assign(node) if matches!(node.targets.as_slice(), [pyast::Expr::Name(_)])
                    && matches!(node.value.as_ref(), pyast::Expr::Call(_)) => Some(node.value.as_ref()),
                pyast::Stmt::Return(node) => node.value.as_deref().filter(|value|
                    matches!(value, pyast::Expr::Call(call) if matches!(call.func.as_ref(), pyast::Expr::Name(_)))),
                _ => None,
            };
            if let Some(value) = value {
                // CPython compares AST byte columns to the selected character
                // columns here, including its behavior for non-ASCII prefixes.
                let value_start = u32::from(value.range().start()) as usize;
                let value_end = u32::from(value.range().end()) as usize;
                let last_line_start = source
                    .iter()
                    .rposition(|byte| *byte == b'\n')
                    .map_or(0, |byte| byte + 1);
                if value_start == start && value_end == last_line_start + end {
                    return (false, anchor);
                }
            }
        }
        return (true, anchor);
    }
    (
        traceback_chars(first_line)
            .take(start)
            .any(|ch| !traceback_whitespace(data, ch))
            || traceback_chars(last_line)
                .skip(end)
                .any(|ch| !traceback_whitespace(data, ch)),
        anchor,
    )
}

fn traceback_byte_offset_to_char_offset(line: impl AsRef<[u8]>, offset: i64) -> i64 {
    if offset < 0 {
        return -1;
    }
    let bytes = line.as_ref();
    bytes[..(offset as usize).min(bytes.len())]
        .iter()
        .filter(|byte| **byte & 0xc0 != 0x80)
        .count() as i64
}

fn traceback_payload_frame_source_lines_for_target(
    frame: &TracebackPayloadFrame,
    target: (i64, i64),
) -> Vec<Vec<u8>> {
    let data =
        molt_obj_model::unicode::UnicodeData::for_version(target).expect("admitted Python target");
    let full_span = target >= (3, 13);
    let display_width = |line: &[u8], offset| traceback_display_width(line, offset, target);
    let raw_lines = traceback_text_lines(&frame.line);
    let first = raw_lines.first().copied().unwrap_or(b"");
    if traceback_trim(data, &frame.line).is_empty() {
        return Vec::new();
    }
    if !full_span {
        // 3.12 includes the original terminator in its column translation.
        let first = frame
            .line
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .unwrap_or(b"");
        let mut result = vec![[b"    ".as_slice(), traceback_trim(data, first), b"\n"].concat()];
        if frame.colno < 0 || frame.end_colno < 0 {
            return result;
        }
        let start = traceback_byte_offset_to_char_offset(first, frame.colno) as usize;
        let end = if frame.end_lineno > frame.lineno {
            let leading = traceback_chars(first)
                .take_while(|cp| traceback_whitespace(data, *cp))
                .count();
            leading + traceback_chars(traceback_trim(data, first)).count()
        } else {
            traceback_byte_offset_to_char_offset(first, frame.end_colno) as usize
        };
        let segment = traceback_slice(first, start, end);
        let anchor = if frame.end_lineno == frame.lineno {
            std::str::from_utf8(segment)
                .ok()
                .and_then(|segment| traceback_caret_anchor(data, segment, false))
        } else {
            None
        };
        if end.saturating_sub(start) < traceback_chars(traceback_trim(data, first)).count()
            || anchor.is_some_and(|(left, right)| right > left)
        {
            let stripped = traceback_chars(first).count()
                - traceback_chars(traceback_trim(data, first)).count();
            let padding = (display_width(first, start) + 1).saturating_sub(stripped);
            let extent = display_width(first, end).saturating_sub(display_width(first, start));
            let mut indicator = format!("    {}", " ".repeat(padding));
            if let Some((left, right)) = anchor {
                let left = display_width(segment, left);
                let right = display_width(segment, right);
                indicator.push_str(&"~".repeat(left));
                indicator.push_str(&"^".repeat(right.saturating_sub(left)));
                indicator.push_str(&"~".repeat(extent.saturating_sub(right)));
            } else {
                indicator.push_str(&"^".repeat(extent));
            }
            indicator.push('\n');
            result.push(indicator.into_bytes());
        }
        return result;
    }
    if frame.colno < 0 || frame.end_colno < 0 {
        return vec![[b"    ".as_slice(), traceback_trim(data, first), b"\n"].concat()];
    }
    let dedented = molt_stdlib_text::textwrap::textwrap_dedent_bytes(&frame.line);
    let lines: Vec<Vec<u8>> = traceback_text_lines(&dedented)
        .into_iter()
        .map(<[u8]>::to_vec)
        .collect();
    if lines.is_empty() {
        return Vec::new();
    }
    let raw_last = raw_lines.last().copied().unwrap_or(b"");
    let removed = traceback_chars(first)
        .count()
        .saturating_sub(traceback_chars(&lines[0]).count()) as i64;
    let start = (traceback_byte_offset_to_char_offset(first, frame.colno) - removed).max(0);
    let end = (traceback_byte_offset_to_char_offset(raw_last, frame.end_colno) - removed).max(0);
    let last = lines.len() - 1;
    let (show, anchor) = traceback_summary_caret_plan(data, &lines, start, end, true);
    let position = |offset: usize| {
        let mut remaining = offset + start as usize;
        for (index, line) in lines.iter().enumerate() {
            let count = traceback_chars(line).count();
            if remaining <= count || index == last {
                return (index, display_width(line, remaining));
            }
            remaining -= count + 1;
        }
        unreachable!("source contains at least one line")
    };
    let anchor = anchor.map(|(left, right)| (position(left), position(right)));
    let mut significant = std::collections::BTreeSet::from([0, last]);
    if let Some((left, right)) = anchor {
        for index in [left.0, right.0] {
            significant.extend(index.saturating_sub(1)..=(index + 1).min(last));
        }
    }
    let output_line = |index: usize, result: &mut Vec<u8>| {
        let line = &lines[index];
        result.extend_from_slice(line);
        result.push(b'\n');
        if !show {
            return;
        }
        let whitespace = traceback_chars(line)
            .take_while(|cp| traceback_whitespace(data, *cp))
            .count();
        let extent = display_width(
            line,
            if index == last {
                end as usize
            } else {
                traceback_chars(line).count()
            },
        );
        let start_display = if index == 0 {
            display_width(line, start as usize)
        } else {
            0
        };
        for col in 0..extent {
            result.push(if col < whitespace || col < start_display {
                b' '
            } else if let Some((left, right)) = anchor {
                if (index, col) >= left && (index, col) < right {
                    b'^'
                } else {
                    b'~'
                }
            } else {
                b'^'
            });
        }
        result.push(b'\n');
    };
    let mut result = Vec::new();
    let mut previous = None;
    for index in significant {
        if let Some(prev) = previous {
            if index == prev + 2 {
                output_line(index - 1, &mut result);
            } else if index > prev + 2 {
                result
                    .extend_from_slice(format!("...<{} lines>...\n", index - prev - 1).as_bytes());
            }
        }
        output_line(index, &mut result);
        previous = Some(index);
    }
    let rendered = molt_stdlib_text::textwrap::textwrap_dedent_bytes(&result);
    traceback_text_lines(&rendered)
        .into_iter()
        .map(|line| [b"    ".as_slice(), line, b"\n"].concat())
        .collect()
}

fn traceback_payload_frame_source_lines(
    _py: &PyToken<'_>,
    frame: &TracebackPayloadFrame,
) -> Vec<Vec<u8>> {
    traceback_payload_frame_source_lines_for_target(frame, runtime_target_version(_py))
}

/// Column offsets are measured in strict UTF-8 by CPython. Filename, function
/// name and source without columns remain lossless Python text. Validate only
/// the source lines that participate in byte-offset translation for this target.
fn traceback_require_column_text(
    py: &PyToken<'_>,
    frame: &TracebackPayloadFrame,
) -> Result<(), u64> {
    let data = crate::object::ops::unicode_data(py);
    if frame.colno < 0 || frame.end_colno < 0 || traceback_trim(data, &frame.line).is_empty() {
        return Ok(());
    }
    let validate = |bytes: &[u8]| {
        if std::str::from_utf8(bytes).is_ok() {
            return Ok(());
        }
        // Allocate only for the error path, so the canonical codec boundary
        // can retain the original Python string and exact surrogate span.
        let ptr = alloc_string(py, bytes);
        if ptr.is_null() {
            return Err(MoltObject::none().bits());
        }
        let bits = MoltObject::from_ptr(ptr).bits();
        let valid = crate::object::ops_string::require_strict_utf8(py, bits);
        dec_ref_bits(py, bits);
        if valid {
            Ok(())
        } else {
            Err(MoltObject::none().bits())
        }
    };
    if runtime_target_minor(py) < 13 {
        return validate(&frame.line);
    }
    let lines = traceback_text_lines(&frame.line);
    let first = lines.first().copied().unwrap_or(b"");
    let last_index = frame.end_lineno.saturating_sub(frame.lineno).max(0) as usize;
    let Some(last) = lines.get(last_index).copied() else {
        return Err(raise_exception::<_>(
            py,
            BuiltinExc::IndexError,
            "list index out of range",
        ));
    };
    validate(first)?;
    validate(last)
}

pub(crate) fn traceback_payload_format_frame(
    _py: &PyToken<'_>,
    frame: &TracebackPayloadFrame,
) -> Result<Vec<u8>, u64> {
    traceback_require_column_text(_py, frame)?;
    let mut entry = [
        b"  File \"".as_slice(),
        &frame.filename,
        format!("\", line {}, in ", frame.lineno).as_bytes(),
        &frame.name,
        b"\n",
    ]
    .concat();
    for line in traceback_payload_frame_source_lines(_py, frame) {
        entry.extend_from_slice(&line);
    }
    Ok(entry)
}

/// Each entry is one complete frame, as required by format_stack/format_tb.
pub(crate) fn traceback_payload_to_formatted_entries(
    _py: &PyToken<'_>,
    payload: &[TracebackPayloadFrame],
) -> Result<Vec<Vec<u8>>, u64> {
    const RECURSIVE_CUTOFF: usize = 3;
    let mut entries = Vec::with_capacity(payload.len());
    let mut index = 0;
    while index < payload.len() {
        let first = &payload[index];
        let mut run_end = index + 1;
        while run_end < payload.len() {
            let next = &payload[run_end];
            if next.filename != first.filename
                || next.lineno != first.lineno
                || next.name != first.name
            {
                break;
            }
            run_end += 1;
        }
        for frame in &payload[index..run_end.min(index + RECURSIVE_CUTOFF)] {
            entries.push(traceback_payload_format_frame(_py, frame)?);
        }
        let omitted = run_end - index - RECURSIVE_CUTOFF.min(run_end - index);
        if omitted > 0 {
            entries.push(
                format!(
                    "  [Previous line repeated {} more time{}]\n",
                    omitted,
                    if omitted == 1 { "" } else { "s" }
                )
                .into_bytes(),
            );
        }
        index = run_end;
    }
    Ok(entries)
}

fn traceback_payload_failure(py: &PyToken<'_>) -> u64 {
    if exception_pending(py) {
        MoltObject::none().bits()
    } else {
        raise_exception(py, BuiltinExc::MemoryError, "out of memory")
    }
}

pub(crate) fn traceback_exception_chain_collect<'a, 'py>(
    py: &'a PyToken<'py>,
    value_bits: u64,
    limit: Option<usize>,
    nodes: &mut Vec<TracebackExceptionChainNode<'a, 'py>>,
    seen: &mut HashMap<u64, usize>,
    depth: usize,
    sources: &mut PrintedSources,
) -> Result<usize, u64> {
    if let Some(index) = seen.get(&value_bits) {
        return Ok(*index);
    }
    if depth > 1024 {
        return Err(raise_exception(
            py,
            BuiltinExc::RuntimeError,
            "traceback exception chain recursion too deep",
        ));
    }
    let value = ExceptionValue::pin(py, value_bits);
    let Some(storage) = ExceptionStorage::for_exception(py, value.bits()) else {
        return Err(raise_exception(
            py,
            BuiltinExc::TypeError,
            "value must be an exception instance",
        ));
    };
    let traceback = exception_field(py, value.bits(), ExceptionFieldSlot::Traceback)
        .ok_or_else(|| traceback_payload_failure(py))?;
    let cause = exception_field(py, value.bits(), ExceptionFieldSlot::Cause)
        .ok_or_else(|| traceback_payload_failure(py))?;
    let context = exception_field(py, value.bits(), ExceptionFieldSlot::Context)
        .ok_or_else(|| traceback_payload_failure(py))?;
    let suppress_context = storage.suppress_context();
    let frames = traceback_payload_from_source(py, traceback.bits(), limit, sources);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    let index = nodes.len();
    seen.insert(value_bits, index);
    nodes.push(TracebackExceptionChainNode {
        value,
        frames,
        suppress_context,
        cause_index: None,
        context_index: None,
    });
    if !obj_from_bits(cause.bits()).is_none() {
        if !exception_is_instance(py, cause.bits()) {
            return Err(raise_exception(
                py,
                BuiltinExc::TypeError,
                "exception __cause__ must be an exception instance or None",
            ));
        }
        nodes[index].cause_index = Some(traceback_exception_chain_collect(
            py,
            cause.bits(),
            limit,
            nodes,
            seen,
            depth + 1,
            sources,
        )?);
    }
    if !suppress_context && !obj_from_bits(context.bits()).is_none() {
        if !exception_is_instance(py, context.bits()) {
            return Err(raise_exception(
                py,
                BuiltinExc::TypeError,
                "exception __context__ must be an exception instance or None",
            ));
        }
        nodes[index].context_index = Some(traceback_exception_chain_collect(
            py,
            context.bits(),
            limit,
            nodes,
            seen,
            depth + 1,
            sources,
        )?);
    }
    Ok(index)
}

pub(crate) fn traceback_exception_chain_payload_bits(
    py: &PyToken<'_>,
    value_bits: u64,
    limit: Option<usize>,
) -> Result<u64, u64> {
    let mut nodes = Vec::new();
    let mut seen = HashMap::new();
    let sources = &mut PrintedSources::default();
    traceback_exception_chain_collect(py, value_bits, limit, &mut nodes, &mut seen, 0, sources)?;
    let mut tuples = Vec::with_capacity(nodes.len());
    for node in nodes {
        let frames = ExceptionValue::adopt(py, traceback_payload_to_list(py, &node.frames));
        if obj_from_bits(frames.bits()).is_none() || exception_pending(py) {
            return Err(traceback_payload_failure(py));
        }
        let cause = ExceptionValue::adopt(
            py,
            match node.cause_index {
                Some(index) => int_bits_from_i64(py, index as i64),
                None => MoltObject::none().bits(),
            },
        );
        let context = ExceptionValue::adopt(
            py,
            match node.context_index {
                Some(index) => int_bits_from_i64(py, index as i64),
                None => MoltObject::none().bits(),
            },
        );
        if exception_pending(py) {
            return Err(MoltObject::none().bits());
        }
        let tuple = alloc_tuple(
            py,
            &[
                node.value.bits(),
                frames.bits(),
                MoltObject::from_bool(node.suppress_context).bits(),
                cause.bits(),
                context.bits(),
            ],
        );
        if tuple.is_null() {
            return Err(traceback_payload_failure(py));
        }
        tuples.push(ExceptionValue::adopt(
            py,
            MoltObject::from_ptr(tuple).bits(),
        ));
    }
    let tuple_bits: Vec<_> = tuples.iter().map(ExceptionValue::bits).collect();
    let list = alloc_list(py, &tuple_bits);
    if list.is_null() {
        Err(traceback_payload_failure(py))
    } else {
        Ok(MoltObject::from_ptr(list).bits())
    }
}
