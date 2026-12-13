use super::*;
use crate::BuiltinExc;

pub(crate) fn molt_importlib_validate_resource_name_attached_body(
    _py: &crate::PyToken<'_>,
    resource_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let resource = match string_arg_from_bits(_py, resource_bits, "resource name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(err) = importlib_validate_resource_name_text(_py, &resource) {
            return err;
        }
        match alloc_str_bits(_py, &resource) {
            Ok(bits) => bits,
            Err(err) => err,
        }
    })
}

pub(crate) fn molt_importlib_resources_normalize_path_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let text_bits = unsafe { call_callable1(_py, builtin_classes(_py).str, path_bits) };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let Some(path) = string_obj_to_owned(obj_from_bits(text_bits)) else {
            if !obj_from_bits(text_bits).is_none() {
                dec_ref_bits(_py, text_bits);
            }
            return raise_exception::<_>(_py, BuiltinExc::TypeError, "path must be str-like");
        };
        if !obj_from_bits(text_bits).is_none() {
            dec_ref_bits(_py, text_bits);
        }
        if let Err(err) = importlib_validate_resource_name_text(_py, &path) {
            return err;
        }
        match alloc_str_bits(_py, &path) {
            Ok(bits) => bits,
            Err(err) => err,
        }
    })
}

pub(crate) fn molt_importlib_resources_only_attached_body(
    _py: &crate::PyToken<'_>,
    iterable_bits: u64,
    default_bits: u64,
    too_long_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let iter_bits = molt_iter_attached_body(_py, iterable_bits);
        let iterator = unsafe {
            molt_runtime_core::OwnedRuntimeValue::from_owned_bits(_py.core_token(), iter_bits)
        };
        if exception_pending(_py) {
            return MoltObject::none().bits();
        }
        let first = match molt_runtime_core::iter_next_owned(_py.core_token(), &iterator) {
            Ok(Some(value)) => value,
            Ok(None) => {
                inc_ref_bits(_py, default_bits);
                return default_bits;
            }
            Err(_) => return MoltObject::none().bits(),
        };
        let second = match molt_runtime_core::iter_next_owned(_py.core_token(), &iterator) {
            Ok(Some(value)) => value,
            Ok(None) => return first.into_bits(),
            Err(_) => return MoltObject::none().bits(),
        };
        if !obj_from_bits(too_long_bits).is_none() {
            // `raise too_long or ValueError(msg)`: the caller's exception
            // object or class is raised as given, never re-spelled by name.
            return crate::molt_raise_attached_body(_py, too_long_bits);
        }
        let first_text = importlib_best_effort_str(_py, first.bits());
        let second_text = importlib_best_effort_str(_py, second.bits());
        drop(first);
        drop(second);
        let message = format!(
            "Expected exactly one item in iterable, but got {:?}, {:?}, and perhaps more.",
            first_text, second_text
        );
        raise_exception::<_>(_py, BuiltinExc::ValueError, &message)
    })
}

pub(crate) fn molt_importlib_resources_reader_resource_path_from_roots_attached_body(
    _py: &crate::PyToken<'_>,
    roots_bits: u64,
    resource_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.resources.reader.resource_path_from_roots",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let roots = match string_sequence_arg_from_bits(_py, roots_bits, "roots") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let resource = match string_arg_from_bits(_py, resource_bits, "resource name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(err) = importlib_validate_resource_name_text(_py, &resource) {
            return err;
        }
        if let Some(candidate) = importlib_resources_first_fs_file_candidate(&roots, &resource) {
            return match alloc_str_bits(_py, &candidate) {
                Ok(bits) => bits,
                Err(err) => err,
            };
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_importlib_resources_reader_open_resource_bytes_from_roots_attached_body(
    _py: &crate::PyToken<'_>,
    roots_bits: u64,
    resource_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.resources.reader.open_resource_bytes_from_roots",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let roots = match string_sequence_arg_from_bits(_py, roots_bits, "roots") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let resource = match string_arg_from_bits(_py, resource_bits, "resource name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(err) = importlib_validate_resource_name_text(_py, &resource) {
            return err;
        }
        if let Some(candidate) = importlib_resources_first_file_candidate(&roots, &resource) {
            let bytes = match importlib_read_file_bytes(_py, &candidate) {
                Ok(value) => value,
                Err(err) => return err,
            };
            let out_ptr = alloc_bytes(_py, &bytes);
            if out_ptr.is_null() {
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            return MoltObject::from_ptr(out_ptr).bits();
        }
        raise_exception::<_>(_py, BuiltinExc::FileNotFoundError, &resource)
    })
}

pub(crate) fn molt_importlib_resources_reader_is_resource_from_roots_attached_body(
    _py: &crate::PyToken<'_>,
    roots_bits: u64,
    resource_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.resources.reader.is_resource_from_roots",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let roots = match string_sequence_arg_from_bits(_py, roots_bits, "roots") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let resource = match string_arg_from_bits(_py, resource_bits, "resource name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if let Err(err) = importlib_validate_resource_name_text(_py, &resource) {
            return err;
        }
        MoltObject::from_bool(importlib_resources_first_file_candidate(&roots, &resource).is_some())
            .bits()
    })
}

