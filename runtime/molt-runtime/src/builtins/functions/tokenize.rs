// Token metadata, `_tokenize.TokenizerIter` and the encoding ABI. Numeric
// identities have one source: the target tables generated from receipted CPython
// source in molt-stdlib-text.
use super::*;
use crate::BuiltinExc;
use crate::builtins::exceptions::ExceptionValue;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::types::native_class::{
    self, Entry, Row, is_string, none, owned, retain, row, slot, text, tuple, type_error,
};
use crate::builtins::types::{
    ClassSemanticPolicy, RuntimeClassLayout, init_cached_runtime_class_configured, types_state,
};
use crate::object::ObjectShapeId;
use crate::object::class_storage::ClassSlotPolicy;
use crate::object::ops_format::with_string_bytes;
use molt_stdlib_text::token_metadata_generated::{TokenTable, token_table};
use molt_stdlib_text::tokenize::{
    Fault, Host, Item, Lexer, Line, SyntaxFault, SyntaxKind, detect_source_encoding,
};

fn token_allocation<'a, 'py>(
    py: &'a crate::PyToken<'py>,
    ptr: *mut u8,
) -> Option<ExceptionValue<'a, 'py>> {
    (!ptr.is_null()).then(|| ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits()))
}

fn target_token_table(py: &crate::PyToken<'_>) -> Option<&'static TokenTable> {
    let (major, minor) = crate::object::ops_sys::runtime_target_version(py);
    let table = token_table(major, minor);
    if table.is_none() {
        crate::raise_exception::<u64>(
            py,
            BuiltinExc::RuntimeError,
            "unsupported target Python token metadata",
        );
    }
    table
}

fn token_payload(py: &crate::PyToken<'_>, table: &TokenTable) -> Option<u64> {
    let constant_count = table.constants().count();
    let mut owned_names = Vec::with_capacity(constant_count);
    let mut pairs = Vec::with_capacity((constant_count + 3) * 2);
    let mut names = Vec::with_capacity(constant_count * 2);
    for (name, code) in table.constants() {
        let name = token_allocation(py, crate::alloc_string(py, name.as_bytes()))?;
        let value = MoltObject::from_int(code).bits();
        pairs.extend_from_slice(&[name.bits(), value]);
        names.extend_from_slice(&[value, name.bits()]);
        owned_names.push(name);
    }
    let tok_name = token_allocation(py, crate::alloc_dict_with_pairs(py, &names))?;
    let mut symbols = Vec::with_capacity(table.exact_types().count());
    let mut exact_pairs = Vec::with_capacity(symbols.capacity() * 2);
    for (symbol, code) in table.exact_types() {
        let symbol = token_allocation(py, crate::alloc_string(py, symbol.as_bytes()))?;
        exact_pairs.extend_from_slice(&[symbol.bits(), MoltObject::from_int(code).bits()]);
        symbols.push(symbol);
    }
    let exact = token_allocation(py, crate::alloc_dict_with_pairs(py, &exact_pairs))?;
    let mut base_names = Vec::with_capacity(table.base_exports().len());
    let mut exports = Vec::with_capacity(base_names.capacity() + constant_count);
    for name in table.base_exports() {
        let name = token_allocation(py, crate::alloc_string(py, name.as_bytes()))?;
        exports.push(name.bits());
        base_names.push(name);
    }
    exports.extend(owned_names.iter().map(ExceptionValue::bits));
    let all = token_allocation(py, crate::alloc_list(py, &exports))?;
    let mut keys = Vec::with_capacity(3);
    for (name, value) in [
        (crate::NameId::TokName, tok_name.bits()),
        (crate::NameId::ExactTokenTypes, exact.bits()),
        (crate::NameId::DunderAll, all.bits()),
    ] {
        let key = ExceptionValue::adopt(py, name.owned_bits(py)?);
        pairs.extend_from_slice(&[key.bits(), value]);
        keys.push(key);
    }
    token_allocation(py, crate::alloc_dict_with_pairs(py, &pairs)).map(ExceptionValue::into_bits)
}

/// Project the selected target's constants and public maps without runtime JSON.
pub(crate) fn molt_token_payload_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if crate::exception_pending(py) {
            return MoltObject::none().bits();
        }
        target_token_table(py)
            .and_then(|table| token_payload(py, table))
            .unwrap_or_else(|| MoltObject::none().bits())
    })
}

