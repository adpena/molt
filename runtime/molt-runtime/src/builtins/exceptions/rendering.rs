//! Runtime-local exception descriptors and managed storage for the shared renderer.
//! Neither descriptor publication nor managed rendering acquires process C state.

use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use molt_obj_model::{
    ExceptionReprSlot, ExceptionStrSlot,
    exception_render::{
        ExceptionRenderArgs, ExceptionRenderContext, ExceptionRenderSnapshot,
        render_exception_group_repr, render_exception_repr, render_exception_str,
    },
};

/// Resolve the immutable factory identity, never a mutable __name__ or module
/// binding: the factory stamps each exact builtin exception class with its
/// kind, so this is one load.
fn declaring_spec(_py: &PyToken<'_>, class: u64) -> Option<&'static BuiltinExceptionSpec> {
    let ptr = obj_from_bits(class).as_ptr()?;
    unsafe { crate::object::class_storage::class_builtin_exception_kind(ptr) }.map(BuiltinExc::spec)
}

fn exact_builtin_str_slot(class: *mut u8) -> Option<ExceptionStrSlot> {
    unsafe { crate::object::class_storage::class_builtin_exception_kind(class) }
        .map(effective_str_slot)
}

/// The value forwarded by the immutable BaseException string slot when its
/// managed receiver still holds a single inline integer argument.
pub(crate) fn builtin_exception_inline_decimal_arg(
    _py: &PyToken<'_>,
    object: MoltObject,
) -> Option<u64> {
    let ptr = object.as_ptr()?;
    unsafe {
        if object_type_id(ptr) != TYPE_ID_EXCEPTION
            || !exception_args_is_lazy_single(exception_args_bits(ptr))
        {
            return None;
        }
        let argument = exception_args_payload_bits(ptr);
        obj_from_bits(argument).as_int()?;
        let class = obj_from_bits(object_class_bits(ptr)).as_ptr()?;
        (exact_builtin_str_slot(class) == Some(ExceptionStrSlot::Base)).then_some(argument)
    }
}

crate::builtins::methods::native_method_table!(
    exception_render_method_bits, publish_exception_render_methods, py, name, [owner], {
        let Some(declaration) = declaring_spec(py, owner) else { return Ok(None); };
    }, {
        crate::NameId::DunderStr => {
            let Some(slot) = declaration.declared_str_slot() else { return Ok(None); };
            Some(builtin_func_bits(py,
                NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, owner, crate::NameId::DunderStr)
                    .with_text_signature("($self, /)"), string_slot_address(slot), 1))
        },
        crate::NameId::DunderRepr => {
            let Some(slot) = declaration.declared_repr_slot() else { return Ok(None); };
            let callable = match slot {
                ExceptionReprSlot::Base => fn_ref!(exception_repr),
                ExceptionReprSlot::Group => fn_ref!(exception_group_repr),
            };
            Some(builtin_func_bits(py,
                NativeCallableSpec::declared(NativeCallableKind::WrapperDescriptor, owner, crate::NameId::DunderRepr)
                    .with_text_signature("($self, /)"), callable, 1))
        },
    }
);

macro_rules! managed_string_slots {
    ($($name:ident => $slot:ident),* $(,)?) => {
        fn string_slot_address(slot: ExceptionStrSlot) -> crate::builtins::functions::RuntimeCallableRef {
            match slot { $(ExceptionStrSlot::$slot => fn_ref!($name),)* }
        }
        $(pub(crate) extern "C" fn $name(__context: u64, object: u64) -> u64 {
 let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

            crate::with_attached_entry_nopanic!(__attached_py, py, {
                invoke(py, object, RenderSlot::Str(ExceptionStrSlot::$slot))
            })
        })*
    };
}

managed_string_slots! {
    exception_str => Base,
    group_str => Group,
    key_error_str => KeyError,
    syntax_str => Syntax,
    import_str => Import,
    os_str => OSError,
    unicode_decode_str => UnicodeDecode,
    unicode_encode_str => UnicodeEncode,
    unicode_translate_str => UnicodeTranslate,
}

