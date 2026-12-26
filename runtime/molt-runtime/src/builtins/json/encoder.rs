//! The encoder of CPython's `_json` (Modules/_json.c, 3.12 to 3.15).
//!
//! Open values live on the heap, so the depth of a value never uses the
//! native stack of a target. Text is string storage: a lone surrogate stays.
use super::*;
use crate::builtins::classes::class_fully_qualified_name;
use crate::builtins::exceptions::*;
use crate::builtins::numbers::{index_ssize_from_obj, int_subclass_value_bits_raw};
use crate::object::iterable::materialize_sequence;
use crate::object::list_storage::ListStorage;
use crate::object::ops_format::{string_obj_bytes, string_storage, with_string_bytes};
use crate::object::ops_sys::runtime_target_minor;
use crate::object::seq_access::{pin_item, with_immutable_tuple_slice};
use molt_obj_model::text_storage;
use molt_runtime_core::OwnedRuntimeValue as Owned;
use molt_runtime_core::float_repr::write_float;
use std::io::Write as _;

/// An exception is pending.
struct Raised;
type Encode<T> = Result<T, Raised>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Array,
    Object,
    /// A value that `default` replaced.
    Replaced,
}

/// The part of an open value that the encoder writes now. A failure there gets
/// a note; a failure of a separator, a name or an indent has no part.
enum Part<'a> {
    Index(usize),
    Name(Owned<'a>),
    Answer,
}

/// A value whose text is not complete.
struct Open<'a> {
    kind: Kind,
    value: Owned<'a>,
    /// The list or tuple to read, or the answer of `default`. An object
    /// without one reads the rows of its dict.
    items: Option<Owned<'a>>,
    at: usize,
    part: Option<Part<'a>>,
    empty: bool,
}

struct Encoder<'a, 'py> {
    py: &'a PyToken<'py>,
    minor: i64,
    markers: Option<*mut u8>,
    default: u64,
    encoder: u64,
    /// Escape past ASCII, when `encoder` is one of the two functions of `_json`.
    ascii: Option<bool>,
    /// The text of the indent, or the object that is no `str`.
    indent: Option<Result<&'a [u8], u64>>,
    key_separator: &'a [u8],
    item_separator: &'a [u8],
    sort_keys: bool,
    skipkeys: bool,
    allow_nan: bool,
    level: usize,
    out: Vec<u8>,
    open: Vec<Open<'a>>,
}