/// The name that CPython gives to the text of a `TokenizerIter`.
const SOURCE_NAME: &str = "<string>";

/// `_tokenize.TokenizerIter`. Zeroed storage is valid: it holds nothing.
#[repr(C)]
struct Tokenizer {
    readline: u64,
    /// Zero when the lines are strings.
    encoding: u64,
    /// The text of the last line that gave a token, or zero.
    line: u64,
    /// Absent while the lexer runs, and after retirement.
    lexer: Option<Box<Lexer>>,
}

impl Tokenizer {
    fn pointer(value: u64) -> Option<*mut Self> {
        let ptr = obj_from_bits(value).as_ptr()?;
        (unsafe { object_type_id(ptr) } == crate::TYPE_ID_OBJECT
            && crate::object::object_shape_id(ptr) == ObjectShapeId::TypesTokenizerIterator)
            .then(|| ptr.cast())
    }
}

pub(crate) unsafe fn tokenizer_visit(ptr: *mut u8, visit: impl FnMut(u64)) {
    let tokenizer = unsafe { &*ptr.cast::<Tokenizer>() };
    [tokenizer.readline, tokenizer.encoding, tokenizer.line]
        .into_iter()
        .filter(|&bits| bits != 0)
        .for_each(visit);
}

pub(crate) unsafe fn tokenizer_detach(ptr: *mut u8, detach: impl FnMut(u64)) {
    let tokenizer = unsafe { &mut *ptr.cast::<Tokenizer>() };
    tokenizer.lexer = None;
    let edges = [
        &mut tokenizer.readline,
        &mut tokenizer.encoding,
        &mut tokenizer.line,
    ]
    .map(std::mem::take);
    edges.into_iter().filter(|&bits| bits != 0).for_each(detach);
}

const TOKENIZER: &[()] = &[()];
const TOKENIZER_SURFACE: &[Row<()>] = &[
    row(12, TOKENIZER, Entry::Untracked),
    row(
        12,
        TOKENIZER,
        Entry::Variadic(
            crate::NameId::DunderNew,
            Kind::Constructor,
            fn_ref!(tokenizer_new),
        ),
    ),
    row(
        12,
        TOKENIZER,
        slot(crate::NameId::DunderIter, fn_ref!(tokenizer_iter), 1),
    ),
    row(
        12,
        TOKENIZER,
        slot(crate::NameId::DunderNext, fn_ref!(tokenizer_next), 1),
    ),
];

fn tokenizer_class(py: &crate::PyToken<'_>) -> u64 {
    init_cached_runtime_class_configured(
        py,
        &types_state(py).tokenizer_iterator_class,
        "TokenizerIter",
        RuntimeClassLayout {
            // CPython makes it from a type spec, so its dictionary has `__module__`.
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: Some("_tokenize"),
            layout_size: size_of::<Tokenizer>() as i64,
            native_state: Some(ObjectShapeId::TypesTokenizerIterator),
            native_slots: Some(ClassSlotPolicy::default()),
        },
        |owner, dict| native_class::install(py, (), TOKENIZER_SURFACE, owner, dict),
    )
}

/// The type `_tokenize.TokenizerIter`.
pub(crate) fn molt_tokenize_iter_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let class = tokenizer_class(py);
        if class == 0 || crate::exception_pending(py) {
            return none();
        }
        retain(py, class)
    })
}

/// `TokenizerIter(readline, /, *, extra_tokens, encoding=<absent>)`.
pub(crate) extern "C" fn tokenizer_new(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        new_tokenizer(py, args, kwargs).unwrap_or_else(none)
    })
}

