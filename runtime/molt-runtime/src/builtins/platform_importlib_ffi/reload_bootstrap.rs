use super::*;
use crate::BuiltinExc;

/// The Python facade owns reload discovery/reentry; this is only _exec.
pub(crate) fn molt_importlib_reload_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: u64,
    spec_bits: u64,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let name = match string_arg_from_bits(py, name_bits, "name") {
            Ok(name) => name,
            Err(error) => return error,
        };
        let dictionary = match importlib_runtime_modules_bits(py) {
            Ok(bits) => bits,
            Err(error) => return error,
        };
        let result = importlib_spec_execution_transaction(
            py,
            &name,
            name_bits,
            spec_bits,
            crate::ptr_from_bits(dictionary),
            ImportlibSpecExecutionOptions {
                target: ImportlibSpecTarget::Exact(module_bits),
                allow_load_module_fallback: true,
            },
        );
        molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, dictionary));
        result.unwrap_or_else(|error| error)
    })
}

pub(crate) fn molt_importlib_bootstrap_payload_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload = importlib_bootstrap_payload(_py, &search_paths, module_file);
        let resolved_paths_bits = match alloc_string_list_bits(_py, &payload.resolved_search_paths)
        {
            Some(bits) => bits,
            None => return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(),
        };
        let pythonpath_bits = match alloc_string_list_bits(_py, &payload.pythonpath_entries) {
            Some(bits) => bits,
            None => {
                dec_ref_bits(_py, resolved_paths_bits);
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
        };
        let module_roots_bits = match alloc_string_list_bits(_py, &payload.module_roots_entries) {
            Some(bits) => bits,
            None => {
                dec_ref_bits(_py, resolved_paths_bits);
                dec_ref_bits(_py, pythonpath_bits);
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
        };
        let venv_site_packages_bits =
            match alloc_string_list_bits(_py, &payload.venv_site_packages_entries) {
                Some(bits) => bits,
                None => {
                    dec_ref_bits(_py, resolved_paths_bits);
                    dec_ref_bits(_py, pythonpath_bits);
                    dec_ref_bits(_py, module_roots_bits);
                    return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                }
            };
        let pwd_bits = match alloc_str_bits(_py, &payload.pwd) {
            Ok(bits) => bits,
            Err(err) => {
                dec_ref_bits(_py, resolved_paths_bits);
                dec_ref_bits(_py, pythonpath_bits);
                dec_ref_bits(_py, module_roots_bits);
                dec_ref_bits(_py, venv_site_packages_bits);
                return err;
            }
        };
        let stdlib_root_bits = match payload.stdlib_root.as_deref() {
            Some(root) => match alloc_str_bits(_py, root) {
                Ok(bits) => bits,
                Err(err) => {
                    dec_ref_bits(_py, resolved_paths_bits);
                    dec_ref_bits(_py, pythonpath_bits);
                    dec_ref_bits(_py, module_roots_bits);
                    dec_ref_bits(_py, venv_site_packages_bits);
                    dec_ref_bits(_py, pwd_bits);
                    return err;
                }
            },
            None => MoltObject::none().bits(),
        };
        let include_cwd_bits = MoltObject::from_bool(payload.include_cwd).bits();
        let keys_and_values: [(&[u8], u64); 7] = [
            (b"resolved_search_paths", resolved_paths_bits),
            (b"pythonpath_entries", pythonpath_bits),
            (b"module_roots_entries", module_roots_bits),
            (b"venv_site_packages_entries", venv_site_packages_bits),
            (b"pwd", pwd_bits),
            (b"include_cwd", include_cwd_bits),
            (b"stdlib_root", stdlib_root_bits),
        ];
        let mut pairs: Vec<u64> = Vec::with_capacity(keys_and_values.len() * 2);
        let mut owned: Vec<u64> = Vec::with_capacity(keys_and_values.len() * 2);
        for (key, value_bits) in keys_and_values {
            let key_ptr = alloc_string(_py, key);
            if key_ptr.is_null() {
                for bits in owned {
                    dec_ref_bits(_py, bits);
                }
                return MoltObject::none().bits();
            }
            let key_bits = MoltObject::from_ptr(key_ptr).bits();
            pairs.push(key_bits);
            pairs.push(value_bits);
            owned.push(key_bits);
            owned.push(value_bits);
        }
        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        for bits in owned {
            dec_ref_bits(_py, bits);
        }
        if dict_ptr.is_null() {
            MoltObject::none().bits()
        } else {
            MoltObject::from_ptr(dict_ptr).bits()
        }
    })
}

pub(crate) fn import_state_retired(py: &PyToken<'_>) -> bool {
    platform_state(py)
        .import_retired
        .load(std::sync::atomic::Ordering::Acquire)
}

/// Shutdown's terminal disposition, for tests that exercise the refusal.
#[cfg(test)]
pub(in super::super) fn importlib_retire_import_state(py: &PyToken<'_>) {
    platform_state(py)
        .import_retired
        .store(true, std::sync::atomic::Ordering::Release);
}

