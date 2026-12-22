//! `_io.BufferedRWPair` and `_io.IncrementalNewlineDecoder`.
//!
//! Neither owns a physical stream. The pair forwards to a real BufferedReader
//! and BufferedWriter; the decoder adds newline state to another decoder.
//! Pinned CPython Modules/_io/bufferedio.c and textio.c own the call and error
//! order.
use super::buffered::{call, owned};
use super::text::{newline_kinds, newlines_value, translate_universal_newlines};
use super::*;
use crate::BuiltinExc;
use crate::NameId;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::types::native_descriptors::{
    NativeDescriptorFlavor, NativeDescriptorSelector, NativeDescriptorSpec, alloc_native_descriptor,
};
use crate::builtins::types::{
    ClassSemanticPolicy, NO_RUNTIME_ARGUMENT_NAMES, RuntimeClassLayout,
    RuntimeClassMethodSpec as Method, RuntimeMethodSignature, SELF_RUNTIME_ARGUMENT_NAMES,
    configure_runtime_class_methods, init_cached_runtime_class_with_base, set_class_method,
};
use crate::object::ObjectShapeId;
use molt_runtime_core::OwnedRuntimeValue;

/// Zeroed storage is the state before `__init__`.
#[repr(C)]
struct RwPair {
    reader: u64,
    writer: u64,
}

/// `errors` is zero until `__init__` runs, as in CPython.
#[repr(C)]
struct NewlineDecoder {
    decoder: u64,
    errors: u64,
    seen: u8,
    pending_cr: bool,
    translate: bool,
}

fn none() -> u64 {
    MoltObject::none().bits()
}

pub(crate) unsafe fn io_visit_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    mut visit: impl FnMut(u64),
) {
    let edges = unsafe {
        match shape {
            ObjectShapeId::IoRwPair => {
                let pair = &*ptr.cast::<RwPair>();
                [pair.reader, pair.writer]
            }
            ObjectShapeId::IoNewlineDecoder => {
                let decoder = &*ptr.cast::<NewlineDecoder>();
                [decoder.decoder, decoder.errors]
            }
            _ => unreachable!("non-io object shape"),
        }
    };
    edges.into_iter().for_each(&mut visit);
}

pub(crate) unsafe fn io_detach_owned_edges(
    shape: ObjectShapeId,
    ptr: *mut u8,
    mut detach: impl FnMut(u64),
) {
    let edges = unsafe {
        match shape {
            ObjectShapeId::IoRwPair => {
                let pair = &mut *ptr.cast::<RwPair>();
                [
                    std::mem::take(&mut pair.reader),
                    std::mem::take(&mut pair.writer),
                ]
            }
            ObjectShapeId::IoNewlineDecoder => {
                let decoder = &mut *ptr.cast::<NewlineDecoder>();
                [
                    std::mem::take(&mut decoder.decoder),
                    std::mem::take(&mut decoder.errors),
                ]
            }
            _ => unreachable!("non-io object shape"),
        }
    };
    edges.into_iter().for_each(&mut detach);
}

fn layout<T>(shape: ObjectShapeId, instance_dict: bool) -> RuntimeClassLayout {
    RuntimeClassLayout {
        semantics: ClassSemanticPolicy::heap(true, true),
        native_module: Some("_io"),
        layout_size: (std::mem::size_of::<T>()
            + std::mem::size_of::<molt_codegen_abi::InstanceDictTail>())
            as i64,
        instance_shape: Some(shape),
        native_slots: Some(crate::object::class_storage::ClassSlotPolicy {
            allows_dict: instance_dict,
            allows_weakref: instance_dict,
            variable_sized: false,
        }),
    }
}

fn getter(
    py: &PyToken<'_>,
    owner: u64,
    dict: *mut u8,
    name: NameId,
    callable: crate::builtins::functions::RuntimeCallableRef,
) -> bool {
    let getter = crate::builtins::methods::alloc_builtin_function(py, callable, 2);
    if getter == 0 || exception_pending(py) {
        return false;
    }
    let getter = owned(py, getter);
    let key = name.bits(py);
    if key == 0 {
        return false;
    }
    let descriptor = alloc_native_descriptor(
        py,
        NativeDescriptorSpec {
            flavor: NativeDescriptorFlavor::GetSet,
            operation: NativeDescriptorSelector::NoSelector,
            owner,
            name: key,
            doc: none(),
            getter: getter.bits(),
            setter: none(),
            deleter: none(),
        },
    );
    if exception_pending(py) {
        return false;
    }
    let published = set_class_method(py, dict, name, descriptor);
    dec_ref_bits(py, descriptor);
    published
}