impl<'a> Encoder<'a, '_> {
    fn adopt(&self, bits: u64) -> Encode<Owned<'a>> {
        let value = unsafe { Owned::from_owned_bits(self.py.core_token(), bits) };
        match exception_pending(self.py) {
            true => Err(Raised),
            false => Ok(value),
        }
    }

    fn retain(&self, bits: u64) -> Owned<'a> {
        Owned::retain(self.py.core_token(), bits)
    }

    fn raise<T>(&self, kind: BuiltinExc, message: impl AsRef<[u8]>) -> Encode<T> {
        raise_exception_bytes::<()>(self.py, kind, message.as_ref());
        Err(Raised)
    }

    /// The `tp_name` of a value's type.
    fn given(&self, bits: u64) -> std::borrow::Cow<'static, str> {
        type_name(self.py, obj_from_bits(bits))
    }

    fn is(&self, class: u64, base: u64) -> bool {
        class == base
            || unsafe { crate::object::class_layout::is_real_subtype(self.py, class, base) }
    }

    fn full_name(&self, bits: u64) -> Vec<u8> {
        class_fully_qualified_name(self.py, type_of_bits(self.py, bits))
    }

    fn encode(&mut self, value: Owned<'a>) -> Encode<()> {
        self.begin(value)?;
        while let Some(top) = self.open.len().checked_sub(1) {
            let next = match self.open[top].kind {
                Kind::Array => self.next_item(top)?,
                Kind::Object => self.next_member(top)?,
                Kind::Replaced => self.open[top].items.take(),
            };
            match next {
                Some(value) => self.begin(value)?,
                None => self.close()?,
            }
        }
        Ok(())
    }

    /// Write a scalar or an empty container, or open the value.
    fn begin(&mut self, value: Owned<'a>) -> Encode<()> {
        let bits = value.bits();
        if self.quote(bits)? {
            return Ok(());
        }
        let mut out = std::mem::take(&mut self.out);
        let written = self.scalar(bits, &mut out);
        self.out = out;
        if written? {
            return Ok(());
        }
        let (class, builtin) = (type_of_bits(self.py, bits), builtin_classes(self.py));
        let (kind, items) = if [builtin.list, builtin.tuple]
            .iter()
            .any(|&base| self.is(class, base))
        {
            self.enter()?;
            let name =
                ["_iterencode_list", "encoder_listencode_list"][usize::from(self.minor > 14)];
            let message = format!("{name} needs a sequence");
            let items = materialize_sequence(self.py, bits, &message).ok_or(Raised)?;
            if self.item(&items, 0).is_none() {
                self.out.extend_from_slice(b"[]");
                return Ok(());
            }
            self.enter_container(bits, b'[')?;
            (Kind::Array, Some(items))
        } else if let Some(table) = self.table(bits)? {
            self.enter()?;
            if unsafe { dict_len(table) } == 0 {
                self.out.extend_from_slice(b"{}");
                return Ok(());
            }
            self.enter_container(bits, b'{')?;
            let exact = class == builtin.dict || class == builtin.frozendict;
            let listed = self.sort_keys || !exact;
            (Kind::Object, listed.then(|| self.items(bits)).transpose()?)
        } else {
            self.mark(bits)?;
            let answer = self.adopt(unsafe { call_callable1(self.py, self.default, bits) })?;
            self.enter()?;
            (Kind::Replaced, Some(answer))
        };
        self.open.push(Open {
            kind,
            value,
            items,
            at: 0,
            part: (kind == Kind::Replaced).then_some(Part::Answer),
            empty: true,
        });
        Ok(())
    }

    fn enter_container(&mut self, bits: u64, bracket: u8) -> Encode<()> {
        self.mark(bits)?;
        if let Some(Err(indent)) = self.indent {
            let given = self.given(indent);
            let message = format!("can only concatenate str (not \"{given}\") to str");
            return self.raise(BuiltinExc::TypeError, message);
        }
        self.out.push(bracket);
        self.level += 1;
        Ok(())
    }

    fn enter(&self) -> Encode<()> {
        if self.open.len() < MAX_DEPTH {
            return Ok(());
        }
        self.raise(
            BuiltinExc::RecursionError,
            "maximum recursion depth exceeded while encoding a JSON object",
        )
    }

    /// The storage of a dict or a frozendict.
    fn table(&self, bits: u64) -> Encode<Option<*mut u8>> {
        let value = obj_from_bits(bits).as_ptr();
        if value.is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_FROZENDICT) {
            return Ok(value);
        }
        let storage = crate::object::ops::dict_backing_bits(self.py, bits).map_err(|()| Raised)?;
        Ok(storage.and_then(|bits| obj_from_bits(bits).as_ptr()))
    }

    /// `PyMapping_Items`, in order when the encoder sorts names.
    fn items(&self, bits: u64) -> Encode<Owned<'a>> {
        let (py, none) = (self.py, MoltObject::none().bits());
        let method = crate::molt_get_attr_name_attached_body(py, bits, NameId::Items.bits(py));
        let method = self.adopt(method)?;
        let answer = self.adopt(unsafe { call_callable0(py, method.bits()) })?;
        let message = if self.minor < 15 {
            let (class, given) = (self.given(bits), self.given(answer.bits()));
            format!("{class}.items() returned a non-iterable (type {given})")
        } else {
            let names = [bits, answer.bits()].map(|bits| self.full_name(bits));
            let [class, given] = names.each_ref().map(|name| String::from_utf8_lossy(name));
            format!("{class}.items() must return an iterable, not {given}")
        };
        let rows = materialize_sequence(py, answer.bits(), &message).ok_or(Raised)?;
        // The rows can be the program's own list, so the sort needs a copy.
        let list = unsafe { crate::object::ops::list_from_iter_bits(py, rows.bits()) };
        let list = self.adopt(list.ok_or(Raised)?)?;
        if self.sort_keys && !crate::object::ops_list::sort_in_place(py, list.bits(), none, false) {
            return Err(Raised);
        }
        Ok(list)
    }

    /// An item of a list or a tuple as it is now: a callback can change it.
    fn item(&self, items: &Owned<'a>, index: usize) -> Option<Owned<'a>> {
        let item = match ListStorage::from_bits(self.py, items.bits()) {
            Some(list) => list.item(index),
            None => unsafe { pin_item(self.py, obj_from_bits(items.bits()).as_ptr()?, index) },
        }?;
        Some(unsafe { Owned::from_owned_bits(self.py.core_token(), item.into_bits()) })
    }

    fn next_item(&mut self, top: usize) -> Encode<Option<Owned<'a>>> {
        let open = &mut self.open[top];
        let index = open.at;
        open.at += 1;
        open.part = None;
        let items = self.open[top].items.as_ref();
        let item = items.and_then(|items| self.item(items, index));
        if item.is_some() {
            self.separate(top)?;
            self.open[top].part = Some(Part::Index(index));
        }
        Ok(item)
    }

    /// Write the next name that the encoder accepts, and give its value.
    fn next_member(&mut self, top: usize) -> Encode<Option<Owned<'a>>> {
        self.open[top].part = None;
        while let Some((name, value)) = self.member(top)? {
            let is_text = unsafe { with_string_bytes(obj_from_bits(name.bits()), |_| ()) };
            let text = match is_text {
                Some(()) => self.retain(name.bits()),
                None => {
                    let mut text = Vec::new();
                    if self.scalar(name.bits(), &mut text)? {
                        self.adopt(new_string(self.py, &text))?
                    } else if self.skipkeys {
                        continue;
                    } else {
                        let given = self.given(name.bits());
                        let expected = "keys must be str, int, float, bool or None";
                        let message = format!("{expected}, not {given}");
                        return self.raise(BuiltinExc::TypeError, message);
                    }
                }
            };
            self.separate(top)?;
            self.quote(text.bits())?;
            self.out.extend_from_slice(self.key_separator);
            self.open[top].part = Some(Part::Name(name));
            return Ok(Some(value));
        }
        Ok(None)
    }

    fn member(&mut self, top: usize) -> Encode<Option<(Owned<'a>, Owned<'a>)>> {
        let open = &self.open[top];
        let mut at = open.at;
        let row = if let Some(items) = &open.items {
            let Some(row) = self.item(items, at) else {
                return Ok(None);
            };
            at += 1;
            let pair = obj_from_bits(row.bits()).as_ptr().and_then(|ptr| unsafe {
                with_immutable_tuple_slice(ptr, |pair| <[u64; 2]>::try_from(pair).ok()).flatten()
            });
            let Some([name, value]) = pair else {
                return self.raise(BuiltinExc::ValueError, "items must return 2-tuples");
            };
            Some((self.retain(name), self.retain(value)))
        } else {
            let table = self.table(open.value.bits())?.ok_or(Raised)?;
            unsafe { dict_next_entry(table, &mut at) }
                .map(|row| (self.retain(row.key), self.retain(row.value)))
        };
        self.open[top].at = at;
        Ok(row)
    }

    /// End the value that is open last.
    fn close(&mut self) -> Encode<()> {
        let open = self.open.pop().expect("a value is open");
        self.unmark(open.value.bits())?;
        if open.kind != Kind::Replaced {
            self.level -= 1;
            if !open.empty {
                self.new_line()?;
            }
            self.out
                .push(if open.kind == Kind::Array { b']' } else { b'}' });
        }
        Ok(())
    }

    fn separate(&mut self, top: usize) -> Encode<()> {
        if !std::mem::replace(&mut self.open[top].empty, false) {
            self.out.extend_from_slice(self.item_separator);
        }
        self.new_line()
    }

    fn new_line(&mut self) -> Encode<()> {
        let Some(Ok(text)) = self.indent else {
            return Ok(());
        };
        let size = text.len().checked_mul(self.level);
        if !size.is_some_and(|size| self.out.try_reserve(size).is_ok()) {
            return self.raise(BuiltinExc::MemoryError, "");
        }
        self.out.push(b'\n');
        (0..self.level).for_each(|_| self.out.extend_from_slice(text));
        Ok(())
    }

    /// Write a `str` as a JSON string. False: the value is no `str`.
    fn quote(&mut self, bits: u64) -> Encode<bool> {
        let write = |text: &[u8]| self.ascii.map(|ascii| quote(text, ascii, &mut self.out));
        match unsafe { with_string_bytes(obj_from_bits(bits), write) } {
            None => return Ok(false),
            Some(Some(())) => return Ok(true),
            Some(None) => {}
        }
        let answer = self.adopt(unsafe { call_callable1(self.py, self.encoder, bits) })?;
        let write = |text: &[u8]| self.out.extend_from_slice(text);
        if unsafe { with_string_bytes(obj_from_bits(answer.bits()), write) }.is_none() {
            let given = self.given(answer.bits());
            let message = format!("encoder() must return a string, not {given}");
            return self.raise(BuiltinExc::TypeError, message);
        }
        Ok(true)
    }

    /// Write None, a bool, an int or a float. False: the value is none of them.
    /// A subclass has no say in its text.
    fn scalar(&self, bits: u64, out: &mut Vec<u8>) -> Encode<bool> {
        let value = obj_from_bits(bits);
        let shown = |bits| -> Encode<Vec<u8>> {
            let text = self.adopt(molt_repr_from_obj_attached_body(self.py, bits))?;
            Ok(string_obj_bytes(obj_from_bits(text.bits())).unwrap_or_default())
        };
        if value.is_none() {
            out.extend(b"null");
        } else if let Some(value) = value.as_bool() {
            out.extend(if value { &b"true"[..] } else { b"false" });
        } else if let Some(number) = as_float_extended(value) {
            if number.is_finite() {
                write_float(number, |part| out.extend(part.bytes()));
            } else if !self.allow_nan {
                let message = &b"Out of range float values are not JSON compliant: "[..];
                return self.raise(BuiltinExc::ValueError, [message, &shown(bits)?].concat());
            } else {
                out.extend(match number {
                    f64::INFINITY => &b"Infinity"[..],
                    f64::NEG_INFINITY => b"-Infinity",
                    _ => b"NaN",
                });
            }
        } else {
            let bits = int_subclass_value_bits_raw(bits).unwrap_or(bits);
            if let Some(value) = obj_from_bits(bits).as_int() {
                write!(out, "{value}").expect("a write to a Vec cannot fail");
            } else if bigint_ptr_from_bits(bits).is_some() {
                out.extend(shown(bits)?);
            } else {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Record an open value in the markers. An error leaves the record there.
    fn mark(&self, bits: u64) -> Encode<()> {
        let Some(markers) = self.markers else {
            return Ok(());
        };
        let id = self.adopt(crate::molt_id_attached_body(self.py, bits))?;
        match unsafe { dict_get_in_place(self.py, markers, id.bits()) } {
            Ok(Some(_)) => self.raise(BuiltinExc::ValueError, "Circular reference detected"),
            Ok(None) if unsafe { dict_set_in_place(self.py, markers, id.bits(), bits) } => Ok(()),
            _ => Err(Raised),
        }
    }

    fn unmark(&self, bits: u64) -> Encode<()> {
        let Some(markers) = self.markers else {
            return Ok(());
        };
        let id = self.adopt(crate::molt_id_attached_body(self.py, bits))?;
        match unsafe { dict_del_in_place(self.py, markers, id.bits()) } {
            Ok(true) => return Ok(()),
            Ok(false) => raise_key_error_with_key::<()>(self.py, id.bits()),
            Err(()) => {}
        }
        Err(Raised)
    }

    /// Name an open value on the way to the failure, as `_PyErr_FormatNote`
    /// does: an exception from the note keeps the first one as its context.
    fn note(&self, value: u64, part: &Part<'a>) {
        let py = self.py;
        let Some(raised) = exception_last_bits_noinc(py).map(|bits| self.retain(bits)) else {
            return;
        };
        let note = || -> Encode<()> {
            let mut text = [&b"when serializing "[..], &self.full_name(value)].concat();
            match part {
                Part::Index(index) => text.extend(format!(" item {index}").bytes()),
                Part::Answer => text.extend(b" object"),
                Part::Name(name) => {
                    let name = molt_repr_from_obj_attached_body(py, name.bits());
                    let name = self.adopt(name)?;
                    text.extend(b" item ");
                    text.extend(string_obj_bytes(obj_from_bits(name.bits())).unwrap_or_default());
                }
            }
            let text = self.adopt(new_string(py, &text))?;
            let added = molt_exception_add_note_attached_body(py, raised.bits(), text.bits());
            self.adopt(added).map(drop)
        };
        if !with_saved_raised_exception(py, || note().is_ok())
            && let Some(failure) = exception_last_bits_noinc(py)
            && let Err(message) = exception_replace_field_bits(
                py,
                failure,
                ExceptionFieldSlot::Context,
                raised.bits(),
            )
        {
            raise_exception::<()>(py, BuiltinExc::RuntimeError, message);
        }
    }
}

fn new_string(py: &PyToken<'_>, text: &[u8]) -> u64 {
    let string = alloc_string(py, text);
    if string.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(string).bits()
}

/// Write `text` between quotes, with the escapes of JSON.
fn quote(text: &[u8], ascii: bool, out: &mut Vec<u8>) {
    let limit = if ascii { 0x7f } else { u8::MAX };
    // No short circuit: a block of 16 bytes then compiles to vector code.
    let plain = |byte: u8| (byte >= 0x20) & (byte < limit) & (byte != b'"') & (byte != b'\\');
    out.reserve(text.len() + 2);
    out.push(b'"');
    let mut at = 0;
    loop {
        let run = at;
        while text[at..]
            .first_chunk::<16>()
            .is_some_and(|block| block.iter().fold(true, |all, &byte| all & plain(byte)))
        {
            at += 16;
        }
        at += text[at..].iter().take_while(|&&byte| plain(byte)).count();
        out.extend_from_slice(&text[run..at]);
        let Some((next, code)) = text_storage::step(text, at, false) else {
            break;
        };
        at = next;
        let short = match code {
            0x22 => b'"',
            0x5c => b'\\',
            0x08 => b'b',
            0x0c => b'f',
            0x0a => b'n',
            0x0d => b'r',
            0x09 => b't',
            _ => {
                let mut escape = |unit: u32| {
                    out.extend_from_slice(b"\\u");
                    out.extend(
                        [12, 8, 4, 0]
                            .map(|shift| b"0123456789abcdef"[(unit >> shift & 0xf) as usize]),
                    );
                };
                if let Some(wide) = code.checked_sub(0x10000) {
                    escape(0xd800 + (wide >> 10));
                    escape(0xdc00 + (wide & 0x3ff));
                } else {
                    escape(code);
                }
                continue;
            }
        };
        out.extend_from_slice(&[b'\\', short]);
    }
    out.push(b'"');
}

fn quoted(py: &PyToken<'_>, function: &str, bits: u64, ascii: bool) -> u64 {
    let mut out = Vec::new();
    let value = obj_from_bits(bits);
    if unsafe { with_string_bytes(value, |text| quote(text, ascii, &mut out)) }.is_some() {
        return new_string(py, &out);
    }
    let message = if runtime_target_minor(py) < 15 {
        format!(
            "first argument must be a string, not {}",
            type_name(py, value)
        )
    } else {
        format!(
            "{function}() argument must be str, not {}",
            argument(py, bits)
        )
    };
    raise_exception(py, BuiltinExc::TypeError, &message)
}

/// The type of an argument as `_PyArg_BadArgument` names it.
fn argument(py: &PyToken<'_>, bits: u64) -> std::borrow::Cow<'static, str> {
    match obj_from_bits(bits) {
        value if value.is_none() => "None".into(),
        value => type_name(py, value),
    }
}

pub(crate) fn molt_json_encode_basestring_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        quoted(_py, "encode_basestring", obj_bits, false)
    })
}

