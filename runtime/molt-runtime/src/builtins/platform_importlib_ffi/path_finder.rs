//! Runtime-owned default path finders (HF-737).
//!
//! `PathFinder` and the two default path hooks exist from bootstrap, so
//! `sys.meta_path` and `sys.path_hooks` hold CPython's defaults before user
//! code runs. `FileFinder` is the class of the pinned `_bootstrap_external`,
//! and the hook loads that module for a directory outside the image. The
//! design is in
//! `docs/design/foundation/import_native_default_finders.md`.

use super::*;
use crate::BuiltinExc;
use crate::builtins::exceptions::ExceptionValue;

pub(super) fn none_bits() -> u64 {
    MoltObject::none().bits()
}

fn pending_error(py: &PyToken<'_>) -> Result<(), u64> {
    if exception_pending(py) {
        Err(none_bits())
    } else {
        Ok(())
    }
}

/// Adopt one call result, failing when the call left an exception pending.
pub(super) fn checked<'a, 'py>(
    py: &'a PyToken<'py>,
    bits: u64,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let value = ExceptionValue::adopt(py, bits);
    pending_error(py)?;
    Ok(value)
}

pub(super) fn attribute<'a, 'py>(
    py: &'a PyToken<'py>,
    object: u64,
    name: crate::NameId,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let key = name.bits(py);
    if key == 0 {
        return Err(none_bits());
    }
    let bits =
        crate::builtins::attributes::get_attr_name(py, object, key).map_err(|()| none_bits())?;
    Ok(ExceptionValue::adopt(py, bits))
}

/// Read a member of the interpreter `sys` module at the moment of use, as the
/// Python bodies read `_sys.<name>` at each use.
fn sys_member<'a, 'py>(
    py: &'a PyToken<'py>,
    name: crate::NameId,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let sys = importlib_system_module(py)?;
    attribute(py, sys.bits(), name)
}

pub(super) fn set_attribute(
    py: &PyToken<'_>,
    object: u64,
    name: crate::NameId,
    value: u64,
) -> Result<(), u64> {
    importlib_set_attr(py, object, name, value)
}

pub(super) fn is_none(bits: u64) -> bool {
    obj_from_bits(bits).is_none()
}

pub(super) fn truth(py: &PyToken<'_>, bits: u64) -> Result<bool, u64> {
    crate::object::ops::truth_value(py, obj_from_bits(bits)).map_err(|()| none_bits())
}

fn is_str_instance(py: &PyToken<'_>, bits: u64) -> Result<bool, u64> {
    let class = crate::builtins::classes::builtin_classes(py).str;
    let result = crate::molt_isinstance_attached_body(py, bits, class);
    pending_error(py)?;
    Ok(obj_from_bits(result).as_bool().unwrap_or(false))
}

/// Clear a pending exception of `kind` (or a subclass); leave any other one.
fn take_pending(py: &PyToken<'_>, kind: BuiltinExc) -> bool {
    let exception = crate::builtins::exceptions::molt_exception_last_pending_attached_body(py);
    let matched = crate::builtins::exceptions::exception_matches_kind(py, exception, kind);
    dec_ref_bits(py, exception);
    if matched {
        clear_exception(py);
    }
    matched
}

/// The answer to a question that an import asks the file system. An `unreadable`
/// error is no answer, so the search goes on to its next place, as it does at
/// the `except` clause of the pinned `_bootstrap_external`. A capability denial
/// is a `PermissionError`, so it is unreadable where that clause names it.
pub(super) fn import_probe<T>(
    py: &PyToken<'_>,
    answer: Result<T, u64>,
    unreadable: &[BuiltinExc],
) -> Result<Option<T>, u64> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(_) if unreadable.iter().any(|&kind| take_pending(py, kind)) => Ok(None),
        Err(error) => Err(error),
    }
}

// --- The classes of the pinned `_bootstrap_external` ----------------------