fn keywords(
    name: NameId,
    kind: Kind,
    callable: crate::builtins::functions::RuntimeCallableRef,
) -> Method<'static> {
    Method::with_signature(
        name,
        kind,
        callable,
        2,
        RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
    )
}

fn positional(
    name: NameId,
    callable: crate::builtins::functions::RuntimeCallableRef,
) -> Method<'static> {
    Method::with_signature(
        name,
        Kind::MethodDescriptor,
        callable,
        2,
        RuntimeMethodSignature::new(SELF_RUNTIME_ARGUMENT_NAMES, true, false),
    )
}

pub(super) fn rw_pair_class(py: &PyToken<'_>) -> u64 {
    let fixed = |name, callable| Method::fixed(name, Kind::MethodDescriptor, callable, 1);
    let methods = [
        keywords(
            NameId::DunderInit,
            Kind::WrapperDescriptor,
            fn_ref!(rw_pair_init),
        ),
        positional(NameId::Read, fn_ref!(rw_pair_read)),
        positional(NameId::Peek, fn_ref!(rw_pair_peek)),
        positional(NameId::Read1, fn_ref!(rw_pair_read1)),
        positional(NameId::Readinto, fn_ref!(rw_pair_readinto)),
        positional(NameId::Readinto1, fn_ref!(rw_pair_readinto1)),
        positional(NameId::Write, fn_ref!(rw_pair_write)),
        fixed(NameId::Flush, fn_ref!(rw_pair_flush)),
        fixed(NameId::Readable, fn_ref!(rw_pair_readable)),
        fixed(NameId::Writable, fn_ref!(rw_pair_writable)),
        fixed(NameId::Close, fn_ref!(rw_pair_close)),
        fixed(NameId::Isatty, fn_ref!(rw_pair_isatty)),
    ];
    init_cached_runtime_class_with_base(
        py,
        &crate::state::runtime_state::runtime_state(py)
            .types
            .io_rw_pair_class,
        "BufferedRWPair",
        builtin_classes(py).buffered_io_base,
        layout::<RwPair>(ObjectShapeId::IoRwPair, true),
        |owner, dict| {
            configure_runtime_class_methods(py, owner, dict, &methods)
                && getter(py, owner, dict, NameId::Closed, fn_ref!(rw_pair_closed))
        },
    )
}

pub(super) fn newline_decoder_class(py: &PyToken<'_>) -> u64 {
    let methods = [
        keywords(
            NameId::DunderInit,
            Kind::WrapperDescriptor,
            fn_ref!(newline_decoder_init),
        ),
        keywords(
            NameId::Decode,
            Kind::MethodDescriptor,
            fn_ref!(newline_decoder_decode),
        ),
        Method::fixed(
            NameId::Getstate,
            Kind::MethodDescriptor,
            fn_ref!(newline_decoder_getstate),
            1,
        ),
        Method::fixed(
            NameId::Setstate,
            Kind::MethodDescriptor,
            fn_ref!(newline_decoder_setstate),
            2,
        ),
        Method::fixed(
            NameId::Reset,
            Kind::MethodDescriptor,
            fn_ref!(newline_decoder_reset),
            1,
        ),
    ];
    init_cached_runtime_class_with_base(
        py,
        &crate::state::runtime_state::runtime_state(py)
            .types
            .io_newline_decoder_class,
        "IncrementalNewlineDecoder",
        builtin_classes(py).object,
        layout::<NewlineDecoder>(ObjectShapeId::IoNewlineDecoder, false),
        |owner, dict| {
            configure_runtime_class_methods(py, owner, dict, &methods)
                && getter(
                    py,
                    owner,
                    dict,
                    NameId::Newlines,
                    fn_ref!(newline_decoder_newlines),
                )
        },
    )
}

/// The payload of `bits`, refused with a TypeError unless it has `shape`.
/// Method and getter admission normally refuses a foreign receiver first.
fn payload<T>(py: &PyToken<'_>, bits: u64, shape: ObjectShapeId) -> Option<*mut T> {
    match obj_from_bits(bits).as_ptr().filter(|&ptr| unsafe {
        object_type_id(ptr) == TYPE_ID_OBJECT && crate::object::object_shape_id(ptr) == shape
    }) {
        Some(ptr) => Some(ptr.cast()),
        None => raise_exception(py, BuiltinExc::TypeError, "unexpected _io receiver type"),
    }
}