pub(crate) extern "C" fn exception_repr(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };

    crate::with_attached_entry_nopanic!(__attached_py, py, {
        invoke(py, object, RenderSlot::Repr(ExceptionReprSlot::Base))
    })
}

pub(crate) extern "C" fn exception_group_repr(__context: u64, object: u64) -> u64 {
    let __attached_py = unsafe { crate::PyToken::from_attached_context(__context) };
    crate::with_attached_entry_nopanic!(__attached_py, py, {
        invoke(py, object, RenderSlot::Repr(ExceptionReprSlot::Group))
    })
}

/// `str(object)` for an exception whose class resolves `__str__` to a builtin
/// exception's own slot: the renderer runs directly, as CPython calls the
/// type's `tp_str`, with no bound method and no generic call. `Ok(None)` when
/// `object` is not an exception or a class in its MRO overrides `__str__`;
/// the caller then takes the general special-method path.
pub(crate) fn builtin_exception_str(py: &PyToken<'_>, object: u64) -> Result<Option<u64>, ()> {
    if ExceptionStorage::for_exception(py, object).is_none() {
        return Ok(None);
    }
    let class = crate::type_of_bits(py, object);
    let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
        return Ok(None);
    };
    // An exact builtin exception class is immutable, and so is every builtin
    // in its MRO: its `__str__` is the schema's effective slot. No lookup.
    if let Some(slot) = exact_builtin_str_slot(class_ptr) {
        return Ok(Some(invoke(py, object, RenderSlot::Str(slot))));
    }
    let name = crate::NameId::DunderStr.bits(py);
    let Some(resolved) =
        (unsafe { crate::builtins::attr::class_attr_lookup_raw_mro(py, class_ptr, name) })?
    else {
        return Ok(None);
    };
    let mro = unsafe { crate::builtins::type_ops::class_mro_view(py, class_ptr) };
    for &ancestor in mro.iter() {
        let Some(slot) = declaring_spec(py, ancestor).and_then(|spec| spec.declared_str_slot())
        else {
            continue;
        };
        // The first builtin declarer in the MRO owns the slot; any earlier
        // `__str__` (a Python override) resolves to a different descriptor.
        let canonical = exception_render_method_bits(py, ancestor, crate::NameId::DunderStr)?;
        if canonical != Some(resolved) {
            return Ok(None);
        }
        return Ok(Some(invoke(py, object, RenderSlot::Str(slot))));
    }
    Ok(None)
}

enum RenderSlot {
    Str(ExceptionStrSlot),
    Repr(ExceptionReprSlot),
}

fn invoke(py: &PyToken<'_>, object: u64, slot: RenderSlot) -> u64 {
    let Some(storage) = ExceptionStorage::for_exception(py, object) else {
        if !exception_pending(py) {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "exception rendering slot requires a compatible exception instance",
            );
        }
        return MoltObject::none().bits();
    };
    let _receiver = ExceptionValue::pin(py, object);
    let result = match storage {
        ExceptionStorage::Managed(_) => {
            let context = ManagedRender(py);
            match slot {
                RenderSlot::Str(slot) => render_exception_str(&context, object, slot),
                RenderSlot::Repr(ExceptionReprSlot::Base) => {
                    render_exception_repr(&context, object)
                }
                RenderSlot::Repr(ExceptionReprSlot::Group) => {
                    render_exception_group_repr(&context, object)
                }
            }
        }
        ExceptionStorage::Native(pointer) => unsafe {
            // Physical C storage already owns a complete adapter. This is a
            // borrowed native pointer, never projection of a managed isolate.
            let value = match slot {
                RenderSlot::Str(slot) => {
                    molt_cpython_abi::api::errors::render_native_exception_str(pointer, slot)
                }
                RenderSlot::Repr(ExceptionReprSlot::Base) => {
                    molt_cpython_abi::api::errors::molt_native_exception_repr(pointer)
                }
                RenderSlot::Repr(ExceptionReprSlot::Group) => {
                    molt_cpython_abi::api::errors::molt_native_exception_group_repr(pointer)
                }
            };
            if value.is_null() {
                crate::cpython_abi_hooks::propagate_native_failure(
                    py,
                    "native exception rendering",
                );
                None
            } else {
                storage::native_owned_value(py, value)
            }
        },
    };
    result.map_or(MoltObject::none().bits(), ExceptionValue::into_bits)
}

