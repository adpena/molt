//! Members of a native class that its pinned module describes
//! (`docs/design/foundation/import_native_class_binding.md`).
//!
//! The class is complete when it is created: its constants are generated, and
//! each Python function is a real function object without its body. A read of
//! the class therefore runs no module. A call runs the pinned module, whose
//! class statement moves the compiled body into the same function object.

use super::*;
use crate::builtins::exceptions::ExceptionValue;
use crate::builtins::functions::{CallableIdentity, RuntimeCallableRef};
use crate::intrinsics::pinned_class_members_generated::PINNED_CLASS_MEMBERS;
use crate::intrinsics::public_objects::{
    PinnedClassMembers, PinnedFunction, PinnedFunctionKind, PinnedStatement,
};
use crate::intrinsics::public_objects_generated::{PublicObjectId, PublicSignatureSpec};
use crate::object::function_metadata::FunctionMetadataField as Field;
use crate::ptr_from_bits;
use molt_runtime_core::{RuntimeCallable, RuntimeRoot};

fn owned_text(py: &PyToken<'_>, text: &str) -> Option<u64> {
    let ptr = alloc_string(py, text.as_bytes());
    (!ptr.is_null()).then(|| MoltObject::from_ptr(ptr).bits())
}

/// The functions that still wait for their body, by qualified name. Each class
/// statement takes its own; the last one releases the dictionary.
fn waiting_functions(py: &PyToken<'_>) -> Option<*mut u8> {
    let bits = init_atomic_bits(py, &types_state(py).pinned_functions, || {
        let ptr = alloc_dict_with_pairs(py, &[]);
        if ptr.is_null() {
            0
        } else {
            MoltObject::from_ptr(ptr).bits()
        }
    });
    obj_from_bits(bits).as_ptr().filter(|_| bits != 0)
}

/// The dictionary above, or `None` when no function waits.
fn still_waiting(py: &PyToken<'_>) -> Option<*mut u8> {
    let bits = types_state(py)
        .pinned_functions
        .load(std::sync::atomic::Ordering::Acquire);
    obj_from_bits(bits).as_ptr().filter(|_| bits != 0)
}

/// Store the pinned constants and functions on a new native class. `natives`
/// has the bodies of the runtime.
pub(super) fn publish_pinned_members(
    py: &PyToken<'_>,
    class: PublicObjectId,
    dict_ptr: *mut u8,
    natives: &[NativeBody],
) -> bool {
    let minor = crate::object::ops_sys::runtime_target_minor(py);
    let Some((members, release, statement)) = PINNED_CLASS_MEMBERS
        .iter()
        .find(|row| row.class == class)
        .and_then(|members| {
            let (index, statement) = members
                .statements
                .iter()
                .enumerate()
                .find(|(_, statement)| i64::from(statement.minor) == minor)?;
            Some((members, 1u8 << index, statement))
        })
    else {
        raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "a native class has no pinned members for this Python version",
        );
        return false;
    };
    for &(releases, name, value) in members.constants {
        if releases & release == 0 {
            continue;
        }
        let Some(bits) = value.map_or(Some(MoltObject::none().bits()), |text| owned_text(py, text))
        else {
            return false;
        };
        let published = set_class_method(py, dict_ptr, name, bits);
        dec_ref_bits(py, bits);
        if !published {
            return false;
        }
    }
    (minor < 13 || publish_statement_facts(py, dict_ptr, statement))
        && members
            .functions
            .iter()
            .filter(|function| function.releases & release != 0)
            .all(|function| publish_function(py, members, dict_ptr, function, natives).is_some())
}

