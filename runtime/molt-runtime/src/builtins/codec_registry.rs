//! The codec registry of one runtime (Python/codecs.c): the search functions,
//! the cache of their answers and the error handlers.
//!
//! No lock is held while Python runs.

use crate::builtins::exceptions::{ExceptionValue, exception_last_bits_noinc};
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::module_table::{ModuleExecutionGuard, ModuleKey, ModuleLockFailure};
use crate::builtins::modules::{ModuleImportOutcome, module_import_attempt};
use crate::object::ops_encoding::{EncodingKind, normalize_encoding};
use crate::object::text_codec::{Handler, Pending};
use crate::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

/// The import of `encodings`, whose search function is the first one. A running
/// import has no value here: the execution lock of the module owns that fact.
#[derive(Clone, Copy, Default, PartialEq)]
enum Encodings {
    #[default]
    Unfinished,
    Imported,
    /// The image does not have the package.
    Absent,
}

#[derive(Default)]
struct Entries {
    encodings: Encodings,
    search_path: Vec<u64>,
    cache: HashMap<String, u64>,
    error_handlers: HashMap<String, u64>,
}

/// Every value owns one reference. A built-in error handler has no entry
/// until a program registers its own function under that name.
#[derive(Default)]
pub(crate) struct CodecRegistry {
    entries: Mutex<Entries>,
    built_in_handlers: [AtomicU64; Handler::ALL.len()],
    /// One bit for each built-in name that a program registered.
    replaced: AtomicU8,
}

impl CodecRegistry {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Detach every entry at runtime teardown, then release them. A release
    /// can run Python.
    pub(crate) fn clear(&self, py: &PyToken<'_>) -> bool {
        let entries = std::mem::take(&mut *self.entries());
        self.replaced.store(0, Ordering::Release);
        let detached: Vec<u64> = entries
            .search_path
            .into_iter()
            .chain(entries.cache.into_values())
            .chain(entries.error_handlers.into_values())
            .chain(
                self.built_in_handlers
                    .iter()
                    .map(|slot| slot.swap(0, Ordering::AcqRel))
                    .filter(|&bits| bits != 0),
            )
            .collect();
        for &bits in &detached {
            dec_ref_bits(py, bits);
        }
        !detached.is_empty()
    }
}

fn registry<'a>(py: &PyToken<'a>) -> &'a CodecRegistry {
    &runtime_state(py).codecs
}

fn failed<T>(py: &PyToken<'_>, kind: BuiltinExc, message: &str) -> Result<T, Pending> {
    raise_exception::<()>(py, kind, message);
    Err(Pending)
}

fn checked<'a, 'py>(py: &'a PyToken<'py>, bits: u64) -> Result<ExceptionValue<'a, 'py>, Pending> {
    let value = ExceptionValue::adopt(py, bits);
    if exception_pending(py) {
        return Err(Pending);
    }
    Ok(value)
}

pub(crate) fn text_object<'a, 'py>(
    py: &'a PyToken<'py>,
    text: &[u8],
) -> Result<ExceptionValue<'a, 'py>, Pending> {
    let ptr = alloc_string(py, text);
    if ptr.is_null() {
        return Err(Pending);
    }
    Ok(ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits()))
}

pub(crate) fn name_argument(
    py: &PyToken<'_>,
    bits: u64,
    label: &str,
    expected: &str,
) -> Result<String, Pending> {
    crate::object::ops_string::utf8_argument(py, bits, label, expected).ok_or(Pending)
}

// ─── Error handlers ──────────────────────────────────────────────────────────

pub(crate) fn replaces(py: &PyToken<'_>, handler: Handler) -> bool {
    registry(py).replaced.load(Ordering::Acquire) & (1 << handler as u8) != 0
}