/// A global of `_frozen_importlib_external` (owned), read where CPython's
/// `_bootstrap_external` reads its own. Loads the module when no import has.
pub(crate) fn external_global<'a, 'py>(
    py: &'a PyToken<'py>,
    name: crate::NameId,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    use crate::builtins::module_table::{completed_global, completed_globals, ensure_root_owned};
    let root = molt_runtime_core::RuntimeRoot::PrivateFrozenImportlibExternal;
    if completed_globals(py, root).is_none() {
        drop(ExceptionValue::adopt(py, ensure_root_owned(py, root)?));
    }
    let Some(globals) = completed_globals(py, root) else {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::RuntimeError,
            "the body of _frozen_importlib_external has not completed",
        ));
    };
    completed_global(py, globals, name)
        .map(|bits| ExceptionValue::adopt(py, bits))
        .ok_or_else(none_bits)
}

// --- PathFinder ------------------------------------------------------------

/// `os.getcwd()` for a `""` path entry; `None` when the directory is gone or,
/// from 3.14, may not be read (`PathFinder._path_importer_cache`).
fn current_directory<'a, 'py>(
    py: &'a PyToken<'py>,
) -> Result<Option<ExceptionValue<'a, 'py>>, u64> {
    let unreadable: &[BuiltinExc] = if crate::object::ops_sys::runtime_target_minor(py) >= 14 {
        &[BuiltinExc::FileNotFoundError, BuiltinExc::PermissionError]
    } else {
        &[BuiltinExc::FileNotFoundError]
    };
    let directory = checked(py, crate::molt_os_getcwd_attached_body(py.core_token()));
    import_probe(py, directory, unreadable)
}

/// Whether `class` finds the finder of an entry as `PathFinder` does. A program
/// may replace either member, in the class or in a subclass.
fn walks_natively(py: &PyToken<'_>, class: u64) -> Result<bool, u64> {
    use crate::builtins::types::class_runs;
    Ok(class_runs(
        py,
        class,
        crate::NameId::PrivatePathImporterCache,
        fn_key!(molt_importlib_path_finder_path_importer_cache),
    )? && class_runs(
        py,
        class,
        crate::NameId::PrivatePathHooks,
        fn_key!(molt_importlib_path_finder_path_hooks),
    )?)
}

/// `cls.name(argument)`, without the attribute read when the member runs `body`.
fn call_member<'a, 'py>(
    py: &'a PyToken<'py>,
    class: u64,
    name: crate::NameId,
    body: u64,
    argument: u64,
    direct: impl FnOnce() -> Result<u64, u64>,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    if crate::builtins::types::class_runs(py, class, name, body)? {
        return checked(py, direct()?);
    }
    let member = attribute(py, class, name)?;
    checked(py, unsafe { call_callable1(py, member.bits(), argument) })
}

/// `PathFinder._path_hooks(path)`: the finder of the first hook that takes it.
fn path_hooks(py: &PyToken<'_>, path: u64) -> Result<u64, u64> {
    let hooks = sys_member(py, crate::NameId::PathHooks)?;
    if !is_none(hooks.bits()) && !truth(py, hooks.bits())? {
        super::find_spec::warn_empty(py, "sys.path_hooks is empty")?;
    }
    let hooks = sys_member(py, crate::NameId::PathHooks)?;
    let mut iterator =
        crate::object::iterable::OwnedIterator::new(py, hooks.bits()).ok_or_else(none_bits)?;
    while let Some(hook) = iterator.next().map_err(|_| none_bits())? {
        let hook = ExceptionValue::adopt(py, hook);
        let finder = ExceptionValue::adopt(py, unsafe { call_callable1(py, hook.bits(), path) });
        if !exception_pending(py) {
            return Ok(finder.into_bits());
        }
        if !take_pending(py, BuiltinExc::ImportError) {
            return Err(none_bits());
        }
    }
    Ok(none_bits())
}