fn publish_statement_facts(
    py: &PyToken<'_>,
    dict_ptr: *mut u8,
    statement: &PinnedStatement,
) -> bool {
    let mut names = Vec::with_capacity(statement.static_attributes.len());
    for name in statement.static_attributes {
        let Some(bits) = owned_text(py, name) else {
            break;
        };
        names.push(bits);
    }
    let tuple = if names.len() == statement.static_attributes.len() {
        alloc_tuple(py, &names)
    } else {
        std::ptr::null_mut()
    };
    for bits in names {
        dec_ref_bits(py, bits);
    }
    if tuple.is_null() {
        return false;
    }
    let tuple = MoltObject::from_ptr(tuple).bits();
    let published = set_class_method(py, dict_ptr, crate::NameId::DunderStaticAttributes, tuple)
        && set_class_method(
            py,
            dict_ptr,
            crate::NameId::DunderFirstlineno,
            MoltObject::from_int(i64::from(statement.first_line)).bits(),
        );
    dec_ref_bits(py, tuple);
    published
}

/// A member of a native class whose body the runtime has.
pub(super) struct NativeBody {
    pub(super) name: crate::NameId,
    pub(super) body: RuntimeCallableRef,
    pub(super) signature: PublicSignatureSpec,
    /// The second accessor of a property.
    pub(super) setter: Option<(RuntimeCallableRef, PublicSignatureSpec)>,
}

impl NativeBody {
    pub(super) const fn new(
        name: crate::NameId,
        body: RuntimeCallableRef,
        signature: PublicSignatureSpec,
    ) -> Self {
        Self {
            name,
            body,
            signature,
            setter: None,
        }
    }
}

/// The signature of a function that takes `names` and has no defaults.
pub(super) const fn positional(names: &'static [&'static [u8]]) -> PublicSignatureSpec {
    PublicSignatureSpec {
        arity: names.len() as u64,
        positional: names,
        posonly: 0,
        vararg: false,
        varkw: false,
        defaults: &[],
        kwonly: &[],
        kwdefaults: &[],
    }
}

/// Give the new `function` the public facts of `row`. The caller keeps it.
fn name_function(
    py: &PyToken<'_>,
    members: &PinnedClassMembers,
    row: &PinnedFunction,
    doc: Option<&str>,
    function: *mut u8,
) -> Option<()> {
    let qualname = match row.shared {
        Some(function) => function.owned_bits(py)?,
        None => owned_text(py, &format!("{}.{}", members.qualname, row.name.as_str()))?,
    };
    for (field, value) in [
        (Field::Name, row.shared.unwrap_or(row.name).owned_bits(py)?),
        (Field::QualName, qualname),
        (
            Field::Doc,
            match doc {
                Some(text) => owned_text(py, text)?,
                None => MoltObject::none().bits(),
            },
        ),
        (
            Field::Module,
            members.class.identity().module.owned_bits(py)?,
        ),
    ] {
        drop(unsafe { field.replace_deferred(py, function, value) });
        dec_ref_bits(py, value);
    }
    Some(())
}

/// A named function with a native body, and its owner.
fn native_function<'a, 'py>(
    py: &'a PyToken<'py>,
    members: &PinnedClassMembers,
    row: &PinnedFunction,
    doc: Option<&str>,
    (body, signature): (RuntimeCallableRef, PublicSignatureSpec),
) -> Option<ExceptionValue<'a, 'py>> {
    let function = ExceptionValue::adopt(
        py,
        crate::builtins::methods::alloc_python_function(py, body, signature),
    );
    let ptr = obj_from_bits(function.bits()).as_ptr()?;
    name_function(py, members, row, doc, ptr)?;
    Some(function)
}

/// A named function whose body the pinned module still has. A call of it runs
/// that module (`members.entry`).
fn waiting_function<'a, 'py>(
    py: &'a PyToken<'py>,
    members: &PinnedClassMembers,
    row: &PinnedFunction,
) -> Option<ExceptionValue<'a, 'py>> {
    let function = ExceptionValue::adopt(
        py,
        crate::builtins::methods::alloc_variadic_function(py, (members.entry)()),
    );
    let ptr = obj_from_bits(function.bits()).as_ptr()?;
    name_function(py, members, row, row.doc, ptr)?;
    let qualname = unsafe { Field::QualName.load(ptr) }?;
    unsafe {
        crate::function_set_closure_bits(
            py,
            ptr,
            qualname,
            crate::FunctionCallAbi::OpaqueContextFirst,
        );
        crate::call::bind::refresh_function_requires_binder_flag(py, ptr);
        dict_set_in_place(py, waiting_functions(py)?, qualname, function.bits()).then_some(function)
    }
}