struct ManagedRender<'a, 'py>(&'a PyToken<'py>);

impl ManagedRender<'_, '_> {
    /// Typed fields can retain genuine C values after exception-view commit.
    /// The snapshot owns their wrappers; reading their physical pointer never
    /// projects a managed value or acquires process-static C ownership.
    fn native(value: u64) -> Option<*mut molt_cpython_abi::abi_types::PyObject> {
        let pointer = obj_from_bits(value).as_ptr()?;
        (unsafe { object_type_id(pointer) } == crate::TYPE_ID_FOREIGN).then(|| {
            std::ptr::with_exposed_provenance_mut(unsafe {
                crate::object::foreign::foreign_ptr_from_obj(pointer)
            })
        })
    }

    fn invalid<T>(&self) -> Option<T> {
        if !exception_pending(self.0) {
            raise_exception::<()>(
                self.0,
                BuiltinExc::SystemError,
                "bad argument to internal function",
            );
        }
        None
    }
}

impl<'a, 'py> ExceptionRenderContext for ManagedRender<'a, 'py> {
    type Object = u64;
    type Owned = ExceptionValue<'a, 'py>;

    fn borrow(value: &Self::Owned) -> u64 {
        value.bits()
    }
    fn none(&self) -> u64 {
        MoltObject::none().bits()
    }
    fn retain(&self, value: u64) -> Self::Owned {
        ExceptionValue::pin(self.0, value)
    }

    fn capture(
        &self,
        object: u64,
        required: Option<ExceptionLayoutKind>,
        capture_args: bool,
        fields: &[ExceptionTypedField],
    ) -> Option<ExceptionRenderSnapshot<Self::Owned>> {
        let pointer = obj_from_bits(object).as_ptr()?;
        if unsafe { object_type_id(pointer) } != TYPE_ID_EXCEPTION {
            return self.invalid();
        }
        let layout = unsafe { exception_layout_kind(pointer) };
        if required.is_some_and(|required| required != layout) {
            raise_exception::<()>(
                self.0,
                BuiltinExc::TypeError,
                "exception rendering slot requires a compatible exception instance",
            );
            return None;
        }
        let args = if capture_args {
            let raw = unsafe { exception_args_bits(pointer) };
            if exception_args_is_lazy_single(raw) {
                let value = unsafe { exception_args_payload_bits(pointer) };
                ExceptionRenderArgs::Single(self.retain(value))
            } else if raw == 0 || obj_from_bits(raw).is_none() {
                ExceptionRenderArgs::Empty
            } else {
                ExceptionRenderArgs::Tuple(self.retain(raw))
            }
        } else {
            ExceptionRenderArgs::Empty
        };
        let mut snapshot = ExceptionRenderSnapshot {
            args,
            fields: std::array::from_fn(|_| None),
            class: self.retain(unsafe { object_class_bits(pointer) }),
            layout,
            start: 0,
            end: 0,
            unicode_object_present: false,
        };
        for (index, policy) in layout.field_policies().iter().enumerate() {
            if policy.storage != ExceptionFieldStorage::PySsize && fields.contains(&policy.field) {
                let raw = unsafe { exception_typed_field_raw_bits(pointer, policy.field) }
                    .expect("schema object field must have managed storage");
                if !exception_field_is_missing(raw) {
                    snapshot.fields[index] = Some(self.retain(raw));
                }
            }
        }
        if layout == ExceptionLayoutKind::Unicode {
            snapshot.start = unsafe {
                exception_typed_field_raw_bits(pointer, ExceptionTypedField::UnicodeStart)
            }? as isize;
            snapshot.end = unsafe {
                exception_typed_field_raw_bits(pointer, ExceptionTypedField::UnicodeEnd)
            }? as isize;
            snapshot.unicode_object_present = !exception_field_is_missing(unsafe {
                exception_typed_field_raw_bits(pointer, ExceptionTypedField::UnicodeObject)
            }?);
        }
        Some(snapshot)
    }