/// `cls._path_importer_cache(path)`: `sys.path_importer_cache[path]`, filled
/// from `cls._path_hooks` on a miss.
fn path_importer_cache(py: &PyToken<'_>, class: u64, path: u64) -> Result<u64, u64> {
    let mut path = ExceptionValue::pin(py, path);
    let empty = ExceptionValue::adopt(py, alloc_str_bits(py, "")?);
    let equal = checked(
        py,
        crate::molt_eq_attached_body(py, path.bits(), empty.bits()),
    )?;
    if truth(py, equal.bits())? {
        match current_directory(py)? {
            Some(directory) => path = directory,
            None => return Ok(none_bits()),
        }
    }
    let cache = sys_member(py, crate::NameId::PathImporterCache)?;
    if let Some(finder) =
        crate::builtins::modules::raw_namespace_item(py, cache.bits(), path.bits())
            .map_err(|()| none_bits())?
    {
        return Ok(finder);
    }
    drop(cache);
    let finder = call_member(
        py,
        class,
        crate::NameId::PrivatePathHooks,
        fn_key!(molt_importlib_path_finder_path_hooks),
        path.bits(),
        || path_hooks(py, path.bits()),
    )?;
    let cache = sys_member(py, crate::NameId::PathImporterCache)?;
    // The subscription protocol returns its borrowed receiver, not a new owner.
    let _ = crate::molt_store_index_attached_body(py, cache.bits(), path.bits(), finder.bits());
    pending_error(py)?;
    Ok(finder.into_bits())
}

fn path_finder_get_spec(
    py: &PyToken<'_>,
    class: u64,
    fullname: u64,
    path: u64,
    target: u64,
) -> Result<u64, u64> {
    let mut portions: Vec<ExceptionValue<'_, '_>> = Vec::new();
    let mut entries =
        crate::object::iterable::OwnedIterator::new(py, path).ok_or_else(none_bits)?;
    while let Some(entry) = entries.next().map_err(|_| none_bits())? {
        let entry = ExceptionValue::adopt(py, entry);
        if !is_str_instance(py, entry.bits())? {
            continue;
        }
        let finder = call_member(
            py,
            class,
            crate::NameId::PrivatePathImporterCache,
            fn_key!(molt_importlib_path_finder_path_importer_cache),
            entry.bits(),
            || path_importer_cache(py, class, entry.bits()),
        )?;
        if is_none(finder.bits()) {
            continue;
        }
        let spec = if super::image_finder::runs_native_find(py, finder.bits())? {
            super::image_finder::find_spec(py, finder.bits(), fullname, target)?
        } else {
            let find_spec = attribute(py, finder.bits(), crate::NameId::FindSpec)?;
            unsafe { call_callable2(py, find_spec.bits(), fullname, target) }
        };
        let spec = checked(py, spec)?;
        if is_none(spec.bits()) {
            continue;
        }
        let name = string_arg_from_bits(py, fullname, "module name")?;
        importlib_enforce_extension_spec_object_boundary(py, &name, spec.bits())?;
        let loader = attribute(py, spec.bits(), crate::NameId::Loader)?;
        if !is_none(loader.bits()) {
            return Ok(spec.into_bits());
        }
        let locations = attribute(py, spec.bits(), crate::NameId::SubmoduleSearchLocations)?;
        if is_none(locations.bits()) {
            return Err(raise_exception::<u64>(
                py,
                BuiltinExc::ImportError,
                "spec missing loader",
            ));
        }
        let mut items = crate::object::iterable::OwnedIterator::new(py, locations.bits())
            .ok_or_else(none_bits)?;
        while let Some(item) = items.next().map_err(|_| none_bits())? {
            portions.push(ExceptionValue::adopt(py, item));
        }
    }
    let portions: Vec<u64> = portions.iter().map(ExceptionValue::bits).collect();
    namespace_spec(py, fullname, &portions)
}

/// The spec of a package that has only directories (owned).
pub(super) fn namespace_spec(
    py: &PyToken<'_>,
    fullname: u64,
    portions: &[u64],
) -> Result<u64, u64> {
    let list = alloc_list(py, portions);
    if list.is_null() {
        return Err(none_bits());
    }
    let list = ExceptionValue::adopt(py, MoltObject::from_ptr(list).bits());
    let spec = ExceptionValue::adopt(
        py,
        crate::builtins::types::module_spec::alloc_module_spec(
            py,
            fullname,
            none_bits(),
            none_bits(),
            none_bits(),
        )
        .ok_or_else(none_bits)?,
    );
    set_attribute(
        py,
        spec.bits(),
        crate::NameId::SubmoduleSearchLocations,
        list.bits(),
    )?;
    Ok(spec.into_bits())
}