/// The function object inside a class member, or none for any other value.
fn member_function(member: u64) -> Option<*mut u8> {
    let ptr = obj_from_bits(member).as_ptr()?;
    let function = unsafe {
        match object_type_id(ptr) {
            crate::TYPE_ID_CLASSMETHOD => crate::classmethod_func_bits(ptr),
            crate::TYPE_ID_STATICMETHOD => crate::staticmethod_func_bits(ptr),
            _ => member,
        }
    };
    obj_from_bits(function)
        .as_ptr()
        .filter(|ptr| unsafe { object_type_id(*ptr) == crate::TYPE_ID_FUNCTION })
}

/// Publish one function of the class body.
fn publish_function(
    py: &PyToken<'_>,
    members: &PinnedClassMembers,
    dict_ptr: *mut u8,
    row: &PinnedFunction,
    natives: &[NativeBody],
) -> Option<()> {
    let native = if row.native {
        let Some(native) = natives.iter().find(|native| native.name == row.name) else {
            return raise_exception::<Option<()>>(
                py,
                BuiltinExc::SystemError,
                "a native class does not have a member its row declares",
            );
        };
        Some(native)
    } else {
        None
    };
    let function = match native {
        Some(native) => {
            native_function(py, members, row, row.doc, (native.body, native.signature))?
        }
        None => waiting_function(py, members, row)?,
    };
    let member = match row.kind {
        PinnedFunctionKind::ClassMethod => ExceptionValue::adopt(
            py,
            crate::molt_classmethod_new_attached_body(py, function.bits()),
        ),
        PinnedFunctionKind::StaticMethod => ExceptionValue::adopt(
            py,
            crate::molt_staticmethod_new_attached_body(py, function.bits()),
        ),
        PinnedFunctionKind::Property => {
            let none = MoltObject::none().bits();
            let setter = match native.and_then(|native| native.setter) {
                Some(setter) => Some(native_function(py, members, row, None, setter)?),
                None => None,
            };
            let ptr = alloc_property_obj(
                py,
                function.bits(),
                setter.as_ref().map_or(none, ExceptionValue::bits),
                none,
            );
            if ptr.is_null() {
                return None;
            }
            let property = ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits());
            if let Some(text) = row.doc {
                let doc = ExceptionValue::adopt(py, owned_text(py, text)?);
                unsafe {
                    if !crate::object::layout::property_replace_doc_bits(py, ptr, doc.bits()) {
                        return None;
                    }
                    crate::object::layout::property_set_getter_doc(ptr, true);
                }
            }
            property
        }
        PinnedFunctionKind::Function => function,
    };
    (!exception_pending(py) && set_class_method(py, dict_ptr, row.name, member.bits()))
        .then_some(())
}

/// The module that holds the body of `function`, while it waits for it.
fn waiting_root(function: *mut u8) -> Option<RuntimeRoot> {
    let identity = unsafe { CallableIdentity::of_function(function) };
    RuntimeCallable::PINNED_ENTRIES
        .iter()
        .find(|entry| identity.is(entry.key()))
        .and_then(|entry| entry.runtime_roots().first().copied())
}

/// Give `function` its body, before a call or a read of a fact that only the
/// body has (`__code__`, `__globals__`, defaults). Any other function has one.
pub(crate) fn complete_pinned_function(py: &PyToken<'_>, function: *mut u8) -> Result<(), ()> {
    let Some(root) = waiting_root(function) else {
        return Ok(());
    };
    let module = crate::builtins::module_table::ensure_root_owned(py, root).map_err(|_| ())?;
    dec_ref_bits(py, module);
    if waiting_root(function).is_some() {
        raise_exception::<u64>(
            py,
            BuiltinExc::SystemError,
            "a pinned module did not define a function of its native class",
        );
        return Err(());
    }
    Ok(())
}