fn call_values(py: &PyToken<'_>, function: u64, values: &[u64]) -> u64 {
    let builder = crate::molt_callargs_new_attached_body(py, values.len() as u64, 0);
    let Some(ptr) = obj_from_bits(builder).as_ptr() else {
        return none();
    };
    let mut guard = PtrDropGuard::new(py, ptr);
    for &value in values {
        let pushed = unsafe { crate::molt_callargs_push_pos_attached_body(py, builder, value) };
        dec_ref_bits(py, pushed);
        if exception_pending(py) {
            return none();
        }
    }
    // call_bind consumes the builder.
    guard.release();
    crate::molt_call_bind_attached_body(py, function, builder)
}

fn method<'a>(py: &'a PyToken<'_>, object: u64, name: NameId) -> Option<OwnedRuntimeValue<'a>> {
    let key = owned(py, name.owned_bits(py)?);
    let function = molt_getattr_builtin_attached_body(py, object, key.bits(), missing_bits(py));
    let function = owned(py, function);
    (!exception_pending(py)).then_some(function)
}

#[derive(Clone, Copy)]
enum Side {
    Reader,
    Writer,
}

fn side<'a>(py: &'a PyToken<'_>, pair: u64, side: Side) -> Option<OwnedRuntimeValue<'a>> {
    let pair = payload::<RwPair>(py, pair, ObjectShapeId::IoRwPair)?;
    let stream = unsafe {
        match side {
            Side::Reader => (*pair).reader,
            Side::Writer => (*pair).writer,
        }
    };
    if stream == 0 {
        return raise_exception(
            py,
            BuiltinExc::ValueError,
            "I/O operation on uninitialized object",
        );
    }
    Some(OwnedRuntimeValue::retain(py.core_token(), stream))
}

/// CPython's `_forward_call`: `arguments` is the method's own `*args` tuple.
fn forward(
    py: &PyToken<'_>,
    pair: u64,
    to: Side,
    name: NameId,
    arguments: Option<u64>,
) -> Option<u64> {
    let stream = side(py, pair, to)?;
    let function = method(py, stream.bits(), name)?;
    let values = match arguments {
        Some(arguments) => unsafe {
            crate::object::seq_access::snapshot(
                py,
                obj_from_bits(arguments).as_ptr()?,
                "BufferedRWPair arguments",
            )?
            .to_vec()
        },
        None => Vec::new(),
    };
    let result = call_values(py, function.bits(), &values);
    if exception_pending(py) {
        dec_ref_bits(py, result);
        return None;
    }
    Some(result)
}

macro_rules! forward_methods {
    ($($entry:ident => $side:ident.$name:ident $(($arguments:ident))?;)+) => {$(
        pub(crate) extern "C" fn $entry(context: u64, pair: u64 $(, $arguments: u64)?) -> u64 {
            let py = unsafe { PyToken::from_attached_context(context) };
            crate::with_attached_entry_nopanic!(py, py, {
                #[allow(unused_mut, unused_assignments)]
                let mut arguments = None;
                $(arguments = Some($arguments);)?
                forward(py, pair, Side::$side, NameId::$name, arguments).unwrap_or_else(none)
            })
        }
    )+};
}

forward_methods! {
    rw_pair_read => Reader.Read(arguments);
    rw_pair_peek => Reader.Peek(arguments);
    rw_pair_read1 => Reader.Read1(arguments);
    rw_pair_readinto => Reader.Readinto(arguments);
    rw_pair_readinto1 => Reader.Readinto1(arguments);
    rw_pair_write => Writer.Write(arguments);
    rw_pair_flush => Writer.Flush;
    rw_pair_readable => Reader.Readable;
    rw_pair_writable => Writer.Writable;
}

