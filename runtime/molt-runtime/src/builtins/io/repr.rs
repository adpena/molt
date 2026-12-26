//! `repr` of the streams that have their own: `FileIO`, the three buffered
//! classes and `TextIOWrapper`. The others use `object.__repr__`. CPython reads
//! `name` and `mode` as attributes, so a subclass and an instance can change
//! them, and their `repr` can come back to the stream.
use super::*;
use crate::builtins::platform::getattr_optional_bits;
use crate::builtins::type_names::class_type_name;
use crate::object::ops_format::{ReprGuard, format_obj_bytes};
use crate::object::{StreamLifecycle, ops_sys};
use crate::{BuiltinExc, NameId};
use molt_runtime_core::OwnedRuntimeValue;

/// An exception is pending.
struct Raised;

/// The value of an attribute, or `None` when the stream has no such attribute.
fn attribute<'a>(
    py: &'a PyToken<'_>,
    stream: u64,
    name: NameId,
) -> Result<Option<OwnedRuntimeValue<'a>>, Raised> {
    let key = buffered::owned(py, name.owned_bits(py).ok_or(Raised)?);
    match getattr_optional_bits(py, stream, key.bits()) {
        Ok(value) => Ok(value.map(|value| buffered::owned(py, value))),
        Err(_) => Err(Raised),
    }
}

/// `name` of a wrapper: a detached stream has none.
fn wrapper_name<'a>(
    py: &'a PyToken<'_>,
    stream: u64,
) -> Result<Option<OwnedRuntimeValue<'a>>, Raised> {
    attribute(py, stream, NameId::Name).or_else(|raised| {
        if !buffered::pending_matches(py, BuiltinExc::ValueError) {
            return Err(raised);
        }
        clear_exception(py);
        Ok(None)
    })
}

/// From 3.13 `FileIO` and `TextIOWrapper` name the class of the stream.
fn names_subclass(py: &PyToken<'_>) -> bool {
    ops_sys::runtime_target_at_least(py, 3, 13)
}

/// Those two cut that name. The other streams print it whole.
fn name_form(py: &PyToken<'_>, class: u64) -> TypeNameForm {
    match StreamClass::of(py, class) {
        Some(StreamClass::FileIO | StreamClass::TextIOWrapper) if names_subclass(py) => {
            TypeNameForm::TpName100
        }
        _ => TypeNameForm::TpName,
    }
}

/// `Py_ReprEnter` with the refusal that every stream gives.
fn enter(py: &PyToken<'_>, stream: *mut u8) -> Result<ReprGuard, Raised> {
    let guard = ReprGuard::new(py, stream);
    if guard.active() {
        return Ok(guard);
    }
    if !exception_pending(py) {
        let class = unsafe { object_class_bits(stream) };
        let class = class_type_name(py, name_form(py, class), class);
        let message = format!("reentrant call inside {class}.__repr__");
        raise_exception::<u64>(py, BuiltinExc::RuntimeError, &message);
    }
    Err(Raised)
}

/// Append ` label=repr(value)`.
fn append(py: &PyToken<'_>, out: &mut Vec<u8>, label: &str, value: u64) -> Result<(), Raised> {
    let text = format_obj_bytes(py, obj_from_bits(value));
    if exception_pending(py) {
        return Err(Raised);
    }
    out.extend(format!(" {label}=").bytes());
    out.extend(text);
    Ok(())
}

fn file(py: &PyToken<'_>, stream: *mut u8, out: &mut Vec<u8>) -> Result<(), Raised> {
    let bits = MoltObject::from_ptr(stream).bits();
    let handle = || unsafe { &*file_handle_ptr(stream) };
    if file_handle_is_closed(handle()) {
        out.extend(b" [closed]");
        return Ok(());
    }
    if let Some(name) = attribute(py, bits, NameId::Name)? {
        let _guard = enter(py, stream)?;
        append(py, out, "name", name.bits())?;
    } else {
        let descriptor = buffered::owned(py, super::control::file_fileno(py, bits));
        if exception_pending(py) {
            return Err(Raised);
        }
        append(py, out, "fd", descriptor.bits())?;
    }
    // The name's `repr` can close the stream. Its mode and flag stay.
    let handle = handle();
    let closefd = if handle.closefd { "True" } else { "False" };
    out.extend(format!(" mode='{}' closefd={closefd}", file_handle_mode(py, handle)).bytes());
    Ok(())
}

fn buffered_stream(py: &PyToken<'_>, stream: *mut u8, out: &mut Vec<u8>) -> Result<(), Raised> {
    if let Some(name) = wrapper_name(py, MoltObject::from_ptr(stream).bits())? {
        let _guard = enter(py, stream)?;
        append(py, out, "name", name.bits())?;
    }
    Ok(())
}

fn text(py: &PyToken<'_>, stream: *mut u8, out: &mut Vec<u8>) -> Result<(), Raised> {
    let bits = MoltObject::from_ptr(stream).bits();
    let handle = || unsafe { &*file_handle_ptr(stream) };
    if handle().lifecycle == StreamLifecycle::Uninitialized {
        lifecycle::raise_not_open(py, handle());
        return Err(Raised);
    }
    let _guard = enter(py, stream)?;
    if let Some(name) = wrapper_name(py, bits)? {
        append(py, out, "name", name.bits())?;
    }
    if let Some(mode) = attribute(py, bits, NameId::Mode)? {
        append(py, out, "mode", mode.bits())?;
    }
    let encoding = match handle().layer.as_ref().and_then(|layer| layer.encoding()) {
        Some(encoding) => {
            let pointer = alloc_string(py, encoding.as_bytes());
            if pointer.is_null() {
                return Err(Raised);
            }
            MoltObject::from_ptr(pointer).bits()
        }
        None => MoltObject::none().bits(),
    };
    let encoding = buffered::owned(py, encoding);
    append(py, out, "encoding", encoding.bits())
}

pub(crate) extern "C" fn io_stream_repr(context: u64, stream: u64) -> u64 {
    let attached = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        let none = MoltObject::none().bits();
        let Some(pointer) = obj_from_bits(stream)
            .as_ptr()
            .filter(|&pointer| unsafe { object_type_id(pointer) } == TYPE_ID_FILE_HANDLE)
        else {
            return raise_exception(py, BuiltinExc::TypeError, "expected file handle");
        };
        let _stream = OwnedRuntimeValue::retain(py.core_token(), stream);
        let class = unsafe { object_class_bits(pointer) };
        let native = StreamClass::of(py, class);
        let mut out = b"<".to_vec();
        out.extend(match native {
            // Through 3.12 these two name their own class for a subclass too.
            Some(StreamClass::FileIO) if !names_subclass(py) => b"_io.FileIO".to_vec(),
            Some(StreamClass::TextIOWrapper) if !names_subclass(py) => {
                b"_io.TextIOWrapper".to_vec()
            }
            _ => class_type_name(py, name_form(py, class), class).into_bytes(),
        });
        let rendered = match native {
            Some(class) if class.is_buffered() => buffered_stream(py, pointer, &mut out),
            Some(StreamClass::TextIOWrapper) => text(py, pointer, &mut out),
            _ => file(py, pointer, &mut out),
        };
        if rendered.is_err() {
            return none;
        }
        out.push(b'>');
        let text = alloc_string(py, &out);
        if text.is_null() {
            return none;
        }
        MoltObject::from_ptr(text).bits()
    })
}