fn new_tokenizer(py: &crate::PyToken<'_>, args: u64, kwargs: u64) -> Option<u64> {
    const LABEL: &str = "tokenizeriter";
    const NAMES: [&str; 3] = ["", "extra_tokens", "encoding"];
    let call = NativeArguments::read(py, "TokenizerIter", args, kwargs)?;
    let class = tokenizer_class(py);
    call.new_receiver(py, class)?;
    let positional = call.values().len();
    // More arguments than parameters is the first fault, and `named` has it.
    if positional != 1 && positional + call.keyword_view().names().len() <= NAMES.len() {
        let diagnostics = molt_obj_model::argument_diagnostics::ArgumentDiagnostics {
            function: Some(LABEL),
        };
        return type_error(py, &diagnostics.positional_count("exactly", 1, positional));
    }
    let bound = call.named(py, LABEL, NAMES, 2)?;
    let [Some(readline), Some(extra), encoding] = *bound else {
        return None;
    };
    let extra = crate::object::ops::truth_value(py, obj_from_bits(extra)).ok()?;
    if let Some(encoding) = encoding {
        let label = format!("{LABEL}() argument 'encoding'");
        crate::object::ops_string::utf8_argument(py, encoding, &label, "str")?;
    }
    target_token_table(py)?;
    let version = crate::object::ops_sys::runtime_target_version(py);
    let Some(lexer) = Lexer::new(version, extra) else {
        return crate::raise_exception(
            py,
            BuiltinExc::RuntimeError,
            "unsupported target Python lexer",
        );
    };
    let result = crate::object::builders::alloc_class_instance(py, size_of::<Tokenizer>(), class);
    let ptr = obj_from_bits(result).as_ptr()?;
    crate::inc_ref_bits(py, readline);
    if let Some(encoding) = encoding {
        crate::inc_ref_bits(py, encoding);
    }
    unsafe {
        ptr.cast::<Tokenizer>().write(Tokenizer {
            readline,
            encoding: encoding.unwrap_or(0),
            line: 0,
            lexer: Some(Box::new(lexer)),
        });
        crate::object::gc::gc_publish_initialized(py, ptr);
    }
    Some(result)
}

pub(crate) extern "C" fn tokenizer_iter(context: u64, value: u64) -> u64 {
    let py = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { retain(py, value) })
}

pub(crate) extern "C" fn tokenizer_next(context: u64, value: u64) -> u64 {
    let py = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { next_token(py, value).unwrap_or_else(none) })
}

fn next_token(py: &crate::PyToken<'_>, value: u64) -> Option<u64> {
    if crate::exception_pending(py) {
        return None;
    }
    let Some(tokenizer) = Tokenizer::pointer(value) else {
        return type_error(py, "invalid TokenizerIter receiver");
    };
    // `readline` can drop the last reference to the iterator, and it can ask
    // the same iterator for a token.
    let _owner = owned(py, retain(py, value))?;
    let Some(mut lexer) = (unsafe { (*tokenizer).lexer.take() }) else {
        return crate::raise_exception(
            py,
            BuiltinExc::ValueError,
            "TokenizerIter already executing",
        );
    };
    let mut reader = Reader {
        py,
        readline: unsafe { (*tokenizer).readline },
        encoding: unsafe { (*tokenizer).encoding },
    };
    let table = lexer.table();
    let result = match lexer.next(&mut reader) {
        Err(fault) => raise_fault(py, fault),
        Ok(Item::End) => crate::raise_exception(py, BuiltinExc::StopIteration, "EOF"),
        Ok(Item::Blank) => crate::raise_exception(py, BuiltinExc::StopIteration, ""),
        Ok(Item::Token(token)) => (|| {
            let last = unsafe { (*tokenizer).line };
            let line = match &token.line {
                Line::Same if last != 0 => owned(py, retain(py, last))?,
                Line::Empty | Line::Same => owned(py, text(py, ""))?,
                Line::New(line) => {
                    let line = owned(py, text(py, line))?;
                    let new = retain(py, line.bits());
                    unsafe { (*tokenizer).line = new };
                    if last != 0 {
                        crate::dec_ref_bits(py, last);
                    }
                    line
                }
            };
            let Some(code) = table.number(token.kind) else {
                return crate::raise_exception(
                    py,
                    BuiltinExc::RuntimeError,
                    "the lexer gave a token absent from the target Python",
                );
            };
            make_token_tuple(py, code, token.text, token.start, token.end, line.bits())
        })(),
    };
    unsafe { (*tokenizer).lexer = Some(lexer) };
    result
}

/// The lines that a `readline` callable gives. Its errors stay pending.
struct Reader<'a, 'py> {
    py: &'a crate::PyToken<'py>,
    readline: u64,
    encoding: u64,
}

impl Host for Reader<'_, '_> {
    type Error = ();

