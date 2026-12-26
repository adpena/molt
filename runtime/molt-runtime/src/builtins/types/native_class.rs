//! The namespace of a native class as a table. A family of classes gives one
//! table of rows. Each row names an entry, the classes that have it and the
//! first Python version that has it.
use super::native_descriptors::{AttributeCallbacks, NativeDescriptorFlavor, publish_attribute};
use super::{
    NativeDescriptorSelector, RuntimeClassMethodSpec, configure_runtime_class_methods,
    set_class_method,
};
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::functions::native_callable::{NativeCallableKind as Kind, NativeCallableSpec};
use crate::builtins::methods::builtin_variadic_func_bits;
use crate::object::class_storage::{ClassDeclaration, class_declare};
use crate::object::ops_sys::runtime_target_minor;
use crate::*;
use molt_runtime_core::ProtectedRuntimeValue as Owned;

/// One entry of a class namespace.
#[derive(Clone, Copy)]
pub(crate) enum Entry {
    Field(Field),
    Method(NameId, Kind, RuntimeCallableRef, u64, Option<&'static str>),
    /// A callable that reads its own argument tuple and keywords.
    Variadic(NameId, Kind, RuntimeCallableRef),
    Text(NameId, &'static str),
    Names(NameId, &'static [NameId]),
    Unhashable,
    /// The instances hold no reference, so CPython does not track them.
    Untracked,
}

/// A `PyMemberDef` or a `PyGetSetDef`. Its getter reads `operation`.
#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub(crate) name: NameId,
    pub(crate) flavor: NativeDescriptorFlavor,
    pub(crate) operation: NativeDescriptorSelector,
    pub(crate) doc: Option<&'static str>,
    pub(crate) callbacks: AttributeCallbacks,
}

/// `entry` belongs to `classes` from CPython 3.`since` on. A later row replaces
/// an earlier one of the same name.
pub(crate) struct Row<C: 'static> {
    since: i64,
    classes: &'static [C],
    entry: Entry,
}
pub(crate) const fn row<C>(since: i64, classes: &'static [C], entry: Entry) -> Row<C> {
    Row {
        since,
        classes,
        entry,
    }
}
pub(crate) const fn slot(name: NameId, callable: RuntimeCallableRef, arity: u64) -> Entry {
    Entry::Method(name, Kind::WrapperDescriptor, callable, arity, None)
}
pub(crate) const fn method(name: NameId, callable: RuntimeCallableRef, arity: u64) -> Entry {
    Entry::Method(name, Kind::MethodDescriptor, callable, arity, None)
}

/// Fill the namespace of `class` from the table of its family.
pub(crate) fn install<C: PartialEq>(
    py: &PyToken<'_>,
    class: C,
    surface: &[Row<C>],
    owner: u64,
    dict: *mut u8,
) -> bool {
    let minor = runtime_target_minor(py);
    surface
        .iter()
        .filter(|row| row.since <= minor && row.classes.contains(&class))
        .all(|row| row.entry.install(py, owner, dict))
}

impl Entry {
    fn install(self, py: &PyToken<'_>, owner: u64, dict: *mut u8) -> bool {
        let store = |name, value| {
            owned(py, value).is_some_and(|value| set_class_method(py, dict, name, value.bits()))
        };
        match self {
            Self::Field(field) => publish_attribute(
                py,
                owner,
                dict,
                field.name,
                field.flavor,
                field.operation,
                field.doc,
                field.callbacks,
            ),
            Self::Method(name, kind, callable, arity, doc) => configure_runtime_class_methods(
                py,
                owner,
                dict,
                &[RuntimeClassMethodSpec::fixed(name, kind, callable, arity).with_doc(doc)],
            ),
            Self::Variadic(name, kind, callable) => {
                let spec = if kind == Kind::Constructor {
                    NativeCallableSpec::constructor(owner)
                } else {
                    NativeCallableSpec::declared(kind, owner, name)
                };
                let function = builtin_variadic_func_bits(py, spec, callable);
                set_class_method(py, dict, name, function)
            }
            Self::Text(name, value) => store(name, text(py, value)),
            Self::Names(name, values) => {
                let values: Vec<u64> = values.iter().map(|value| value.bits(py)).collect();
                store(name, tuple(py, &values))
            }
            Self::Unhashable => unsafe {
                dict_set_in_place(py, dict, NameId::DunderHash.bits(py), none())
            },
            Self::Untracked => {
                let class = obj_from_bits(owner).as_ptr().expect("a new class");
                unsafe { class_declare(class, ClassDeclaration::UntrackedInstances) };
                true
            }
        }
    }
}

pub(crate) fn none() -> u64 {
    MoltObject::none().bits()
}
pub(crate) fn retain(py: &PyToken<'_>, bits: u64) -> u64 {
    inc_ref_bits(py, bits);
    bits
}
pub(crate) fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> Option<Owned<'a>> {
    let value = unsafe { Owned::from_owned_bits(py.core_token(), bits) };
    (!exception_pending(py)).then_some(value)
}
pub(crate) fn allocated(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        none()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}
pub(crate) fn text(py: &PyToken<'_>, value: &str) -> u64 {
    if exception_pending(py) {
        return none();
    }
    allocated(alloc_string(py, value.as_bytes()))
}
pub(crate) fn tuple(py: &PyToken<'_>, values: &[u64]) -> u64 {
    if exception_pending(py) {
        return none();
    }
    allocated(alloc_tuple(py, values))
}
pub(crate) fn type_error<T: crate::builtins::exceptions::ExceptionSentinel>(
    py: &PyToken<'_>,
    message: &str,
) -> T {
    raise_exception(py, BuiltinExc::TypeError, message)
}
pub(crate) fn is_string(value: u64) -> bool {
    obj_from_bits(value)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
}
pub(crate) fn get<'a>(py: &'a PyToken<'_>, value: u64, name: NameId) -> Option<Owned<'a>> {
    let key = name.bits(py);
    if key == 0 {
        return None;
    }
    owned(
        py,
        crate::molt_getattr_builtin_attached_body(py, value, key, crate::missing_bits(py)),
    )
}