pub(in super::super) fn importlib_acquire_import_lock(py: &PyToken<'_>) -> Result<(), u64> {
    if import_state_retired(py) {
        return Err(raise_exception::<_>(
            py,
            BuiltinExc::ImportError,
            "interpreter import state is retired",
        ));
    }
    let lock = &platform_state(py).import_lock;
    if !lock.try_acquire() {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _release = GilReleaseGuard::suspend();
            lock.acquire(None);
        }
        #[cfg(target_arch = "wasm32")]
        unreachable!("single-threaded reentrant import lock");
    }
    if import_state_retired(py) {
        lock.release();
        return Err(raise_exception::<_>(
            py,
            BuiltinExc::ImportError,
            "interpreter import state is retired",
        ));
    }
    Ok(())
}

pub(crate) fn molt_imp_acquire_lock_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        importlib_acquire_import_lock(py).map_or_else(|error| error, |()| MoltObject::none().bits())
    })
}

pub(crate) fn molt_imp_release_lock_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if !platform_state(py).import_lock.release() {
            return raise_exception::<_>(
                py,
                BuiltinExc::RuntimeError,
                "not holding the import lock",
            );
        }
        MoltObject::none().bits()
    })
}

pub(crate) fn molt_imp_lock_held_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        MoltObject::from_bool(platform_state(py).import_lock.locked()).bits()
    })
}

/// `_imp.pyc_magic_number_token` of the target, from CPython's pinned header.
pub(crate) fn molt_imp_pyc_magic_number_token_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let (major, minor) = crate::object::ops_sys::runtime_target_version(py);
        match super::pyc_magic_generated::pyc_magic_number_token(major, minor) {
            Some(token) => MoltObject::from_int(token).bits(),
            None => raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                &format!("CPython {major}.{minor} has no _imp.pyc_magic_number_token"),
            ),
        }
    })
}

/// Argument Clinic's `unicode` converter: str and its subclasses, else TypeError.
fn imp_require_str(py: &PyToken<'_>, function: &str, index: usize, bits: u64) -> Result<(), u64> {
    let is_str = obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING });
    if is_str {
        return Ok(());
    }
    let given = if obj_from_bits(bits).is_none() {
        "None".to_owned()
    } else {
        crate::object::ops::protocol_type_name(py, bits, 50)
    };
    Err(raise_exception::<_>(
        py,
        BuiltinExc::TypeError,
        &format!("{function}() argument {index} must be str, not {given}"),
    ))
}

/// A compiled program holds no frozen code objects, so every name is
/// `FROZEN_NOT_FOUND` (CPython `Python/import.c`, `_imp_find_frozen_impl`).
pub(crate) fn molt_imp_find_frozen_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    withdata_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if let Err(error) = imp_require_str(py, "find_frozen", 1, name_bits) {
            return error;
        }
        // The `bool` converter runs `__bool__`, which can raise.
        is_truthy(py, obj_from_bits(withdata_bits));
        MoltObject::none().bits()
    })
}

/// CPython refuses this override in the main interpreter. Molt has no other.
pub(crate) fn molt_imp_override_multi_interp_extensions_check_attached_body(
    _py: &crate::PyToken<'_>,
    override_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if crate::builtins::numbers::index_c_int_from_obj(py, override_bits).is_none() {
            return MoltObject::none().bits();
        }
        raise_exception::<_>(
            py,
            BuiltinExc::RuntimeError,
            "_imp._override_multi_interp_extensions_check() cannot be used in the main interpreter",
        )
    })
}

/// CPython removes the resolved name from `sys.lazy_modules` and clears the
/// parent's lazy submodule. The frontend refuses lazy imports (HF-1164), so no
/// name is pending. Raises when lazy state exists: a silent return would keep it.
pub(crate) fn molt_imp_set_lazy_attributes_attached_body(
    _py: &crate::PyToken<'_>,
    _modobj_bits: u64,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        if let Err(error) = imp_require_str(py, "_set_lazy_attributes", 2, name_bits) {
            return error;
        }
        let pending = importlib_system_module(py).and_then(|sys| {
            getattr_optional_bits(py, sys.bits(), crate::NameId::LazyModules.bits(py))
        });
        let Some(lazy_modules) = (match pending {
            Ok(value) => value,
            Err(error) => return error,
        }) else {
            return MoltObject::none().bits();
        };
        let exists = is_truthy(py, obj_from_bits(lazy_modules));
        dec_ref_bits(py, lazy_modules);
        if exists && !exception_pending(py) {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "_imp._set_lazy_attributes() cannot clear lazy import state (HF-1164)",
            );
        }
        MoltObject::none().bits()
    })
}

include!("../../attached_exports_generated/builtins/platform_importlib_ffi/reload_bootstrap.rs");