fn path_finder_find_spec(
    py: &PyToken<'_>,
    class: u64,
    fullname: u64,
    path: u64,
    target: u64,
) -> Result<u64, u64> {
    let body = fn_key!(molt_importlib_path_finder_get_spec);
    let get_spec = if class == crate::builtins::types::path_finder_class(py)
        && crate::builtins::types::class_runs(py, class, crate::NameId::PrivateGetSpec, body)?
    {
        None
    } else {
        Some(attribute(py, class, crate::NameId::PrivateGetSpec)?)
    };
    if get_spec.as_ref().is_none_or(|get_spec| unsafe {
        crate::call::type_policy::callable_matches_runtime_symbol(Some(get_spec.bits()), body)
    }) {
        let name = string_arg_from_bits(py, fullname, "module name")?;
        // The build bound each import of this program by name, so no walk
        // answers when the caller gives no path. A given path decides. A row
        // that no directory holds has only its name.
        // A program that replaced a step of the walk sees the walk.
        let bound_by_name = (is_none(path)
            || crate::builtins::module_table::module_registry()
                .is_some_and(|registry| registry.has_no_place(&name)))
            && walks_natively(py, class)?;
        if bound_by_name
            && let Some(spec) = crate::builtins::types::path_catalog_spec(py, fullname, &name)?
        {
            return Ok(spec);
        }
    }
    let path = if is_none(path) {
        sys_member(py, crate::NameId::Path)?
    } else {
        ExceptionValue::pin(py, path)
    };
    let spec = match get_spec {
        Some(get_spec) => checked(py, unsafe {
            call_callable3(py, get_spec.bits(), fullname, path.bits(), target)
        })?,
        None => ExceptionValue::adopt(
            py,
            path_finder_get_spec(py, class, fullname, path.bits(), target)?,
        ),
    };
    if is_none(spec.bits()) {
        return Ok(none_bits());
    }
    let loader = attribute(py, spec.bits(), crate::NameId::Loader)?;
    if !is_none(loader.bits()) {
        return Ok(spec.into_bits());
    }
    let portions = attribute(py, spec.bits(), crate::NameId::SubmoduleSearchLocations)?;
    if !truth(py, portions.bits())? {
        return Ok(none_bits());
    }
    set_attribute(py, spec.bits(), crate::NameId::Origin, none_bits())?;
    let namespace_path = external_global(py, crate::NameId::PrivateNamespacePath)?;
    let get_spec = attribute(py, class, crate::NameId::PrivateGetSpec)?;
    let wrapped = checked(py, unsafe {
        call_callable3(
            py,
            namespace_path.bits(),
            fullname,
            portions.bits(),
            get_spec.bits(),
        )
    })?;
    set_attribute(
        py,
        spec.bits(),
        crate::NameId::SubmoduleSearchLocations,
        wrapped.bits(),
    )?;
    Ok(spec.into_bits())
}

/// How `PathFinder.invalidate_caches` classifies a cache key as an import
/// root. The flavor is a parameter so one host can test both rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImportRootFlavor {
    Posix,
    Windows,
}

impl ImportRootFlavor {
    pub(super) fn for_target() -> Self {
        if cfg!(all(target_os = "windows", not(target_arch = "wasm32"))) {
            Self::Windows
        } else {
            Self::Posix
        }
    }
}

