//! The scanner of CPython's `_json` (Modules/_json.c, 3.12 to 3.15).
//!
//! Open arrays and objects live on the heap, so the depth of a document never
//! uses the native stack of a target.
use super::*;
use crate::builtins::numbers::{index_ssize_from_obj, int_bits_from_i64};
use crate::object::ops_string::{
    bad_argument, utf8_byte_to_char_index_cached, utf8_char_to_byte_index_cached,
    utf8_codepoint_count_cached,
};
use crate::object::ops_sys::runtime_target_minor;
use molt_obj_model::text_storage;
use std::borrow::Cow;
use std::collections::HashMap;

/// The bound of the scanner and the encoder. CPython bounds the depth by its C
/// stack, so its bound differs by build:
/// 3.12 refuses 10,000 arrays and 3.15 accepts 60,000 on 8 MB.
pub(super) const MAX_DEPTH: usize = 50_000;

enum Fault {
    /// An exception is pending.
    Raised,
    /// No value starts at this byte. The decoder reads it from `StopIteration`.
    Stop(usize),
    Decode(&'static str, usize),
    /// A string without a last quote, by the byte after its first quote.
    Unterminated(usize),
}
type Scan<T> = Result<T, Fault>;

#[derive(Clone, Copy)]
pub(super) struct Hooks {
    strings: StringRules,
    pub(super) object: Option<u64>,
    pub(super) pairs: Option<u64>,
    pub(super) array: Option<u64>,
    /// None is the type itself, `float` or `int`.
    pub(super) float: Option<u64>,
    pub(super) int: Option<u64>,
    pub(super) constant: u64,
}

/// How a string is read.
#[derive(Clone, Copy)]
pub(super) struct StringRules {
    /// A control character is an error.
    strict: bool,
    /// CPython 3.13 made a `\u` escape valid at the end of the text, where the
    /// missing quote is then the error. Before, the escape was the error.
    escape_at_end: bool,
}

impl StringRules {
    fn new(py: &PyToken<'_>, strict: bool) -> Self {
        Self {
            strict,
            escape_at_end: runtime_target_minor(py) >= 13,
        }
    }