    fn line(&mut self, buffer: &mut Vec<u8>) -> Result<(), ()> {
        let py = self.py;
        let line = unsafe { crate::call::dispatch::call_callable0(py, self.readline) };
        let Some(mut line) = owned(py, line) else {
            return crate::builtins::exceptions::take_pending_kind(py, BuiltinExc::StopIteration)
                .then_some(())
                .ok_or(());
        };
        if self.encoding != 0 {
            let bytes = obj_from_bits(line.bits())
                .as_ptr()
                .is_some_and(|ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_BYTES);
            if !bytes {
                return refuse_line(py, "readline() returned a non-bytes object");
            }
            let errors = crate::NameId::Replace.bits(py);
            let decoded =
                crate::molt_bytes_decode_attached_body(py, line.bits(), self.encoding, errors);
            line = owned(py, decoded).ok_or(())?;
        } else if !is_string(line.bits()) {
            return refuse_line(py, "readline() returned a non-string object");
        }
        if !crate::object::ops_string::require_strict_utf8(py, line.bits()) {
            return Err(());
        }
        let copied = unsafe {
            with_string_bytes(obj_from_bits(line.bits()), |line| {
                buffer.extend_from_slice(line)
            })
        };
        copied.ok_or(())
    }

    fn warn(&mut self, line: i64, message: &str) -> Result<bool, ()> {
        let category = BuiltinExc::SyntaxWarning;
        if crate::builtins::warnings_ext::emit_source_warning(
            self.py,
            category,
            message,
            SOURCE_NAME,
            line,
        ) {
            return Ok(true);
        }
        crate::builtins::exceptions::take_pending_kind(self.py, category)
            .then_some(false)
            .ok_or(())
    }
}

fn refuse_line(py: &crate::PyToken<'_>, message: &str) -> Result<(), ()> {
    type_error::<()>(py, message);
    Err(())
}

fn raise_fault(py: &crate::PyToken<'_>, fault: Fault<()>) -> Option<u64> {
    match fault {
        Fault::Host(()) => None,
        Fault::Syntax(fault) => raise_syntax_fault(py, &fault),
        Fault::OpenAtEnd { line, offset } => raise_open_at_end(py, line, offset),
        // CPython asks for a string of negative length here.
        Fault::Unreadable if crate::object::ops_sys::runtime_target_at_least(py, 3, 14) => {
            crate::raise_exception(py, BuiltinExc::MemoryError, "")
        }
        Fault::Unreadable => crate::raise_exception(
            py,
            BuiltinExc::SystemError,
            "Negative size passed to PyUnicode_New",
        ),
        Fault::Undecodable(bytes) => {
            let bytes = token_allocation(py, crate::alloc_bytes(py, &bytes))?;
            let default = crate::missing_bits(py);
            let decoded =
                crate::molt_bytes_decode_attached_body(py, bytes.bits(), default, default);
            owned(py, decoded).map(|_| none())
        }
    }
}

/// `error(message, (file name, line, column, text, end line, end column))`.
fn raise_syntax_fault(py: &crate::PyToken<'_>, fault: &SyntaxFault) -> Option<u64> {
    let integer = |value: i64| MoltObject::from_int(value).bits();
    let class = match fault.kind {
        SyntaxKind::Syntax => BuiltinExc::SyntaxError,
        SyntaxKind::Indentation => BuiltinExc::IndentationError,
        SyntaxKind::Tab => BuiltinExc::TabError,
    };
    let message = owned(py, text(py, &fault.message))?;
    let name = owned(py, text(py, SOURCE_NAME))?;
    let source = owned(py, text(py, &fault.text))?;
    let (end_line, end_column) = fault.end.map_or((none(), none()), |(line, column)| {
        (integer(line), integer(column))
    });
    let place = [
        name.bits(),
        integer(fault.line),
        integer(fault.column),
        source.bits(),
        end_line,
        end_column,
    ];
    let place = owned(py, tuple(py, &place))?;
    let error = new_syntax_error(py, class, &[message.bits(), place.bits()])?;
    crate::builtins::exceptions::record_exception_owned(
        py,
        crate::ptr_from_bits(error.into_bits()),
    );
    None
}