    fn string_from_bytes(&self, bytes: &[u8]) -> Option<Self::Owned> {
        let pointer = alloc_string(self.0, bytes);
        if pointer.is_null() {
            return None;
        }
        Some(ExceptionValue::adopt(
            self.0,
            MoltObject::from_ptr(pointer).bits(),
        ))
    }

    fn render(&self, value: Option<u64>, repr: bool) -> Option<Self::Owned> {
        let Some(value) = value else {
            return self.string_from_bytes(b"<NULL>");
        };
        let result = ExceptionValue::adopt(
            self.0,
            if repr {
                molt_repr_from_obj_attached_body(self.0, value)
            } else {
                molt_str_from_obj_attached_body(self.0, value)
            },
        );
        if exception_pending(self.0) {
            None
        } else {
            Some(result)
        }
    }

    fn string_bytes(&self, value: u64) -> Option<Vec<u8>> {
        crate::object::ops_format::string_obj_bytes(obj_from_bits(value)).or_else(|| self.invalid())
    }

    fn is_string(&self, value: u64, exact: bool) -> bool {
        if let Some(native) = Self::native(value) {
            return unsafe {
                if exact {
                    molt_cpython_abi::api::strings::PyUnicode_CheckExact(native) != 0
                } else {
                    molt_cpython_abi::api::strings::PyUnicode_Check(native) != 0
                }
            };
        }
        let class = type_of_bits(self.0, value);
        let string = builtin_classes(self.0).str;
        if exact {
            class == string
        } else {
            issubclass_bits(class, string)
        }
    }

    fn type_short_name(&self, class: u64) -> Option<Vec<u8>> {
        let bytes = crate::object::ops_format::format_class_name_bytes(class);
        let start = bytes
            .iter()
            .rposition(|&byte| byte == b'.')
            .map_or(0, |index| index + 1);
        Some(bytes[start..].to_vec())
    }

