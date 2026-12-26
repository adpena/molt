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
use crate::object::ops_format::{string_obj_bytes, with_string_bytes};
use crate::object::ops_sys::runtime_target_minor;
use crate::object::seq_access::{pin_item, with_immutable_tuple_slice};
use molt_obj_model::text_storage;
use molt_runtime_core::OwnedRuntimeValue as Owned;

/// The depth that the scanner accepts too.
const MAX_DEPTH: usize = 50_000;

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

/// A value whose text is not complete.
struct Open<'a> {
    kind: Kind,
    value: Owned<'a>,
    /// The list or tuple to read, or the answer of `default`. An object
    /// without one reads the rows of its dict.
    items: Option<Owned<'a>>,
    at: usize,
    /// The name whose value is open.
    name: Option<Owned<'a>>,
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
    indent: Option<u64>,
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
        if let Some(text) = self.scalar(bits)? {
            self.out.extend_from_slice(&text);
            return Ok(());
        }
        let (class, builtin) = (type_of_bits(self.py, bits), builtin_classes(self.py));
        let is = |base| unsafe {
            class == base || crate::object::class_layout::is_real_subtype(self.py, class, base)
        };
        let (kind, items) = if is(builtin.list) || is(builtin.tuple) {
            self.enter()?;
            let name =
                ["_iterencode_list", "encoder_listencode_list"][usize::from(self.minor > 14)];
            let message = format!("{name} needs a sequence");
            let items = materialize_sequence(self.py, bits, &message).ok_or(Raised)?;
            if self.item(&items, 0).is_none() {
                self.out.extend_from_slice(b"[]");
                return Ok(());
            }
            self.mark(bits)?;
            (Kind::Array, Some(items))
        } else if let Some(table) = self.table(bits)? {
            self.enter()?;
            if unsafe { dict_len(table) } == 0 {
                self.out.extend_from_slice(b"{}");
                return Ok(());
            }
            self.mark(bits)?;
            let exact = class == builtin.dict || class == builtin.frozendict;
            let listed = self.sort_keys || !exact;
            (Kind::Object, listed.then(|| self.items(bits)).transpose()?)
        } else {
            self.mark(bits)?;
            let answer = self.adopt(unsafe { call_callable1(self.py, self.default, bits) })?;
            self.enter()?;
            (Kind::Replaced, Some(answer))
        };
        if kind != Kind::Replaced {
            self.out.push(if kind == Kind::Array { b'[' } else { b'{' });
            self.level += 1;
        }
        self.open.push(Open {
            kind,
            value,
            items,
            at: 0,
            name: None,
            empty: true,
        });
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
        let items = self.open[top].items.as_ref();
        let item = items.and_then(|items| self.item(items, index));
        if item.is_some() {
            self.separate(top)?;
        }
        Ok(item)
    }

    /// Write the next name that the encoder accepts, and give its value.
    fn next_member(&mut self, top: usize) -> Encode<Option<Owned<'a>>> {
        self.open[top].name = None;
        while let Some((name, value)) = self.member(top)? {
            let is_text = unsafe { with_string_bytes(obj_from_bits(name.bits()), |_| ()) };
            let text = match is_text {
                Some(()) => self.retain(name.bits()),
                None => match self.scalar(name.bits())? {
                    Some(text) => self.adopt(new_string(self.py, &text))?,
                    None if self.skipkeys => continue,
                    None => {
                        let given = self.given(name.bits());
                        let expected = "keys must be str, int, float, bool or None";
                        let message = format!("{expected}, not {given}");
                        return self.raise(BuiltinExc::TypeError, message);
                    }
                },
            };
            self.separate(top)?;
            self.quote(text.bits())?;
            self.out.extend_from_slice(self.key_separator);
            self.open[top].name = Some(name);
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
        // The C encoder of 3.12 takes an indent and never writes it.
        let Some(indent) = self.indent.filter(|_| self.minor >= 13) else {
            return Ok(());
        };
        let Some(text) = string_obj_bytes(obj_from_bits(indent)) else {
            let given = self.given(indent);
            let message = format!("can only concatenate str (not \"{given}\") to str");
            return self.raise(BuiltinExc::TypeError, message);
        };
        let size = text.len().checked_mul(self.level);
        if !size.is_some_and(|size| self.out.try_reserve(size).is_ok()) {
            return self.raise(BuiltinExc::MemoryError, "");
        }
        self.out.push(b'\n');
        (0..self.level).for_each(|_| self.out.extend_from_slice(&text));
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

    /// The text of None, a bool, an int or a float. A subclass has no say.
    fn scalar(&self, bits: u64) -> Encode<Option<Vec<u8>>> {
        let value = obj_from_bits(bits);
        if value.is_none() {
            return Ok(Some(b"null".to_vec()));
        }
        if let Some(value) = value.as_bool() {
            return Ok(Some(value.to_string().into_bytes()));
        }
        let shown = |bits| -> Encode<Vec<u8>> {
            let text = self.adopt(molt_repr_from_obj_attached_body(self.py, bits))?;
            Ok(string_obj_bytes(obj_from_bits(text.bits())).unwrap_or_default())
        };
        if let Some(number) = as_float_extended(value) {
            let text = match number {
                f64::INFINITY => "Infinity".into(),
                f64::NEG_INFINITY => "-Infinity".into(),
                _ if number.is_nan() => "NaN".into(),
                _ => molt_runtime_core::float_repr::repr_float(number),
            };
            if self.allow_nan || number.is_finite() {
                return Ok(Some(text.into_bytes()));
            }
            let message = &b"Out of range float values are not JSON compliant: "[..];
            return self.raise(BuiltinExc::ValueError, [message, &shown(bits)?].concat());
        }
        let bits = int_subclass_value_bits_raw(bits).unwrap_or(bits);
        if let Some(value) = obj_from_bits(bits).as_int() {
            return Ok(Some(value.to_string().into_bytes()));
        }
        bigint_ptr_from_bits(bits).map(|_| shown(bits)).transpose()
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
    fn note(&self, open: &Open<'a>) {
        let py = self.py;
        let Some(raised) = exception_last_bits_noinc(py).map(|bits| self.retain(bits)) else {
            return;
        };
        let note = || -> Encode<()> {
            let mut text = [
                &b"when serializing "[..],
                &self.full_name(open.value.bits()),
            ]
            .concat();
            match (open.kind, &open.name) {
                (Kind::Array, _) => text.extend(format!(" item {}", open.at - 1).bytes()),
                (Kind::Replaced, _) => text.extend(b" object"),
                (Kind::Object, None) => return Ok(()),
                (Kind::Object, Some(name)) => {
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
        let separators = [key_separator_bits, item_separator_bits]
            .map(|bits| Owned::retain(_py.core_token(), bits));
        let texts = separators
            .each_ref()
            .map(|text| text.string_bytes(_py.core_token()));
        let markers = crate::object::ops::dict_backing_bits(_py, markers_bits);
        let wrong = match (texts, markers) {
            ([None, _], _) => Some((5, "str", argument(_py, key_separator_bits))),
            ([_, None], _) => Some((6, "str", argument(_py, item_separator_bits))),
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
        let mut encoder = Encoder {
            py: _py,
            minor: runtime_target_minor(_py),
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
            indent: (indent_bits != none).then_some(indent_bits),
            key_separator: texts[0].unwrap_or_default(),
            item_separator: texts[1].unwrap_or_default(),
            sort_keys,
            skipkeys,
            allow_nan,
            level: usize::try_from(index_ssize_from_obj(_py, level_bits)).unwrap_or(0),
            out: Vec::new(),
            open: Vec::new(),
        };
        if exception_pending(_py) {
            return none;
        }
        let value = encoder.retain(obj_bits);
        if encoder.encode(value).is_err() {
            while let Some(open) = encoder.open.pop() {
                if encoder.minor >= 14 {
                    encoder.note(&open);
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