pub(crate) extern "C" fn rw_pair_init(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let label = "BufferedRWPair";
        let Some(arguments) = NativeArguments::read(py, label, args, kwargs) else {
            return none();
        };
        let Some(pair_bits) = arguments.receiver(py) else {
            return none();
        };
        if payload::<RwPair>(py, pair_bits, ObjectShapeId::IoRwPair).is_none() {
            return none();
        }
        if arguments.keyword_pairs().next().is_some() {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("{label}() takes no keyword arguments"),
            );
        }
        let values = arguments.values();
        let given = values.len();
        let (&[reader, writer] | &[reader, writer, _]) = values else {
            let bound = if given < 2 { "at least 2" } else { "at most 3" };
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!("{label} expected {bound} arguments, got {given}"),
            );
        };
        let size = match values.get(2) {
            Some(&size) => {
                let size = crate::builtins::numbers::index_ssize_from_obj(py, size);
                if exception_pending(py) {
                    return none();
                }
                MoltObject::from_int(size).bits()
            }
            None => MoltObject::from_int(default_buffer_size(py)).bits(),
        };
        if !buffered::require(py, reader, buffered::Capability::Readable)
            || !buffered::require(py, writer, buffered::Capability::Writable)
        {
            return none();
        }
        let classes = builtin_classes(py);
        for (class, raw, readable) in [
            (classes.buffered_reader, reader, true),
            (classes.buffered_writer, writer, false),
        ] {
            let stream = buffered::new(py, class, readable);
            let Some(pointer) = obj_from_bits(stream).as_ptr() else {
                return none();
            };
            let result = unsafe { buffered::initialize(py, stream, pointer, raw, size, readable) };
            dec_ref_bits(py, result);
            let failed = exception_pending(py);
            let Some(pair) = payload::<RwPair>(py, pair_bits, ObjectShapeId::IoRwPair) else {
                dec_ref_bits(py, stream);
                return none();
            };
            let installed = if failed { 0 } else { stream };
            let previous = unsafe {
                std::mem::replace(
                    if readable {
                        &mut (*pair).reader
                    } else {
                        &mut (*pair).writer
                    },
                    installed,
                )
            };
            dec_ref_bits(py, previous);
            if failed {
                // CPython clears a published reader when the writer fails.
                let reader = unsafe { std::mem::take(&mut (*pair).reader) };
                dec_ref_bits(py, reader);
                dec_ref_bits(py, stream);
                return none();
            }
        }
        none()
    })
}

/// The writer closes first. The reader closes even when that fails, and the
/// reader's error then carries the writer's as context.
pub(crate) extern "C" fn rw_pair_close(context: u64, pair: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let _scope = crate::builtins::exceptions::ExceptionStackScope::push(py);
        if let Some(result) = forward(py, pair, Side::Writer, NameId::Close, None) {
            dec_ref_bits(py, result);
        }
        let error = crate::builtins::exceptions::take_raised(py);
        let result = forward(py, pair, Side::Reader, NameId::Close, None);
        io_chain_close_error(py, error);
        match result {
            Some(result) if exception_pending(py) => {
                dec_ref_bits(py, result);
                none()
            }
            result => result.unwrap_or_else(none),
        }
    })
}

pub(crate) extern "C" fn rw_pair_isatty(context: u64, pair: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        match forward(py, pair, Side::Writer, NameId::Isatty, None) {
            Some(value) if value == MoltObject::from_bool(false).bits() => {
                forward(py, pair, Side::Reader, NameId::Isatty, None).unwrap_or_else(none)
            }
            value => value.unwrap_or_else(none),
        }
    })
}

pub(crate) extern "C" fn rw_pair_closed(context: u64, _descriptor: u64, pair: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(payload) = payload::<RwPair>(py, pair, ObjectShapeId::IoRwPair) else {
            return none();
        };
        let writer = unsafe { (*payload).writer };
        if writer == 0 {
            return raise_exception(
                py,
                BuiltinExc::RuntimeError,
                "the BufferedRWPair object is being garbage-collected",
            );
        }
        let writer = OwnedRuntimeValue::retain(py.core_token(), writer);
        method(py, writer.bits(), NameId::Closed)
            .map(OwnedRuntimeValue::into_bits)
            .unwrap_or_else(none)
    })
}

fn decoder_payload(py: &PyToken<'_>, bits: u64) -> Option<*mut NewlineDecoder> {
    let decoder = payload::<NewlineDecoder>(py, bits, ObjectShapeId::IoNewlineDecoder)?;
    if unsafe { (*decoder).errors } == 0 {
        return raise_exception(
            py,
            BuiltinExc::ValueError,
            "IncrementalNewlineDecoder.__init__() not called",
        );
    }
    Some(decoder)
}