pub(crate) fn molt_importlib_resources_reader_contents_from_roots_attached_body(
    _py: &crate::PyToken<'_>,
    roots_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.resources.reader.contents_from_roots",
            "fs.read",
            AuditArgs::None,
            allowed,
        );
        if !allowed {
            return raise_exception::<_>(
                _py,
                BuiltinExc::PermissionError,
                "missing fs.read capability",
            );
        }
        let roots = match string_sequence_arg_from_bits(_py, roots_bits, "roots") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let mut entries: BTreeSet<String> = BTreeSet::new();
        for root in roots {
            let payload = importlib_resources_path_payload(&root);
            for entry in payload.entries {
                entries.insert(entry);
            }
        }
        let out: Vec<String> = entries.into_iter().collect();
        match alloc_string_list_bits(_py, &out) {
            Some(bits) => bits,
            None => crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(),
        }
    })
}

pub(crate) fn molt_importlib_resources_joinpath_attached_body(
    _py: &crate::PyToken<'_>,
    traversable_bits: u64,
    child_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let joinpath_name = crate::NameId::Joinpath.bits(_py);
        let missing = missing_bits(_py);
        let call_bits =
            molt_getattr_builtin_attached_body(_py, traversable_bits, joinpath_name, missing);
        if exception_pending(_py) {
            if !obj_from_bits(call_bits).is_none() {
                dec_ref_bits(_py, call_bits);
            }
            return MoltObject::none().bits();
        }
        if is_missing_bits(_py, call_bits) {
            if !obj_from_bits(call_bits).is_none() {
                dec_ref_bits(_py, call_bits);
            }
            return raise_exception::<_>(
                _py,
                BuiltinExc::AttributeError,
                "traversable has no attribute 'joinpath'",
            );
        }
        let out = unsafe { call_callable1(_py, call_bits, child_bits) };
        if !obj_from_bits(call_bits).is_none() {
            dec_ref_bits(_py, call_bits);
        }
        if exception_pending(_py) {
            if !obj_from_bits(out).is_none() {
                dec_ref_bits(_py, out);
            }
            return MoltObject::none().bits();
        }
        out
    })
}

pub(crate) fn molt_importlib_resources_open_mode_is_text_attached_body(
    _py: &crate::PyToken<'_>,
    mode_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let mode = match string_arg_from_bits(_py, mode_bits, "mode") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        if mode == "r" {
            return MoltObject::from_bool(true).bits();
        }
        if mode == "rb" {
            return MoltObject::from_bool(false).bits();
        }
        raise_exception::<_>(
            _py,
            BuiltinExc::ValueError,
            &format!("Invalid mode value {mode:?}, only 'r' and 'rb' are supported"),
        )
    })
}

pub(crate) fn molt_importlib_resources_package_leaf_name_attached_body(
    _py: &crate::PyToken<'_>,
    package_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let package = match string_arg_from_bits(_py, package_bits, "package") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let leaf = package
            .rsplit_once('.')
            .map(|(_, tail)| tail)
            .unwrap_or(package.as_str());
        let leaf = if leaf.is_empty() {
            package.as_str()
        } else {
            leaf
        };
        match alloc_str_bits(_py, leaf) {
            Ok(bits) => bits,
            Err(err) => err,
        }
    })
}

include!("../../attached_exports_generated/builtins/platform_importlib_resources/legacy.rs");