/// The function object of a built-in handler. CPython creates it without a
/// module, so its `__module__` is None.
fn built_in_handler(py: &PyToken<'_>, handler: Handler) -> Result<u64, Pending> {
    use crate::builtins::functions::native_callable::{NativeCallableName, NativeCallableSpec};
    let (name, callable): (NameId, RuntimeCallableRef) = match handler {
        Handler::Strict => (NameId::StrictErrors, fn_ref!(molt_codecs_strict_errors)),
        Handler::Ignore => (NameId::IgnoreErrors, fn_ref!(molt_codecs_ignore_errors)),
        Handler::Replace => (NameId::ReplaceErrors, fn_ref!(molt_codecs_replace_errors)),
        Handler::Xmlcharrefreplace => (
            NameId::XmlcharrefreplaceErrors,
            fn_ref!(molt_codecs_xmlcharrefreplace_errors),
        ),
        Handler::Backslashreplace => (
            NameId::BackslashreplaceErrors,
            fn_ref!(molt_codecs_backslashreplace_errors),
        ),
        Handler::Namereplace => (
            NameId::NamereplaceErrors,
            fn_ref!(molt_codecs_namereplace_errors),
        ),
        Handler::Surrogatepass => (
            NameId::SurrogatepassErrors,
            fn_ref!(molt_codecs_surrogatepass_errors),
        ),
        Handler::Surrogateescape => (
            NameId::SurrogateescapeErrors,
            fn_ref!(molt_codecs_surrogateescape_errors),
        ),
    };
    let slot = &registry(py).built_in_handlers[handler as usize];
    let bits = crate::object::init_atomic_bits(py, slot, || {
        crate::builtins::methods::alloc_builtin_function_with_signature(
            py,
            NativeCallableSpec {
                name: Some(NativeCallableName::Known(name)),
                ..NativeCallableSpec::uncached_function()
            },
            callable,
            crate::intrinsics::public_objects_generated::PublicSignatureSpec {
                arity: 1,
                positional: &[b"exception"],
                posonly: 1,
                vararg: false,
                varkw: false,
                defaults: &[],
                kwonly: &[],
                kwdefaults: &[],
            },
            &[],
        )
    });
    if bits == 0 {
        return Err(Pending);
    }
    inc_ref_bits(py, bits);
    Ok(bits)
}

/// An owned reference to the handler of this name.
pub(crate) fn error_handler(py: &PyToken<'_>, name: &str) -> Result<u64, Pending> {
    if let Some(&bits) = registry(py).entries().error_handlers.get(name) {
        // Take the reference before a replacement can release the entry.
        inc_ref_bits(py, bits);
        return Ok(bits);
    }
    match Handler::named(name) {
        Some(handler) => built_in_handler(py, handler),
        None => failed(
            py,
            BuiltinExc::LookupError,
            &format!("unknown error handler name '{name:.400}'"),
        ),
    }
}

pub(crate) fn molt_codecs_register_error_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    handler_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let Ok(name) = name_argument(py, name_bits, "register_error() argument 1", "str") else {
            return none;
        };
        if !crate::builtins::callable::is_callable_impl(py, handler_bits) {
            return raise_exception::<_>(py, BuiltinExc::TypeError, "handler must be callable");
        }
        inc_ref_bits(py, handler_bits);
        let registry = registry(py);
        if let Some(handler) = Handler::named(&name) {
            registry
                .replaced
                .fetch_or(1 << handler as u8, Ordering::AcqRel);
        }
        let previous = registry.entries().error_handlers.insert(name, handler_bits);
        if let Some(previous) = previous {
            dec_ref_bits(py, previous);
        }
        none
    })
}

/// 3.14 and later.
pub(crate) fn molt_codecs_unregister_error_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Ok(name) = name_argument(py, name_bits, "_unregister_error() argument", "str") else {
            return MoltObject::none().bits();
        };
        if Handler::named(&name).is_some() {
            return raise_exception::<_>(
                py,
                BuiltinExc::ValueError,
                &format!("cannot un-register built-in error handler '{name}'"),
            );
        }
        let removed = registry(py).entries().error_handlers.remove(&name);
        if let Some(bits) = removed {
            dec_ref_bits(py, bits);
        }
        MoltObject::from_bool(removed.is_some()).bits()
    })
}