/// CPython's import-root predicate (not `os.path.isabs`). POSIX calls the
/// key's own `startswith("/")`, so non-text keys raise as in the facade.
/// Windows: drive plus root from the native parser, `/` read as `\`,
/// absolute when longer than one character and UNC or separator-terminated.
pub(crate) fn import_root_is_absolute(
    py: &PyToken<'_>,
    key: u64,
    flavor: ImportRootFlavor,
) -> Result<bool, u64> {
    match flavor {
        ImportRootFlavor::Posix => {
            let method = attribute(py, key, crate::NameId::Startswith)?;
            let separator = ExceptionValue::adopt(py, alloc_str_bits(py, "/")?);
            let result = checked(py, unsafe {
                call_callable1(py, method.bits(), separator.bits())
            })?;
            truth(py, result.bits())
        }
        ImportRootFlavor::Windows => {
            if !truth(py, key)? {
                return Ok(false);
            }
            let parts = checked(
                py,
                crate::molt_path_splitroot_attached_body(
                    py.core_token(),
                    key,
                    MoltObject::from_bool(false).bits(),
                    MoltObject::from_bool(true).bits(),
                    MoltObject::from_bool(false).bits(),
                ),
            )?;
            let pointer = obj_from_bits(parts.bits())
                .as_ptr()
                .filter(|pointer| unsafe { object_type_id(*pointer) } == TYPE_ID_TUPLE)
                .ok_or_else(|| {
                    raise_exception::<u64>(
                        py,
                        BuiltinExc::RuntimeError,
                        "path root split did not return a tuple",
                    )
                })?;
            let (drive, root) = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(pointer, |items| {
                    (items[0], items[1])
                })
            }
            .ok_or_else(none_bits)?;
            let text = |bits: u64| crate::object::ops_format::string_obj_bytes(obj_from_bits(bits));
            let bytes = |bits: u64| {
                obj_from_bits(bits)
                    .as_ptr()
                    .filter(|pointer| unsafe { object_type_id(*pointer) } == TYPE_ID_BYTES)
                    .map(|pointer| {
                        unsafe { crate::bytes_like_slice(pointer) }
                            .unwrap_or(&[])
                            .to_vec()
                    })
            };
            let (mut joined, units) = if let (Some(drive), Some(root)) = (text(drive), text(root)) {
                let joined = [drive, root].concat();
                let units = String::from_utf8_lossy(&joined).chars().count();
                (joined, units)
            } else if let (Some(drive), Some(root)) = (bytes(drive), bytes(root)) {
                let joined = [drive, root].concat();
                let units = joined.len();
                (joined, units)
            } else {
                return Err(raise_exception::<u64>(
                    py,
                    BuiltinExc::RuntimeError,
                    "path root split returned mixed text and bytes",
                ));
            };
            for byte in &mut joined {
                if *byte == b'/' {
                    *byte = b'\\';
                }
            }
            Ok(units > 1 && (joined.starts_with(b"\\\\") || joined.ends_with(b"\\")))
        }
    }
}

fn unpack_pair<'a, 'py>(
    py: &'a PyToken<'py>,
    item: u64,
) -> Result<(ExceptionValue<'a, 'py>, ExceptionValue<'a, 'py>), u64> {
    let mut iterator =
        crate::object::iterable::OwnedIterator::new(py, item).ok_or_else(none_bits)?;
    let mut values = Vec::with_capacity(2);
    while let Some(value) = iterator.next().map_err(|_| none_bits())? {
        values.push(ExceptionValue::adopt(py, value));
        if values.len() > 2 {
            return Err(raise_exception::<u64>(
                py,
                BuiltinExc::ValueError,
                "too many values to unpack (expected 2)",
            ));
        }
    }
    if values.len() != 2 {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::ValueError,
            &format!(
                "not enough values to unpack (expected 2, got {})",
                values.len()
            ),
        ));
    }
    let second = values.pop().unwrap();
    let first = values.pop().unwrap();
    Ok((first, second))
}