    /// The four digits at `at` of a `\u` escape.
    fn code_unit(self, text: &[u8], at: usize) -> Option<u32> {
        json_parse_hex4(text, at).filter(|_| self.escape_at_end || at + 4 < text.len())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Container {
    Array,
    Object,
}

impl Container {
    fn end(self) -> u8 {
        match self {
            Self::Array => b']',
            Self::Object => b'}',
        }
    }
}

struct Scanner<'a, 'py> {
    py: &'a PyToken<'py>,
    text: &'a [u8],
    at: usize,
    hooks: Hooks,
    names_trailing_comma: bool,
    /// The owned items of every open container. A name comes before its value.
    items: Vec<u64>,
    /// Each open container and the place of its first item.
    open: Vec<(Container, usize)>,
    /// One string per distinct name, owned.
    names: HashMap<Vec<u8>, u64>,
}

impl Drop for Scanner<'_, '_> {
    fn drop(&mut self) {
        release_bits(self.py, &self.items);
        for &name in self.names.values() {
            dec_ref_bits(self.py, name);
        }
    }
}

impl Scanner<'_, '_> {
    fn byte(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn skip_space(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn owned(&self, bits: u64) -> Scan<u64> {
        if exception_pending(self.py) {
            dec_ref_bits(self.py, bits);
            return Err(Fault::Raised);
        }
        Ok(bits)
    }

    fn allocated(&self, ptr: *mut u8) -> Scan<u64> {
        if ptr.is_null() {
            return Err(Fault::Raised);
        }
        Ok(MoltObject::from_ptr(ptr).bits())
    }

    /// Call a hook with one owned argument.
    fn call(&self, hook: u64, argument: u64) -> Scan<u64> {
        let result = unsafe { call_callable1(self.py, hook, argument) };
        dec_ref_bits(self.py, argument);
        self.owned(result)
    }

    fn call_text(&self, hook: u64, text: &[u8]) -> Scan<u64> {
        let argument = self.allocated(alloc_string(self.py, text))?;
        self.call(hook, argument)
    }

    fn value(&mut self) -> Scan<u64> {
        loop {
            let container = match self.byte() {
                Some(b'[') => Some(Container::Array),
                Some(b'{') => Some(Container::Object),
                _ => None,
            };
            let mut value = if let Some(container) = container {
                self.at += 1;
                self.skip_space();
                if self.open.len() == MAX_DEPTH {
                    raise_exception::<u64>(
                        self.py,
                        BuiltinExc::RecursionError,
                        match container {
                            Container::Array => {
                                "maximum recursion depth exceeded while decoding a JSON array from a unicode string"
                            }
                            Container::Object => {
                                "maximum recursion depth exceeded while decoding a JSON object from a unicode string"
                            }
                        },
                    );
                    return Err(Fault::Raised);
                }
                if self.byte() != Some(container.end()) {
                    self.open.push((container, self.items.len()));
                    if container == Container::Object {
                        self.name()?;
                    }
                    continue;
                }
                self.at += 1;
                self.close(container, self.items.len())?
            } else {
                self.scalar()?
            };
            // The value can be the last item of any number of containers.
            loop {
                let Some(&(container, first)) = self.open.last() else {
                    return Ok(value);
                };
                self.items.push(value);
                self.skip_space();
                match self.byte() {
                    Some(byte) if byte == container.end() => {
                        self.at += 1;
                        self.open.pop();
                        value = self.close(container, first)?;
                    }
                    Some(b',') => {
                        let comma = self.at;
                        self.at += 1;
                        self.skip_space();
                        if self.names_trailing_comma && self.byte() == Some(container.end()) {
                            return Err(Fault::Decode(
                                match container {
                                    Container::Array => {
                                        "Illegal trailing comma before end of array"
                                    }
                                    Container::Object => {
                                        "Illegal trailing comma before end of object"
                                    }
                                },
                                comma,
                            ));
                        }
                        if container == Container::Object {
                            self.name()?;
                        }
                        break;
                    }
                    _ => return Err(Fault::Decode("Expecting ',' delimiter", self.at)),
                }
            }
        }
    }

    /// Read `"name" :` and the space around it.
    fn name(&mut self) -> Scan<()> {
        if self.byte() != Some(b'"') {
            return Err(Fault::Decode(
                "Expecting property name enclosed in double quotes",
                self.at,
            ));
        }
        let (name, end) = scan_string(self.text, self.at + 1, self.hooks.strings)?;
        self.at = end;
        let bits = match self.names.get(name.as_ref()) {
            Some(&bits) => bits,
            None => {
                let bits = self.allocated(alloc_string(self.py, &name))?;
                self.names.insert(name.into_owned(), bits);
                bits
            }
        };
        inc_ref_bits(self.py, bits);
        self.items.push(bits);
        self.skip_space();
        if self.byte() != Some(b':') {
            return Err(Fault::Decode("Expecting ':' delimiter", self.at));
        }
        self.at += 1;
        self.skip_space();
        Ok(())
    }

    /// Build the container that owns the items from `first` on.
    fn close(&mut self, container: Container, first: usize) -> Scan<u64> {
        let items = &self.items[first..];
        let (built, hook) = match (container, self.hooks.pairs) {
            (Container::Array, _) => (alloc_list(self.py, items), self.hooks.array),
            (Container::Object, None) => (alloc_dict_with_pairs(self.py, items), self.hooks.object),
            (Container::Object, hook) => {
                let mut pairs = Vec::with_capacity(items.len() / 2);
                for pair in items.as_chunks::<2>().0 {
                    match self.allocated(alloc_tuple(self.py, pair)) {
                        Ok(pair) => pairs.push(pair),
                        Err(fault) => {
                            release_bits(self.py, &pairs);
                            return Err(fault);
                        }
                    }
                }
                let list = alloc_list(self.py, &pairs);
                release_bits(self.py, &pairs);
                (list, hook)
            }
        };
        let built = self.owned(self.allocated(built)?)?;
        release_bits(self.py, &self.items[first..]);
        self.items.truncate(first);
        match hook {
            Some(hook) => self.call(hook, built),
            None => Ok(built),
        }
    }

    fn scalar(&mut self) -> Scan<u64> {
        let rest = &self.text[self.at.min(self.text.len())..];
        for (word, value) in [
            (&b"null"[..], MoltObject::none()),
            (b"true", MoltObject::from_bool(true)),
            (b"false", MoltObject::from_bool(false)),
        ] {
            if rest.starts_with(word) {
                self.at += word.len();
                return Ok(value.bits());
            }
        }
        for word in [&b"NaN"[..], b"Infinity", b"-Infinity"] {
            if rest.starts_with(word) {
                self.at += word.len();
                return self.call_text(self.hooks.constant, word);
            }
        }
        match rest.first() {
            Some(b'"') => {
                let (value, end) = scan_string(self.text, self.at + 1, self.hooks.strings)?;
                self.at = end;
                self.allocated(alloc_string(self.py, &value))
            }
            Some(b'-' | b'0'..=b'9') => self.number(rest),
            _ => Err(Fault::Stop(self.at)),
        }
    }

    /// Read the longest JSON number. A point or an exponent with no digit
    /// after it stays with the caller.
    fn number(&mut self, rest: &[u8]) -> Scan<u64> {
        let digits = |from: usize| {
            from + rest[from..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit())
                .count()
        };
        let sign = usize::from(rest[0] == b'-');
        let mut end = match rest.get(sign) {
            Some(b'0') => sign + 1,
            Some(b'1'..=b'9') => digits(sign),
            _ => return Err(Fault::Stop(self.at)),
        };
        let whole = end;
        if rest.get(end) == Some(&b'.') && digits(end + 1) > end + 1 {
            end = digits(end + 1);
        }
        if matches!(rest.get(end), Some(b'e' | b'E')) {
            let start = end + 1 + usize::from(matches!(rest.get(end + 1), Some(b'+' | b'-')));
            if digits(start) > start {
                end = digits(start);
            }
        }
        let number = &rest[..end];
        self.at += end;
        let text = std::str::from_utf8(number).expect("a JSON number is ASCII");
        if end > whole {
            return match self.hooks.float {
                Some(hook) => self.call_text(hook, number),
                None => Ok(MoltObject::from_float(
                    text.parse().expect("a JSON number is a decimal float"),
                )
                .bits()),
            };
        }
        match (self.hooks.int, text.parse()) {
            (Some(hook), _) => self.call_text(hook, number),
            (None, Ok(value)) => Ok(int_bits_from_i64(self.py, value)),
            // `int` owns the limit on the number of digits.
            (None, Err(_)) => self.call_text(builtin_classes(self.py).int, number),
        }
    }
}

/// Read a string whose first quote is before `start`: its text, and the byte
/// after its last quote.
fn scan_string(text: &[u8], start: usize, rules: StringRules) -> Scan<(Cow<'_, [u8]>, usize)> {
    let mut value = Cow::Borrowed(&[][..]);
    let mut at = start;
    loop {
        let run = at;
        while text
            .get(at)
            .is_some_and(|&byte| byte != b'"' && byte != b'\\' && !(rules.strict && byte < 0x20))
        {
            at += 1;
        }
        if value.is_empty() {
            value = Cow::Borrowed(&text[run..at]);
        } else {
            value.to_mut().extend_from_slice(&text[run..at]);
        }
        match text.get(at) {
            None => return Err(Fault::Unterminated(start)),
            Some(b'"') => return Ok((value, at + 1)),
            Some(b'\\') => {}
            Some(_) => return Err(Fault::Decode("Invalid control character at", at)),
        }
        let Some(&escape) = text.get(at + 1) else {
            return Err(Fault::Unterminated(start));
        };
        let plain = match escape {
            b'"' | b'\\' | b'/' => escape,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'u' => {
                let Some(high) = rules.code_unit(text, at + 2) else {
                    return Err(Fault::Decode("Invalid \\uXXXX escape", at + 1));
                };
                at += 6;
                let low = (matches!(high, 0xD800..=0xDBFF) && text[at..].starts_with(b"\\u"))
                    .then(|| rules.code_unit(text, at + 2))
                    .flatten()
                    .filter(|low| matches!(low, 0xDC00..=0xDFFF));
                let code = match low {
                    Some(low) => {
                        at += 6;
                        0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)
                    }
                    None => high,
                };
                text_storage::push_code_point(value.to_mut(), code);
                continue;
            }
            _ => return Err(Fault::Decode("Invalid \\escape", at)),
        };
        value.to_mut().push(plain);
        at += 2;
    }
}

/// Raise `json.decoder.JSONDecodeError(message, document, position)`.
fn raise_decode_error(py: &PyToken<'_>, message: &str, document: u64, position: i64) -> u64 {
    let none = MoltObject::none().bits();
    let module =
        crate::builtins::module_table::ensure_root(py, molt_runtime_core::RuntimeRoot::JsonDecoder);
    if exception_pending(py) {
        return none;
    }
    let class = crate::molt_get_attr_name_attached_body(
        py,
        module,
        crate::NameId::JSONDecodeError.bits(py),
    );
    dec_ref_bits(py, module);
    if exception_pending(py) {
        return none;
    }
    let message = alloc_string(py, message.as_bytes());
    let mut error = none;
    if !message.is_null() {
        let message = MoltObject::from_ptr(message).bits();
        let position = int_bits_from_i64(py, position);
        error = unsafe { call_callable3(py, class, message, document, position) };
        dec_ref_bits(py, position);
        dec_ref_bits(py, message);
    }
    dec_ref_bits(py, class);
    if !exception_pending(py) {
        molt_raise_attached_body(py, error);
    }
    dec_ref_bits(py, error);
    none
}

/// Raise `StopIteration(position)`.
fn stop(py: &PyToken<'_>, position: usize) -> u64 {
    let position = MoltObject::from_int(position as i64).bits();
    unsafe { crate::async_rt::generators::raise_stop_iteration_from_value(py, position) }
}

/// Raise the exception of `fault`, with positions in characters.
fn raise_fault(py: &PyToken<'_>, fault: Fault, text: Source<'_>, document: u64) -> u64 {
    let character = |byte: usize| text.character(py, byte);
    match fault {
        Fault::Raised => MoltObject::none().bits(),
        Fault::Stop(at) => stop(py, character(at)),
        Fault::Decode(message, at) => {
            raise_decode_error(py, message, document, character(at) as i64)
        }
        // `scanstring` can start at index 0. Its first quote is then at -1.
        Fault::Unterminated(start) => raise_decode_error(
            py,
            "Unterminated string starting at",
            document,
            character(start) as i64 - 1,
        ),
    }
}

/// The storage of a `str` argument. The cached index of the string converts
/// positions, so a loop over `raw_decode` does not walk the text again.
#[derive(Clone, Copy)]
struct Source<'a> {
    bytes: &'a [u8],
    key: Option<usize>,
}

impl Source<'_> {
    /// The byte position of a character, or None after the end of the text.
    fn byte(self, py: &PyToken<'_>, character: usize) -> Option<usize> {
        let count = utf8_codepoint_count_cached(py, self.bytes, self.key) as usize;
        (character <= count)
            .then(|| utf8_char_to_byte_index_cached(py, self.bytes, character as i64, self.key))
    }

    fn character(self, py: &PyToken<'_>, byte: usize) -> usize {
        utf8_byte_to_char_index_cached(py, self.bytes, byte, self.key) as usize
    }
}

/// The text argument and a converted index, checked as `_json` checks them.
fn text_and_index<'a>(
    py: &PyToken<'_>,
    text: &'a u64,
    index: i64,
    negative: &str,
) -> Option<(Source<'a>, usize)> {
    // The caller holds the string, and a string never changes.
    let storage = unsafe {
        crate::object::ops_format::with_string_bytes(obj_from_bits(*text), |bytes| {
            std::slice::from_raw_parts(bytes.as_ptr(), bytes.len())
        })
    };
    let Some(storage) = storage else {
        let message = format!(
            "first argument must be a string, not {}",
            object_type_name(py, TypeNameForm::TpName80, *text)
        );
        return raise_exception(py, BuiltinExc::TypeError, &message);
    };
    match usize::try_from(index) {
        Ok(index) => Some((
            Source {
                bytes: storage,
                key: obj_from_bits(*text).as_ptr().map(|ptr| ptr as usize),
            },
            index,
        )),
        Err(_) => raise_exception(py, BuiltinExc::ValueError, negative),
    }
}

/// An owned value and the position after it, as `(value, position)`.
fn with_position(py: &PyToken<'_>, value: u64, text: Source<'_>, at: usize) -> u64 {
    let end = int_bits_from_i64(py, text.character(py, at) as i64);
    let tuple = alloc_tuple(py, &[value, end]);
    dec_ref_bits(py, value);
    dec_ref_bits(py, end);
    if tuple.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(tuple).bits()
}

/// `scanstring(string, end, strict=True)`.
pub(crate) fn molt_json_scanstring_obj_attached_body(
    _py: &crate::PyToken<'_>,
    text_bits: u64,
    end_bits: u64,
    strict_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        const BOUNDS: &str = "end is out of bounds";
        let is_text = obj_from_bits(text_bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == TYPE_ID_STRING);
        // Argument Clinic of 3.15 refuses the text before it converts the rest.
        if !is_text && runtime_target_minor(_py) >= 15 {
            return bad_argument(_py, "scanstring() argument 1", "str", text_bits);
        }
        let end = index_ssize_from_obj(_py, end_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let strict = is_truthy(_py, obj_from_bits(strict_bits));
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some((text, end)) = text_and_index(_py, &text_bits, end, BOUNDS) else {
            return MoltObject::none().bits();
        };
        let Some(start) = text.byte(_py, end) else {
            return raise_exception(_py, BuiltinExc::ValueError, BOUNDS);
        };
        match scan_string(text.bytes, start, StringRules::new(_py, strict)) {
            Ok((value, end)) => {
                let value = alloc_string(_py, &value);
                if value.is_null() {
                    return MoltObject::none().bits();
                }
                with_position(_py, MoltObject::from_ptr(value).bits(), text, end)
            }
            Err(fault) => raise_fault(_py, fault, text, text_bits),
        }
    })
}