pub(crate) fn molt_codecs_lookup_error_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        name_argument(py, name_bits, "lookup_error() argument", "str")
            .and_then(|name| error_handler(py, &name))
            .unwrap_or_else(|Pending| MoltObject::none().bits())
    })
}

// ─── Search functions ────────────────────────────────────────────────────────

/// `_Py_normalize_encoding`: each run of other characters is one underscore,
/// and none starts or ends the name.
fn collapse_punctuation(name: &str, lower: bool) -> String {
    let mut out = String::with_capacity(name.len());
    let mut gap = false;
    for byte in name.bytes() {
        if !byte.is_ascii_alphanumeric() && byte != b'.' {
            gap = true;
            continue;
        }
        if gap && !out.is_empty() {
            out.push('_');
        }
        gap = false;
        let byte = if lower {
            byte.to_ascii_lowercase()
        } else {
            byte
        };
        out.push(char::from(byte));
    }
    out
}

/// 3.15 and later. `encodings.normalize_encoding` calls it.
pub(crate) fn molt_codecs_normalize_encoding_attached_body(
    _py: &crate::PyToken<'_>,
    encoding_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let label = "_normalize_encoding() argument 'encoding'";
        name_argument(py, encoding_bits, label, "str")
            .and_then(|name| text_object(py, collapse_punctuation(&name, false).as_bytes()))
            .map_or(MoltObject::none().bits(), ExceptionValue::into_bits)
    })
}

/// CPython imports `encodings` at startup, so its search function is first.
/// Molt imports it for the first program that needs a search function. An
/// image without the package has only the program's own functions.
///
/// The first search and a program's own import can meet in two threads. Both
/// hold the execution lock of the module, so the second waits for the first.
fn search_encodings_first(py: &PyToken<'_>) -> Result<Encodings, Pending> {
    let state = || registry(py).entries().encodings;
    if state() != Encodings::Unfinished {
        return Ok(state());
    }
    let key = ModuleKey::of(NameId::Encodings.as_str());
    let import = match ModuleExecutionGuard::acquire(py, key) {
        Ok(guard) => guard,
        // The importing thread waits for this one, which goes on with the
        // functions that are there, as an import cycle does.
        Err(ModuleLockFailure::Cycle) => return Ok(Encodings::Unfinished),
        Err(ModuleLockFailure::Exception) => return Err(Pending),
    };
    // This thread runs the package itself, and the package registers.
    if import.is_nested() || state() != Encodings::Unfinished {
        return Ok(state());
    }
    let name = NameId::Encodings.bits(py);
    if name == 0 {
        return Err(Pending);
    }
    let done = match module_import_attempt(name) {
        Ok(ModuleImportOutcome::Imported(bits)) => {
            dec_ref_bits(py, bits);
            Encodings::Imported
        }
        Ok(ModuleImportOutcome::Missing { .. }) => Encodings::Absent,
        Err(_) => return Err(Pending),
    };
    registry(py).entries().encodings = done;
    Ok(done)
}

pub(crate) fn molt_codecs_register_attached_body(
    _py: &crate::PyToken<'_>,
    search_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        if search_encodings_first(py).is_err() {
            return none;
        }
        if !crate::builtins::callable::is_callable_impl(py, search_bits) {
            return raise_exception::<_>(py, BuiltinExc::TypeError, "argument must be callable");
        }
        inc_ref_bits(py, search_bits);
        registry(py).entries().search_path.push(search_bits);
        none
    })
}