/// The wrapped decoder, or `None` when input is already text.
unsafe fn inner<'a>(
    py: &'a PyToken<'_>,
    decoder: *mut NewlineDecoder,
) -> Option<OwnedRuntimeValue<'a>> {
    let inner = unsafe { (*decoder).decoder };
    (!obj_from_bits(inner).is_none()).then(|| OwnedRuntimeValue::retain(py.core_token(), inner))
}

pub(crate) extern "C" fn newline_decoder_init(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let label = "IncrementalNewlineDecoder";
        let Some(arguments) = NativeArguments::read(py, label, args, kwargs) else {
            return none();
        };
        let Some(bits) = arguments.receiver(py) else {
            return none();
        };
        let Some(bound) = arguments.named(py, label, ["decoder", "translate", "errors"], 2) else {
            return none();
        };
        let (Some(inner), Some(translate)) = (bound[0], bound[1]) else {
            return none();
        };
        let translate = is_truthy(py, obj_from_bits(translate));
        if exception_pending(py) {
            return none();
        }
        let errors = match bound[2] {
            Some(errors) => {
                inc_ref_bits(py, errors);
                errors
            }
            None => {
                let strict = alloc_string(py, b"strict");
                if strict.is_null() {
                    return none();
                }
                MoltObject::from_ptr(strict).bits()
            }
        };
        let Some(decoder) = payload::<NewlineDecoder>(py, bits, ObjectShapeId::IoNewlineDecoder)
        else {
            dec_ref_bits(py, errors);
            return none();
        };
        inc_ref_bits(py, inner);
        // Publish the complete new state before a release can run Python.
        let previous = unsafe {
            std::mem::replace(
                &mut *decoder,
                NewlineDecoder {
                    decoder: inner,
                    errors,
                    seen: 0,
                    pending_cr: false,
                    translate,
                },
            )
        };
        dec_ref_bits(py, previous.errors);
        dec_ref_bits(py, previous.decoder);
        none()
    })
}

pub(crate) extern "C" fn newline_decoder_decode(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(arguments) = NativeArguments::read(py, "decode", args, kwargs) else {
            return none();
        };
        let Some(bits) = arguments.receiver(py) else {
            return none();
        };
        let Some(bound) = arguments.named(py, "decode", ["input", "final"], 1) else {
            return none();
        };
        let Some(input) = bound[0] else {
            return none();
        };
        let last = bound[1].is_some_and(|value| is_truthy(py, obj_from_bits(value)));
        if exception_pending(py) {
            return none();
        }
        let Some(decoder) = decoder_payload(py, bits) else {
            return none();
        };
        let output = match unsafe { inner(py, decoder) } {
            Some(inner) => {
                let Some(function) = method(py, inner.bits(), NameId::Decode) else {
                    return none();
                };
                let values = [input, MoltObject::from_bool(last).bits()];
                owned(py, call_values(py, function.bits(), &values))
            }
            None => OwnedRuntimeValue::retain(py.core_token(), input),
        };
        if exception_pending(py) {
            return none();
        }
        let Some(mut text) = string_contents(output.bits()) else {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "decoder should return a string result, not '{}'",
                    class_name_for_error(type_of_bits(py, output.bits()))
                ),
            );
        };
        let state = unsafe { &mut *decoder };
        let mut changed = false;
        if state.pending_cr && (last || !text.is_empty()) {
            text.insert(0, b'\r');
            state.pending_cr = false;
            changed = true;
        }
        // Hold back a final \r even without translation: a \r\n pair then
        // always leaves in one piece.
        if !last && text.last() == Some(&b'\r') {
            text.pop();
            state.pending_cr = true;
            changed = true;
        }
        let kinds = newline_kinds(&text);
        state.seen |= kinds;
        if state.translate && kinds & (NEWLINE_KIND_CR | NEWLINE_KIND_CRLF) != 0 {
            text = translate_universal_newlines(&text);
            changed = true;
        }
        if !changed {
            return output.into_bits();
        }
        let text = alloc_string(py, &text);
        if text.is_null() {
            none()
        } else {
            MoltObject::from_ptr(text).bits()
        }
    })
}