fn path_finder_invalidate_caches_with(
    py: &PyToken<'_>,
    flavor: ImportRootFlavor,
) -> Result<(), u64> {
    let snapshot = {
        let cache = sys_member(py, crate::NameId::PathImporterCache)?;
        let items_method = attribute(py, cache.bits(), crate::NameId::Items)?;
        let items = checked(py, unsafe { call_callable0(py, items_method.bits()) })?;
        let list = unsafe { crate::object::ops::list_from_iter_bits(py, items.bits()) }
            .ok_or_else(none_bits)?;
        ExceptionValue::adopt(py, list)
    };
    let mut entries =
        crate::object::iterable::OwnedIterator::new(py, snapshot.bits()).ok_or_else(none_bits)?;
    while let Some(item) = entries.next().map_err(|_| none_bits())? {
        let item = ExceptionValue::adopt(py, item);
        let (key, finder) = unpack_pair(py, item.bits())?;
        // The logical directory of the stdlib is not absolute on Windows.
        let is_logical = crate::builtins::module_table::module_registry()
            .zip(string_obj_to_owned(obj_from_bits(key.bits())))
            .is_some_and(|(registry, key)| registry.is_logical(&key));
        if is_none(finder.bits())
            || !(is_logical || import_root_is_absolute(py, key.bits(), flavor)?)
        {
            let cache = sys_member(py, crate::NameId::PathImporterCache)?;
            // The deletion protocol returns its borrowed receiver, not a new owner.
            let _ = crate::molt_del_index_attached_body(py, cache.bits(), key.bits());
            pending_error(py)?;
            continue;
        }
        let key_name = crate::NameId::InvalidateCaches.bits(py);
        if key_name == 0 {
            return Err(none_bits());
        }
        let Some(present) = getattr_optional_bits(py, finder.bits(), key_name)? else {
            continue;
        };
        drop(ExceptionValue::adopt(py, present));
        let method = attribute(py, finder.bits(), crate::NameId::InvalidateCaches)?;
        checked(py, unsafe { call_callable0(py, method.bits()) })?;
    }
    // Namespace paths recompute after this (bpo-45703). Before the class exists
    // no such path does.
    use crate::builtins::module_table::completed_globals;
    let root = molt_runtime_core::RuntimeRoot::PrivateFrozenImportlibExternal;
    if completed_globals(py, root).is_none() {
        return Ok(());
    }
    let class = external_global(py, crate::NameId::PrivateNamespacePath)?;
    let epoch = attribute(py, class.bits(), crate::NameId::PrivateEpoch)?;
    let next = checked(
        py,
        crate::molt_add_attached_body(py, epoch.bits(), MoltObject::from_int(1).bits()),
    )?;
    set_attribute(py, class.bits(), crate::NameId::PrivateEpoch, next.bits())
}

pub fn molt_importlib_path_finder_find_spec_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
    fullname_bits: u64,
    path_bits: u64,
    target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        path_finder_find_spec(py, class_bits, fullname_bits, path_bits, target_bits)
            .unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_path_finder_get_spec_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
    fullname_bits: u64,
    path_bits: u64,
    target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        path_finder_get_spec(py, class_bits, fullname_bits, path_bits, target_bits)
            .unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_path_finder_path_hooks_attached_body(
    _py: &crate::PyToken<'_>,
    path: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        path_hooks(py, path).unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_path_finder_path_importer_cache_attached_body(
    _py: &crate::PyToken<'_>,
    class: u64,
    path: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        path_importer_cache(py, class, path).unwrap_or_else(|error| error)
    })
}

pub fn molt_importlib_path_finder_invalidate_caches_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        path_finder_invalidate_caches_with(py, ImportRootFlavor::for_target())
            .map_or_else(|error| error, |()| none_bits())
    })
}

// --- The default hooks -----------------------------------------------------

/// `FileFinder.path_hook(*_get_supported_file_loaders())(path)`, as `_install`
/// of the pinned module builds it. The classes load with the first directory
/// that holds no compiled module.
pub(super) fn disk_finder<'a, 'py>(
    py: &'a PyToken<'py>,
    path: u64,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let supported = external_global(py, crate::NameId::PrivateGetSupportedFileLoaders)?;
    let details = checked(py, unsafe { call_callable0(py, supported.bits()) })?;
    let details = ExceptionValue::adopt(
        py,
        unsafe { crate::object::ops::tuple_from_iter_bits(py, details.bits()) }
            .ok_or_else(none_bits)?,
    );
    let arguments = unsafe {
        crate::object::seq_access::with_immutable_tuple_slice(
            obj_from_bits(details.bits())
                .as_ptr()
                .ok_or_else(none_bits)?,
            <[u64]>::to_vec,
        )
    }
    .ok_or_else(none_bits)?;
    let class = external_global(py, crate::NameId::FileFinder)?;
    let factory = attribute(py, class.bits(), crate::NameId::PathHook)?;
    let hook = call_callable_positional(py, factory.bits(), &arguments)?;
    let hook = checked(py, hook)?;
    checked(py, unsafe { call_callable1(py, hook.bits(), path) })
}