pub(crate) fn molt_codecs_unregister_attached_body(
    _py: &crate::PyToken<'_>,
    search_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let released = {
            let mut entries = registry(py).entries();
            entries
                .search_path
                .iter()
                .position(|&bits| bits == search_bits)
                .map(|index| {
                    let bits = entries.search_path.remove(index);
                    (bits, std::mem::take(&mut entries.cache))
                })
        };
        if let Some((bits, cache)) = released {
            dec_ref_bits(py, bits);
            for bits in cache.into_values() {
                dec_ref_bits(py, bits);
            }
        }
        MoltObject::none().bits()
    })
}

/// The four items of a search function's answer.
fn codec_items(codec: u64) -> Option<[u64; 4]> {
    let ptr = obj_from_bits(codec).as_ptr()?;
    unsafe {
        crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| items.try_into().ok())
    }
    .flatten()
}

fn lookup<'a, 'py>(
    py: &'a PyToken<'py>,
    encoding: &str,
) -> Result<ExceptionValue<'a, 'py>, Pending> {
    let encodings = search_encodings_first(py)?;
    let key = if crate::object::ops_sys::runtime_target_at_least(py, 3, 15) {
        encoding.to_ascii_lowercase().replace(' ', "-")
    } else {
        collapse_punctuation(encoding, true)
    };
    let registry = registry(py);
    // A search function can register another one. This search ends with the
    // functions that were there at its start.
    let count = {
        let entries = registry.entries();
        if let Some(&bits) = entries.cache.get(&key) {
            return Ok(ExceptionValue::pin(py, bits));
        }
        entries.search_path.len()
    };
    if count == 0 && encodings != Encodings::Absent {
        return failed(
            py,
            BuiltinExc::LookupError,
            "no codec search functions registered: can't find encoding",
        );
    }
    let name = text_object(py, key.as_bytes())?;
    for index in 0..count {
        let search = registry
            .entries()
            .search_path
            .get(index)
            .map(|&bits| ExceptionValue::pin(py, bits));
        let Some(search) = search else {
            return failed(py, BuiltinExc::IndexError, "list index out of range");
        };
        let codec = checked(py, unsafe {
            call_callable1(py, search.bits(), name.bits())
        })?;
        if obj_from_bits(codec.bits()).is_none() {
            continue;
        }
        if codec_items(codec.bits()).is_none() {
            return failed(
                py,
                BuiltinExc::TypeError,
                "codec search functions must return 4-tuples",
            );
        }
        inc_ref_bits(py, codec.bits());
        let previous = registry.entries().cache.insert(key, codec.bits());
        if let Some(previous) = previous {
            dec_ref_bits(py, previous);
        }
        return Ok(codec);
    }
    failed(
        py,
        BuiltinExc::LookupError,
        &format!("unknown encoding: {encoding}"),
    )
}

pub(crate) fn molt_codecs_lookup_attached_body(
    _py: &crate::PyToken<'_>,
    encoding_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        name_argument(py, encoding_bits, "lookup() argument", "str")
            .and_then(|name| lookup(py, &name))
            .map_or(MoltObject::none().bits(), ExceptionValue::into_bits)
    })
}

// ─── Conversion through the registry ─────────────────────────────────────────

#[derive(Clone, Copy)]
pub(crate) enum Direction {
    Encode,
    Decode,
}

impl Direction {
    const fn verb(self) -> &'static str {
        match self {
            Self::Encode => "encoding",
            Self::Decode => "decoding",
        }
    }
}

/// Name the codec on the exception that it raised.
pub(crate) fn note_failure(py: &PyToken<'_>, direction: Direction, encoding: &str) {
    let Some(exception) = exception_last_bits_noinc(py) else {
        return;
    };
    let note = format!("{} with '{encoding}' codec failed", direction.verb());
    crate::builtins::exceptions::with_saved_raised_exception(py, || {
        let Ok(note) = text_object(py, note.as_bytes()) else {
            return false;
        };
        let result = crate::builtins::exceptions::molt_exception_add_note_attached_body(
            py,
            exception,
            note.bits(),
        );
        dec_ref_bits(py, result);
        !exception_pending(py)
    });
}