/// One call of a `_json` scanner: `(value, position)` for the value at `idx`.
#[allow(
    clippy::too_many_arguments,
    reason = "the body takes the intrinsic ABI's parameters one for one"
)]
pub(crate) fn molt_json_scan_once_attached_body(
    _py: &crate::PyToken<'_>,
    text_bits: u64,
    idx_bits: u64,
    strict_bits: u64,
    object_hook_bits: u64,
    object_pairs_hook_bits: u64,
    array_hook_bits: u64,
    parse_float_bits: u64,
    parse_int_bits: u64,
    parse_constant_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let index = index_ssize_from_obj(_py, idx_bits);
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some((text, index)) = text_and_index(_py, &text_bits, index, "idx cannot be negative")
        else {
            return MoltObject::none().bits();
        };
        let Some(at) = text.byte(_py, index) else {
            return stop(_py, index);
        };
        let optional = |bits: u64| (!obj_from_bits(bits).is_none()).then_some(bits);
        let builtin = builtin_classes(_py);
        let mut scanner = Scanner {
            py: _py,
            text: text.bytes,
            at,
            hooks: Hooks {
                strings: StringRules::new(_py, is_truthy(_py, obj_from_bits(strict_bits))),
                object: optional(object_hook_bits),
                pairs: optional(object_pairs_hook_bits),
                array: optional(array_hook_bits),
                float: Some(parse_float_bits).filter(|&bits| bits != builtin.float),
                int: Some(parse_int_bits).filter(|&bits| bits != builtin.int),
                constant: parse_constant_bits,
            },
            names_trailing_comma: runtime_target_minor(_py) >= 13,
            items: Vec::new(),
            open: Vec::new(),
            names: HashMap::new(),
        };
        match scanner.value() {
            Ok(value) => with_position(_py, value, text, scanner.at),
            Err(fault) => {
                drop(scanner);
                raise_fault(_py, fault, text, text_bits)
            }
        }
    })
}

include!("../../attached_exports_generated/builtins/json/scanner.rs");
