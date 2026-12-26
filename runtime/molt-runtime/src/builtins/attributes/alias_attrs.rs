//! Attributes of a generic alias. `list[int]` answers for its own few names and
//! passes every other name on to its origin. CPython: `ga_getattro` and `ga_dir`
//! in Objects/genericaliasobject.c.
use super::*;
use crate::builtins::attr::raise_attr_name_type_error;
use crate::object::ops_sys::runtime_target_at_least;
use molt_codegen_abi::WrapperMemberSelector;
use molt_runtime_core::ProtectedRuntimeValue as Owned;

/// Whether CPython answers for `name` on the alias itself: its `attr_exceptions`
/// and, from 3.13, its `attr_blocked`. A 3.12 alias passes `__bases__` on.
fn own_name(py: &PyToken<'_>, name: NameId) -> bool {
    match name {
        NameId::DunderClass
        | NameId::DunderReduceEx
        | NameId::DunderReduce
        | NameId::DunderCopy
        | NameId::DunderDeepcopy => true,
        NameId::DunderBases => runtime_target_at_least(py, 3, 13),
        name => LISTED_NAMES.contains(&name),
    }
}

/// The own names that a directory of the alias adds, in CPython's order. Every
/// origin has the names `__class__`, `__reduce__` and `__reduce_ex__` too.
const LISTED_NAMES: [NameId; 6] = [
    NameId::DunderOrigin,
    NameId::DunderArgs,
    NameId::DunderUnpacked,
    NameId::DunderParameters,
    NameId::DunderTypingUnpackedTupleArgs,
    NameId::DunderMroEntries,
];

/// The names of a 3.12 directory that the alias does not have.
const OLD_LISTED_NAMES: [NameId; 2] = [NameId::DunderCopy, NameId::DunderDeepcopy];

/// The object that answers for `name` in place of `alias`, or None when the
/// alias answers. A chain of exact aliases ends at its first other origin.
pub(super) unsafe fn answering_origin(py: &PyToken<'_>, alias: *mut u8, name: u64) -> Option<u64> {
    if NameId::from_bits(py, name).is_some_and(|name| own_name(py, name)) {
        return None;
    }
    let exact = builtin_classes(py).generic_alias;
    let mut origin = unsafe { generic_alias_origin_bits(alias) };
    while let Some(pointer) = obj_from_bits(origin).as_ptr()
        && unsafe { object_type_id(pointer) } == TYPE_ID_GENERIC_ALIAS
        && type_of_bits(py, origin) == exact
    {
        origin = unsafe { generic_alias_origin_bits(pointer) };
    }
    Some(origin)
}

/// The default lookup of an alias. `object.__getattribute__` does not enter
/// here: it reads the alias as an ordinary object.
pub(super) unsafe fn alias_attr_lookup(
    py: &PyToken<'_>,
    alias: *mut u8,
    name: u64,
    mode: AttributeLookupMode<'_>,
) -> AttributeLookup {
    unsafe {
        let Some(origin) = answering_origin(py, alias, name) else {
            return attr_lookup_ptr_default_with_mode(py, alias, name, false, mode);
        };
        // The origin is not the receiver of a method call on the alias, so the
        // value comes back bound. A hook of the origin can release the alias.
        let origin = Owned::retain(py.core_token(), origin);
        lookup_attribute_with_mode(py, origin.bits(), name, AttributeLookupMode::Value)
    }
}

/// The value of one member that `types.GenericAlias` declares.
pub(super) unsafe fn alias_member(
    py: &PyToken<'_>,
    alias: *mut u8,
    member: WrapperMemberSelector,
) -> Result<u64, ()> {
    unsafe {
        let unpacked = crate::object::layout::generic_alias_is_unpacked(alias);
        let value = match member {
            WrapperMemberSelector::AliasOrigin => generic_alias_origin_bits(alias),
            WrapperMemberSelector::AliasArguments => generic_alias_args_bits(alias),
            WrapperMemberSelector::AliasParameters => {
                return generic_parameters::alias_parameters(py, alias);
            }
            WrapperMemberSelector::AliasUnpacked => MoltObject::from_bool(unpacked).bits(),
            WrapperMemberSelector::AliasUnpackedTupleArguments => {
                if unpacked && generic_alias_origin_bits(alias) == builtin_classes(py).tuple {
                    generic_alias_args_bits(alias)
                } else {
                    MoltObject::none().bits()
                }
            }
            _ => unreachable!("not a member of a generic alias"),
        };
        inc_ref_bits(py, value);
        Ok(value)
    }
}

/// `GenericAlias.__getattribute__(name)`.
pub(crate) extern "C" fn generic_alias_getattribute(context: u64, alias: u64, name: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(pointer) = obj_from_bits(alias).as_ptr() else {
            return MoltObject::none().bits();
        };
        if !obj_from_bits(name)
            .as_ptr()
            .is_some_and(|name| unsafe { object_type_id(name) } == TYPE_ID_STRING)
        {
            return raise_attr_name_type_error(py, name);
        }
        match unsafe { alias_attr_lookup(py, pointer, name, AttributeLookupMode::Value) } {
            AttributeLookup::Found(value) => return value,
            AttributeLookup::Missing => unsafe {
                raise_attribute_miss(py, alias, name);
            },
            AttributeLookup::Error => {}
        }
        MoltObject::none().bits()
    })
}

/// `GenericAlias.__dir__()`: the directory of the origin, then the names of the
/// alias that the origin does not have.
pub(crate) extern "C" fn generic_alias_dir(context: u64, alias: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let none = MoltObject::none().bits();
        let Some(pointer) = obj_from_bits(alias).as_ptr() else {
            return none;
        };
        let own = |bits| unsafe { Owned::from_owned_bits(py.core_token(), bits) };
        let origin = Owned::retain(py.core_token(), unsafe {
            generic_alias_origin_bits(pointer)
        });
        let names = own(crate::object::ops_builtins::molt_dir_builtin_attached_body(
            py,
            origin.bits(),
        ));
        if exception_pending(py) {
            return none;
        }
        let old: &[NameId] = if runtime_target_at_least(py, 3, 13) {
            &[]
        } else {
            &OLD_LISTED_NAMES
        };
        for name in LISTED_NAMES.iter().chain(old) {
            let name = name.bits(py);
            let present = molt_contains_attached_body(py, names.bits(), name);
            if exception_pending(py) {
                return none;
            }
            if !is_truthy(py, obj_from_bits(present))
                && !crate::object::ops_list::list_append(
                    py,
                    names.bits(),
                    name,
                    std::ptr::null_mut(),
                )
            {
                return none;
            }
        }
        let result = names.bits();
        inc_ref_bits(py, result);
        result
    })
}