/// This error has only a message; CPython sets its place afterwards.
fn raise_open_at_end(py: &crate::PyToken<'_>, line: i64, offset: i64) -> Option<u64> {
    use molt_obj_model::ExceptionTypedField as Field;
    let message = owned(py, text(py, "unexpected EOF in multi-line statement"))?;
    let name = owned(py, text(py, SOURCE_NAME))?;
    let line = MoltObject::from_int(line).bits();
    let error = new_syntax_error(py, BuiltinExc::SyntaxError, &[message.bits()])?;
    let place = [
        (Field::SyntaxFilename, name.bits()),
        (Field::SyntaxLineNumber, line),
        (Field::SyntaxOffset, MoltObject::from_int(offset).bits()),
        (Field::SyntaxEndLineNumber, line),
    ];
    let placed = crate::builtins::exceptions::exception_typed_fields_replace_internal(
        py,
        error.bits(),
        &place,
    );
    if let Err(message) = placed {
        return crate::raise_exception(py, BuiltinExc::SystemError, message);
    }
    crate::builtins::exceptions::record_exception_owned(
        py,
        crate::ptr_from_bits(error.into_bits()),
    );
    None
}

fn new_syntax_error<'a, 'py>(
    py: &'a crate::PyToken<'py>,
    class: BuiltinExc,
    args: &[u64],
) -> Option<ExceptionValue<'a, 'py>> {
    let args = token_allocation(py, crate::alloc_tuple(py, args))?;
    let class = crate::builtins::exceptions::exception_class_bits(py, class);
    token_allocation(
        py,
        crate::builtins::exceptions::alloc_exception_from_class_bits(py, class, args.bits()),
    )
}

fn make_token_tuple(
    py: &crate::PyToken<'_>,
    tok_type: i64,
    string: &str,
    start: (i64, i64),
    end: (i64, i64),
    line_bits: u64,
) -> Option<u64> {
    if crate::exception_pending(py) {
        return None;
    }
    let string = token_allocation(py, crate::alloc_string(py, string.as_bytes()))?;
    let start = token_allocation(
        py,
        crate::alloc_tuple(
            py,
            &[
                MoltObject::from_int(start.0).bits(),
                MoltObject::from_int(start.1).bits(),
            ],
        ),
    )?;
    let end = token_allocation(
        py,
        crate::alloc_tuple(
            py,
            &[
                MoltObject::from_int(end.0).bits(),
                MoltObject::from_int(end.1).bits(),
            ],
        ),
    )?;
    let elems = [
        MoltObject::from_int(tok_type).bits(),
        string.bits(),
        start.bits(),
        end.bits(),
        line_bits,
    ];
    token_allocation(py, crate::alloc_tuple(py, &elems)).map(ExceptionValue::into_bits)
}

/// Detect source encoding using the first two byte lines.
pub(crate) fn molt_linecache_detect_encoding_attached_body(
    _py: &crate::PyToken<'_>,
    first_bits: u64,
    second_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if crate::exception_pending(py) {
            return MoltObject::none().bits();
        }
        let first_obj = crate::obj_from_bits(first_bits);
        let second_obj = crate::obj_from_bits(second_bits);
        let first_bytes = first_obj
            .as_ptr()
            .and_then(|ptr| unsafe { crate::bytes_like_slice(ptr) })
            .unwrap_or(&[]);
        let second_bytes = second_obj
            .as_ptr()
            .and_then(|ptr| unsafe { crate::bytes_like_slice(ptr) })
            .unwrap_or(&[]);
        let detection = detect_source_encoding(first_bytes, second_bytes);
        encoding_detection_tuple(py, &detection.encoding, detection.bom_found)
    })
}

fn encoding_detection_tuple(py: &crate::PyToken<'_>, encoding: &str, bom_found: bool) -> u64 {
    if crate::exception_pending(py) {
        return MoltObject::none().bits();
    }
    let Some(encoding) = token_allocation(py, crate::alloc_string(py, encoding.as_bytes())) else {
        return MoltObject::none().bits();
    };
    let elems = [encoding.bits(), MoltObject::from_bool(bom_found).bits()];
    token_allocation(py, crate::alloc_tuple(py, &elems))
        .map(ExceptionValue::into_bits)
        .unwrap_or_else(|| MoltObject::none().bits())
}

#[cfg(test)]
#[path = "tokenize_tests.rs"]
mod tests;

include!("../../attached_exports_generated/builtins/functions/tokenize.rs");