/// The member of its class that has this qualified name now (borrowed).
fn current_member(py: &PyToken<'_>, qualname: u64) -> Option<u64> {
    let text = crate::string_obj_to_owned(obj_from_bits(qualname))?;
    let (class, name) = text.split_once('.')?;
    let members = PINNED_CLASS_MEMBERS
        .iter()
        .find(|members| members.qualname == class)?;
    let row = members
        .functions
        .iter()
        .find(|row| row.name.as_str() == name)?;
    let class = ExceptionValue::adopt(py, (members.published)(py));
    let class = obj_from_bits(class.bits()).as_ptr()?;
    let dict = obj_from_bits(unsafe { crate::class_dict_bits(class) }).as_ptr()?;
    let member = unsafe { dict_get_in_place(py, dict, row.name.bits(py)) }.ok()??;
    member_function(member).map(|function| MoltObject::from_ptr(function).bits())
}

/// The module's execution guard admits one thread to `bind_pinned_body` and
/// makes each other thread wait for the completed module. A thread that read
/// the waiting entry before that point arrives here after the function left the
/// waiting dictionary; the class then has the function with its body.
fn call_waiting_function(py: &PyToken<'_>, qualname: u64, args: u64, kwargs: u64) -> u64 {
    let none = MoltObject::none().bits();
    let found = match still_waiting(py) {
        Some(waiting) => match unsafe { dict_get_in_place(py, waiting, qualname) } {
            Ok(found) => found,
            Err(()) => return none,
        },
        None => None,
    };
    let Some(function) = found.or_else(|| current_member(py, qualname)) else {
        if exception_pending(py) {
            return none;
        }
        return raise_exception(py, BuiltinExc::SystemError, "an unknown pinned function");
    };
    inc_ref_bits(py, function);
    let _function = crate::PtrDropGuard::preserving(py, ptr_from_bits(function));
    if complete_pinned_function(py, ptr_from_bits(function)).is_err() {
        return none;
    }
    let mut positional = Vec::new();
    crate::builtins::functools::extend_positional_from_call_arg(args, &mut positional);
    unsafe { crate::call::bind::call_bind_capi(py, function, None, &positional, kwargs) }
}

pub(crate) fn molt_importlib_bootstrap_function_attached_body(
    py: &PyToken<'_>,
    qualname: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        call_waiting_function(py, qualname, args, kwargs)
    })
}

pub(crate) fn molt_importlib_bootstrap_external_function_attached_body(
    py: &PyToken<'_>,
    qualname: u64,
    args: u64,
    kwargs: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        call_waiting_function(py, qualname, args, kwargs)
    })
}

/// Take one member of the pinned class body. The class has its data already.
/// A function moves its body into the function object the class has, so a
/// reference taken before the module ran stays the member. When the program
/// runs the module again, no function waits, and the class stays as it is: its
/// functions belong to the first module, whose names `_setup` has bound.
pub(super) fn bind_pinned_body(py: &PyToken<'_>, member: u64) -> Result<(), ()> {
    let (Some(waiting), Some(body)) = (still_waiting(py), member_function(member)) else {
        return Ok(());
    };
    let qualname = unsafe { Field::QualName.load(body) }.ok_or(())?;
    let Some(function) = (unsafe { dict_get_in_place(py, waiting, qualname) })? else {
        return Ok(());
    };
    inc_ref_bits(py, function);
    let _function = crate::PtrDropGuard::preserving(py, ptr_from_bits(function));
    inc_ref_bits(py, qualname);
    unsafe { crate::object::layout::function_take_body(py, ptr_from_bits(function), body) };
    super::source_loader::record_body(py, function)?;
    let removed = unsafe { dict_del_in_place(py, waiting, qualname) };
    dec_ref_bits(py, qualname);
    removed.map_err(|_| ())?;
    if unsafe { crate::dict_len(waiting) } == 0 {
        crate::state::cache::clear_atomic_slots(py, &[&types_state(py).pinned_functions]);
    }
    Ok(())
}

include!("../../attached_exports_generated/builtins/types/pinned_members.rs");