pub(crate) fn molt_json_encode_basestring_ascii_obj_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        quoted(_py, "encode_basestring_ascii", obj_bits, true)
    })
}

/// One call of a `_json` encoder: `(text,)`.
#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_json_iterencode_attached_body(
    _py: &crate::PyToken<'_>,
    obj_bits: u64,
    level_bits: u64,
    markers_bits: u64,
    default: u64,
    encoder: u64,
    indent_bits: u64,
    key_separator_bits: u64,
    item_separator_bits: u64,
    sort_keys_bits: u64,
    skipkeys_bits: u64,
    allow_nan_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let none = MoltObject::none().bits();
        let texts = [key_separator_bits, item_separator_bits, indent_bits]
            .map(|bits| Owned::retain(_py.core_token(), bits));
        let [key_separator, item_separator, indent] = texts
            .each_ref()
            .map(|text| unsafe { string_storage(text.bits()) });
        let markers = crate::object::ops::dict_backing_bits(_py, markers_bits);
        let wrong = match ((key_separator, item_separator), markers) {
            ((None, _), _) => Some((5, "str", argument(_py, key_separator_bits))),
            ((_, None), _) => Some((6, "str", argument(_py, item_separator_bits))),
            (_, Ok(None)) if markers_bits != none => {
                Some((1, "dict or None", argument(_py, markers_bits)))
            }
            _ => None,
        };
        if let Some((position, expected, given)) = wrong {
            let message =
                format!("make_encoder() argument {position} must be {expected}, not {given}");
            return raise_exception(_py, BuiltinExc::TypeError, &message);
        }
        let function = obj_from_bits(encoder)
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_FUNCTION)
            .map(|ptr| unsafe { function_fn_ptr(ptr) });
        let [sort_keys, skipkeys, allow_nan] = [sort_keys_bits, skipkeys_bits, allow_nan_bits]
            .map(|bits| is_truthy(_py, obj_from_bits(bits)));
        let minor = runtime_target_minor(_py);
        let level = index_ssize_from_obj(_py, level_bits);
        let mut encoder = Encoder {
            py: _py,
            minor,
            markers: markers
                .ok()
                .flatten()
                .and_then(|bits| obj_from_bits(bits).as_ptr()),
            default,
            encoder,
            ascii: [
                (fn_key!(molt_json_encode_basestring_ascii_obj), true),
                (fn_key!(molt_json_encode_basestring_obj), false),
            ]
            .iter()
            .find_map(|&(key, ascii)| (function == Some(key)).then_some(ascii)),
            // The C encoder of 3.12 takes an indent and never writes it.
            indent: (indent_bits != none && minor >= 13).then(|| indent.ok_or(indent_bits)),
            key_separator: key_separator.unwrap_or_default(),
            item_separator: item_separator.unwrap_or_default(),
            sort_keys,
            skipkeys,
            allow_nan,
            level: usize::try_from(level).unwrap_or(0),
            out: Vec::new(),
            open: Vec::new(),
        };
        if exception_pending(_py) {
            return none;
        }
        if let Some(Err(indent)) = encoder.indent
            && level != 0
        {
            // CPython repeats the indent first, and then reads it as a `str`.
            let (class, builtin) = (type_of_bits(_py, indent), builtin_classes(_py));
            let repeats = [
                builtin.list,
                builtin.tuple,
                builtin.bytes,
                builtin.bytearray,
            ];
            if repeats.iter().any(|&base| encoder.is(class, base)) {
                let message = "bad argument to internal function";
                return raise_exception(_py, BuiltinExc::SystemError, message);
            }
            let message = format!("'{}' object can't be repeated", encoder.given(indent));
            return raise_exception(_py, BuiltinExc::TypeError, &message);
        }
        let value = encoder.retain(obj_bits);
        if encoder.encode(value).is_err() {
            while let Some(open) = encoder.open.pop() {
                if encoder.minor >= 14
                    && let Some(part) = &open.part
                {
                    encoder.note(open.value.bits(), part);
                }
            }
            return none;
        }
        let Ok(text) = encoder.adopt(new_string(_py, &encoder.out)) else {
            return none;
        };
        let tuple = alloc_tuple(_py, &[text.bits()]);
        if tuple.is_null() {
            return none;
        }
        MoltObject::from_ptr(tuple).bits()
    })
}

include!("../../attached_exports_generated/builtins/json/encoder.rs");