/// The hook of a directory: the image answers first.
fn file_path_hook(py: &PyToken<'_>, path: u64) -> Result<u64, u64> {
    if let Some(finder) = super::image_finder::image_path_hook(py, path)? {
        return Ok(finder);
    }
    Ok(disk_finder(py, path)?.into_bits())
}

pub fn molt_importlib_file_path_hook_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        file_path_hook(py, path_bits).unwrap_or_else(|error| error)
    })
}

/// The archive hook: rejects a path that names no `.zip`, `.whl` or `.egg`
/// archive, and otherwise imports `zipimport` only now.
fn zip_path_hook(py: &PyToken<'_>, path: u64) -> Result<u64, u64> {
    let lower_method = attribute(py, path, crate::NameId::Lower)?;
    let lower = checked(py, unsafe { call_callable0(py, lower_method.bits()) })?;
    let replace_method = attribute(py, lower.bits(), crate::NameId::Replace)?;
    let backslash = ExceptionValue::adopt(py, alloc_str_bits(py, "\\")?);
    let slash = ExceptionValue::adopt(py, alloc_str_bits(py, "/")?);
    let normalized = checked(py, unsafe {
        call_callable2(py, replace_method.bits(), backslash.bits(), slash.bits())
    })?;
    let archive = crate::object::ops_format::string_obj_bytes(obj_from_bits(normalized.bits()))
        .is_some_and(|text| {
            [b".zip".as_slice(), b".whl", b".egg"].iter().any(|suffix| {
                text.ends_with(suffix)
                    || text
                        .windows(suffix.len() + 1)
                        .any(|window| window.starts_with(suffix) && window[suffix.len()] == b'/')
            })
        });
    if !archive {
        return Err(raise_exception::<u64>(
            py,
            BuiltinExc::ImportError,
            "not an archive path",
        ));
    }
    let module = ExceptionValue::adopt(
        py,
        crate::builtins::module_table::ensure_root_owned(
            py,
            molt_runtime_core::RuntimeRoot::Zipimport,
        )?,
    );
    let importer = attribute(py, module.bits(), crate::NameId::Zipimporter)?;
    let result = checked(py, unsafe { call_callable1(py, importer.bits(), path) })?;
    Ok(result.into_bits())
}

pub fn molt_importlib_zip_path_hook_attached_body(_py: &crate::PyToken<'_>, path_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        zip_path_hook(py, path_bits).unwrap_or_else(|error| error)
    })
}

fn default_path_hook<'a, 'py>(
    py: &'a PyToken<'py>,
    name: crate::NameId,
    callable: crate::builtins::functions::RuntimeCallableRef,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    use crate::builtins::functions::native_callable::{
        NativeCallableKind, NativeCallableName, NativeCallableSpec,
    };
    let hook = crate::builtins::methods::alloc_builtin_function_with_signature(
        py,
        NativeCallableSpec {
            kind: NativeCallableKind::Function,
            name: Some(NativeCallableName::Known(name)),
            ..NativeCallableSpec::uncached_function()
        },
        callable,
        crate::intrinsics::public_objects_generated::PublicSignatureSpec {
            arity: 1,
            positional: &[b"path"],
            posonly: 0,
            vararg: false,
            varkw: false,
            defaults: &[],
            kwonly: &[],
            kwdefaults: &[],
        },
        &[],
    );
    let hook = checked(py, hook)?;
    if hook.bits() == 0 {
        return Err(none_bits());
    }
    Ok(hook)
}

/// The bootstrap hook list, in CPython order: the archive hook, then the
/// hook of `FileFinder`.
pub(crate) fn default_path_hooks(py: &PyToken<'_>) -> Result<[u64; 2], u64> {
    let zip = default_path_hook(
        py,
        crate::NameId::PrivateZipPathHook,
        fn_ref!(molt_importlib_zip_path_hook),
    )?;
    let file = default_path_hook(
        py,
        crate::NameId::PathHookForFileFinder,
        fn_ref!(molt_importlib_file_path_hook),
    )?;
    Ok([zip.into_bits(), file.into_bits()])
}

include!("../../attached_exports_generated/builtins/platform_importlib_ffi/path_finder.rs");