/// Read `(object, unsigned 64-bit flag)` as the `K` argument converter does. A
/// larger integer keeps its low 64 bits. CPython accepts `__index__` from 3.14
/// and warns about the lost bits from 3.15.
fn state_pair<'a>(
    py: &'a PyToken<'_>,
    state: u64,
    message: &str,
) -> Option<(OwnedRuntimeValue<'a>, u64)> {
    use crate::builtins::numbers::{
        has_index_protocol, index_bigint_from_obj, index_integral_payload_bits,
    };
    let refuse = || raise_exception(py, BuiltinExc::TypeError, message);
    let minor = crate::object::ops_sys::runtime_target_python_info(runtime_state(py)).minor;
    let pointer = obj_from_bits(state).as_ptr()?;
    let values = unsafe { crate::object::seq_access::snapshot(py, pointer, "decoder state")? };
    let &[buffer, flag] = &*values else {
        return refuse();
    };
    let buffer = OwnedRuntimeValue::retain(py.core_token(), buffer);
    if index_integral_payload_bits(flag).is_none()
        && (minor < 14 || !has_index_protocol(py, flag).ok()?)
    {
        return refuse();
    }
    let flag = index_bigint_from_obj(py, flag, message)?;
    let range = num_bigint::BigInt::from(i64::MIN)..=num_bigint::BigInt::from(u64::MAX);
    if minor >= 15
        && !range.contains(&flag)
        && !crate::builtins::warnings_ext::emit_deprecation_warning(
            py,
            "integer value out of range",
        )
    {
        return None;
    }
    let low = flag & range.end();
    Some((buffer, num_traits::ToPrimitive::to_u64(&low)?))
}

fn string_contents(bits: u64) -> Option<Vec<u8>> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    unsafe {
        (object_type_id(ptr) == TYPE_ID_STRING)
            .then(|| std::slice::from_raw_parts(string_bytes(ptr), string_len(ptr)).to_vec())
    }
}

fn is_tuple(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TUPLE })
}

fn alloc_state(py: &PyToken<'_>, buffer: u64, flag: u64) -> u64 {
    let flag = owned(
        py,
        crate::builtins::numbers::int_bits_from_i128(py, i128::from(flag)),
    );
    let state = alloc_tuple(py, &[buffer, flag.bits()]);
    if state.is_null() {
        none()
    } else {
        MoltObject::from_ptr(state).bits()
    }
}

pub(crate) extern "C" fn newline_decoder_getstate(context: u64, bits: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(decoder) = decoder_payload(py, bits) else {
            return none();
        };
        let (buffer, flag) = if let Some(inner) = unsafe { inner(py, decoder) } {
            let state = owned(py, call(py, inner.bits(), NameId::Getstate, None));
            if exception_pending(py) {
                return none();
            }
            let message = "illegal decoder state";
            if !is_tuple(state.bits()) {
                return raise_exception(py, BuiltinExc::TypeError, message);
            }
            let Some(state) = state_pair(py, state.bits(), message) else {
                return none();
            };
            state
        } else {
            let empty = alloc_bytes(py, b"");
            if empty.is_null() {
                return none();
            }
            (owned(py, MoltObject::from_ptr(empty).bits()), 0)
        };
        let pending = unsafe { (*decoder).pending_cr };
        alloc_state(py, buffer.bits(), flag << 1 | u64::from(pending))
    })
}

pub(crate) extern "C" fn newline_decoder_setstate(context: u64, bits: u64, state: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(decoder) = decoder_payload(py, bits) else {
            return none();
        };
        if !is_tuple(state) {
            return raise_exception(py, BuiltinExc::TypeError, "state argument must be a tuple");
        }
        let Some((buffer, flag)) = state_pair(py, state, "setstate(): illegal state argument")
        else {
            return none();
        };
        unsafe { (*decoder).pending_cr = flag & 1 != 0 };
        match unsafe { inner(py, decoder) } {
            Some(inner) => {
                let state = owned(py, alloc_state(py, buffer.bits(), flag >> 1));
                if exception_pending(py) {
                    return none();
                }
                call(py, inner.bits(), NameId::Setstate, Some(state.bits()))
            }
            None => none(),
        }
    })
}

pub(crate) extern "C" fn newline_decoder_reset(context: u64, bits: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(decoder) = decoder_payload(py, bits) else {
            return none();
        };
        unsafe {
            (*decoder).seen = 0;
            (*decoder).pending_cr = false;
        }
        match unsafe { inner(py, decoder) } {
            Some(inner) => call(py, inner.bits(), NameId::Reset, None),
            None => none(),
        }
    })
}

pub(crate) extern "C" fn newline_decoder_newlines(
    context: u64,
    _descriptor: u64,
    bits: u64,
) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        decoder_payload(py, bits)
            .and_then(|decoder| newlines_value(py, unsafe { (*decoder).seen }))
            .unwrap_or_else(none)
    })
}