    fn tuple_len(&self, value: Option<u64>) -> Option<usize> {
        if let Some(value) = value
            && Self::native(value).is_some()
        {
            // GroupExceptions admits native tuples. Read the physical root
            // length through its existing owner, bypassing subtype __len__.
            return crate::object::tuple_storage::TupleStorage::from_bits(self.0, value)
                .and_then(|tuple| tuple.len())
                .or_else(|| self.invalid());
        }
        value
            .and_then(|value| obj_from_bits(value).as_ptr())
            .and_then(|pointer| unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(pointer, |items| items.len())
            })
            .or_else(|| self.invalid())
    }

    fn tuple_item(&self, value: u64, index: usize) -> Option<u64> {
        // Only base args use this borrowed-item read. Their publication and C
        // snapshot commit require managed tuple storage; typed group children
        // use tuple_len and never expose a borrowed native item as runtime bits.
        obj_from_bits(value)
            .as_ptr()
            .and_then(|pointer| unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(pointer, |items| {
                    items.get(index).copied()
                })
            })
            .flatten()
            .or_else(|| self.invalid())
    }

    fn is_list(&self, value: u64) -> bool {
        crate::object::list_storage::ListStorage::from_bits(self.0, value).is_some()
    }

    fn tuple_as_list(&self, value: u64) -> Option<Self::Owned> {
        let list = unsafe { crate::object::ops::list_from_iter_bits(self.0, value) }?;
        Some(ExceptionValue::adopt(self.0, list))
    }

    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)] // C long differs on LLP64 and wasm32.
    fn syntax_line(&self, value: u64) -> Option<i64> {
        if let Some(native) = Self::native(value) {
            use molt_cpython_abi::api::{errors, numbers};
            if unsafe { numbers::PyLong_CheckExact(native) } == 0 {
                return None;
            }
            let mut overflow = 0;
            let line = unsafe { numbers::PyLong_AsLongAndOverflow(native, &raw mut overflow) };
            if !unsafe { errors::PyErr_Occurred() }.is_null() {
                crate::cpython_abi_hooks::propagate_native_failure(self.0, "exception line number");
                return None;
            }
            return Some(line as i64);
        }
        if type_of_bits(self.0, value) != builtin_classes(self.0).int {
            return None;
        }
        // Match PyLong_AsLongAndOverflow, including LLP64's 32-bit C long.
        Some(
            to_i64(obj_from_bits(value))
                .and_then(|number| libc::c_long::try_from(number).ok())
                .map_or(-1, |number| number as i64),
        )
    }

    fn unicode_unit(
        &self,
        value: Option<u64>,
        index: Option<usize>,
        decode: bool,
    ) -> Option<Option<u32>> {
        if decode {
            if let Some(native) = value.and_then(Self::native) {
                let mut data = std::ptr::null_mut();
                let mut len = 0;
                if unsafe {
                    molt_cpython_abi::api::strings::PyBytes_AsStringAndSize(
                        native,
                        &raw mut data,
                        &raw mut len,
                    )
                } != 0
                {
                    crate::cpython_abi_hooks::propagate_native_failure(
                        self.0,
                        "exception byte input",
                    );
                    return None;
                }
                return Some(
                    index
                        .filter(|&index| index < len as usize)
                        .map(|index| u32::from(unsafe { *data.cast::<u8>().add(index) })),
                );
            }
            let bytes = value
                .and_then(|value| obj_from_bits(value).as_ptr())
                .filter(|&pointer| unsafe { object_type_id(pointer) } == crate::TYPE_ID_BYTES)
                .and_then(|pointer| unsafe { bytes_like_slice(pointer) });
            let Some(bytes) = bytes else {
                let name = value.map_or_else(
                    || "object".to_owned(),
                    |value| type_name(self.0, obj_from_bits(value)).into_owned(),
                );
                raise_exception::<()>(
                    self.0,
                    BuiltinExc::TypeError,
                    &format!("expected bytes, {name:.200} found"),
                );
                return None;
            };
            Some(
                index
                    .and_then(|index| bytes.get(index).copied())
                    .map(u32::from),
            )
        } else {
            let Some(value) = value else {
                return self.invalid();
            };
            unsafe {
                crate::object::ops_format::with_string_bytes(obj_from_bits(value), |bytes| {
                    index.and_then(|index| {
                        molt_obj_model::text_storage::code_points(bytes).nth(index)
                    })
                })
            }
            .or_else(|| self.invalid())
        }
    }
}

#[cfg(test)]
#[path = "rendering_tests.rs"]
pub(crate) mod tests;

/// The `__str__` slot an exact instance of `kind` renders through: its own
/// declaration or the nearest declaring base. Builtin exception classes are
/// immutable, so this is a fixed fact of the schema, computed once per kind.
fn effective_str_slot(kind: BuiltinExc) -> molt_obj_model::ExceptionStrSlot {
    // Indexed by code, which is the discriminant; size by the largest one.
    const SIZE: usize = {
        let mut largest = 0;
        let mut index = 0;
        while index < BuiltinExc::COUNT {
            let code = BuiltinExc::ALL[index] as usize;
            if code > largest {
                largest = code;
            }
            index += 1;
        }
        largest + 1
    };
    static SLOTS: std::sync::LazyLock<[molt_obj_model::ExceptionStrSlot; SIZE]> =
        std::sync::LazyLock::new(|| {
            let mut slots = [molt_obj_model::ExceptionStrSlot::Base; SIZE];
            for kind in BuiltinExc::ALL {
                slots[kind as usize] = kind.spec().effective_render_slots().0;
            }
            slots
        });
    SLOTS[kind as usize]
}