/// The names that `str.encode` and `bytes.decode` convert without the
/// registry. Their failures carry no note.
fn converts_directly(encoding: &str) -> bool {
    matches!(
        collapse_punctuation(encoding, true).as_str(),
        "utf_8"
            | "utf8"
            | "utf_16"
            | "utf16"
            | "utf_32"
            | "utf32"
            | "ascii"
            | "us_ascii"
            | "latin1"
            | "latin_1"
            | "iso_8859_1"
            | "iso8859_1"
    )
}

/// `text_only` is the rule of `str.encode` and `bytes.decode`: a codec that
/// does not convert text is refused by name.
fn call_codec<'a, 'py>(
    py: &'a PyToken<'py>,
    direction: Direction,
    object: u64,
    encoding: &str,
    errors: Option<u64>,
    text_only: bool,
) -> Result<ExceptionValue<'a, 'py>, Pending> {
    let codec = lookup(py, encoding)?;
    if text_only {
        let marker = NameId::PrivateIsTextEncoding.bits(py);
        if marker == 0 {
            return Err(Pending);
        }
        let marker = checked(
            py,
            molt_getattr_builtin_attached_body(py, codec.bits(), marker, missing_bits(py)),
        )?;
        if marker.bits() != missing_bits(py)
            && !crate::object::ops::truth_value(py, obj_from_bits(marker.bits()))
                .map_err(|()| Pending)?
        {
            let other = match direction {
                Direction::Encode => "codecs.encode()",
                Direction::Decode => "codecs.decode()",
            };
            return failed(
                py,
                BuiltinExc::LookupError,
                &format!(
                    "'{encoding:.400}' is not a text encoding; use {other} to handle arbitrary codecs"
                ),
            );
        }
    }
    let [encoder, decoder, ..] = codec_items(codec.bits()).ok_or(Pending)?;
    let function = ExceptionValue::pin(
        py,
        match direction {
            Direction::Encode => encoder,
            Direction::Decode => decoder,
        },
    );
    let result = checked(py, unsafe {
        match errors {
            Some(errors) => call_callable2(py, function.bits(), object, errors),
            None => call_callable1(py, function.bits(), object),
        }
    });
    let result = match result {
        Ok(result) => result,
        Err(Pending) => {
            note_failure(py, direction, encoding);
            return Err(Pending);
        }
    };
    let value = obj_from_bits(result.bits()).as_ptr().and_then(|ptr| {
        unsafe {
            crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| match items {
                [value, _] => Some(ExceptionValue::pin(py, *value)),
                _ => None,
            })
        }
        .flatten()
    });
    match value {
        Some(value) => Ok(value),
        None => failed(
            py,
            BuiltinExc::TypeError,
            match direction {
                Direction::Encode => "encoder must return a tuple (object, integer)",
                Direction::Decode => "decoder must return a tuple (object,integer)",
            },
        ),
    }
}

/// `str.encode` with a codec outside the runtime's own set
/// (`PyUnicode_AsEncodedString`).
pub(crate) fn encode_text(
    py: &PyToken<'_>,
    text: u64,
    encoding: &str,
    errors: Option<u64>,
) -> Result<u64, Pending> {
    let value = call_codec(py, Direction::Encode, text, encoding, errors, true)?;
    let object = obj_from_bits(value.bits());
    let kind = object.as_ptr().map(|ptr| unsafe { object_type_id(ptr) });
    if kind == Some(TYPE_ID_BYTES) {
        return Ok(value.into_bits());
    }
    if kind == Some(TYPE_ID_BYTEARRAY) {
        let message = format!(
            "encoder {encoding} returned bytearray instead of bytes; use codecs.encode() to encode to arbitrary types"
        );
        if !crate::builtins::warnings_ext::emit_runtime_warning(
            py,
            &message,
            BuiltinExc::RuntimeWarning,
        ) {
            return Err(Pending);
        }
        let bytes = unsafe { bytes_like_slice(crate::ptr_from_bits(value.bits())) }
            .unwrap_or_default()
            .to_vec();
        let ptr = alloc_bytes(py, &bytes);
        if ptr.is_null() {
            return Err(Pending);
        }
        return Ok(MoltObject::from_ptr(ptr).bits());
    }
    let found = type_name(py, object);
    failed(
        py,
        BuiltinExc::TypeError,
        &format!(
            "'{encoding:.400}' encoder returned '{found:.400}' instead of 'bytes'; use codecs.encode() to encode to arbitrary types"
        ),
    )
}

/// `bytes.decode` with a codec outside the runtime's own set
/// (`PyUnicode_Decode`). The decoder receives a memoryview.
pub(crate) fn decode_text(
    py: &PyToken<'_>,
    data: u64,
    encoding: &str,
    errors: Option<u64>,
) -> Result<u64, Pending> {
    let view = checked(py, crate::molt_memoryview_new_attached_body(py, data))?;
    let view = checked(
        py,
        crate::molt_memoryview_toreadonly_attached_body(py, view.bits()),
    )?;
    let value = call_codec(py, Direction::Decode, view.bits(), encoding, errors, true)?;
    let object = obj_from_bits(value.bits());
    if object
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
    {
        return Ok(value.into_bits());
    }
    let found = type_name(py, object);
    failed(
        py,
        BuiltinExc::TypeError,
        &format!(
            "'{encoding:.400}' decoder returned '{found:.400}' instead of 'str'; use codecs.decode() to decode to arbitrary types"
        ),
    )
}

/// Add the registry's note to a failure of a codec that the runtime ran itself.
pub(crate) fn note_native_failure(py: &PyToken<'_>, direction: Direction, encoding: &str) {
    if !converts_directly(encoding) {
        note_failure(py, direction, encoding);
    }
}

fn convert(
    py: &PyToken<'_>,
    direction: Direction,
    object: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> Result<u64, Pending> {
    let function = match direction {
        Direction::Encode => NameId::Encode,
        Direction::Decode => NameId::Decode,
    }
    .as_str();
    let missing = missing_bits(py);
    let encoding = if encoding_bits == missing {
        EncodingKind::Utf8.name().to_owned()
    } else {
        let label = format!("{function}() argument 'encoding'");
        name_argument(py, encoding_bits, &label, "str")?
    };
    let given = (errors_bits != missing).then_some(errors_bits);
    let errors = match given {
        Some(bits) => {
            let label = format!("{function}() argument 'errors'");
            Some(name_argument(py, bits, &label, "str")?)
        }
        None => None,
    };
    let Some(kind) = normalize_encoding(&encoding) else {
        return call_codec(py, direction, object, &encoding, given, false)
            .map(ExceptionValue::into_bits);
    };
    let errors = errors.as_deref().unwrap_or("strict");
    let result = match direction {
        Direction::Encode => crate::builtins::codecs::encode_object(py, object, kind, errors),
        Direction::Decode => crate::builtins::codecs::decode_object(py, object, kind, errors),
    };
    if result.is_err() {
        note_failure(py, direction, &encoding);
    }
    result
}

pub(crate) fn molt_codecs_decode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        convert(py, Direction::Decode, obj_bits, encoding_bits, errors_bits)
            .unwrap_or_else(|Pending| MoltObject::none().bits())
    })
}

pub(crate) fn molt_codecs_encode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    encoding_bits: u64,
    errors_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        convert(py, Direction::Encode, obj_bits, encoding_bits, errors_bits)
            .unwrap_or_else(|Pending| MoltObject::none().bits())
    })
}

include!("../attached_exports_generated/builtins/codec_registry.rs");
