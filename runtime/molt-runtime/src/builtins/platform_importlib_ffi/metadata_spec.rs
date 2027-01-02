use super::*;
use crate::BuiltinExc;

pub(crate) fn molt_importlib_metadata_dist_paths_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.dist_paths",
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
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let resolved = importlib_metadata_dist_paths(_py, &search_paths, module_file);
        match alloc_string_list_bits(_py, &resolved) {
            Some(bits) => bits,
            None => crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(),
        }
    })
}

pub(crate) fn molt_importlib_metadata_entry_points_payload_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.entry_points_payload",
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
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload = importlib_metadata_entry_points_payload(_py, &search_paths, module_file);
        match alloc_string_triplets_list_bits(_py, &payload) {
            Some(bits) => bits,
            None => crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(),
        }
    })
}

pub(crate) fn molt_importlib_metadata_entry_points_filter_payload_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
    group_bits: u64,
    name_bits: u64,
    value_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.entry_points_filter_payload",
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
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let group = match optional_string_arg_from_bits(_py, group_bits, "group") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let name = match optional_string_arg_from_bits(_py, name_bits, "name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let value = match optional_string_arg_from_bits(_py, value_bits, "value") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload = importlib_metadata_entry_points_filter_payload(
            _py,
            &search_paths,
            module_file,
            group.as_deref(),
            name.as_deref(),
            value.as_deref(),
        );
        match alloc_string_triplets_list_bits(_py, &payload) {
            Some(bits) => bits,
            None => crate::builtins::exceptions::ExceptionSentinel::exception_sentinel(),
        }
    })
}

pub(crate) fn molt_importlib_metadata_normalize_name_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let name = match string_arg_from_bits(_py, name_bits, "name") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        match alloc_str_bits(_py, &importlib_metadata_normalize_name(&name)) {
            Ok(bits) => bits,
            Err(err) => err,
        }
    })
}

pub(super) fn alloc_importlib_metadata_payload_dict_bits(
    _py: &PyToken<'_>,
    payload: &ImportlibMetadataPayload,
) -> Result<u64, u64> {
    let path_bits = alloc_str_bits(_py, &payload.path)?;
    let name_bits = match alloc_str_bits(_py, &payload.name) {
        Ok(bits) => bits,
        Err(err) => {
            dec_ref_bits(_py, path_bits);
            return Err(err);
        }
    };
    let version_bits = match alloc_str_bits(_py, &payload.version) {
        Ok(bits) => bits,
        Err(err) => {
            dec_ref_bits(_py, path_bits);
            dec_ref_bits(_py, name_bits);
            return Err(err);
        }
    };
    let metadata_bits = match alloc_string_pairs_dict_bits(_py, &payload.metadata) {
        Some(bits) => bits,
        None => {
            dec_ref_bits(_py, path_bits);
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, version_bits);
            return Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel());
        }
    };
    let entry_points_bits = match alloc_string_triplets_list_bits(_py, &payload.entry_points) {
        Some(bits) => bits,
        None => {
            dec_ref_bits(_py, path_bits);
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, version_bits);
            dec_ref_bits(_py, metadata_bits);
            return Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel());
        }
    };
    let requires_dist_bits = match alloc_string_list_bits(_py, &payload.requires_dist) {
        Some(bits) => bits,
        None => {
            dec_ref_bits(_py, path_bits);
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, version_bits);
            dec_ref_bits(_py, metadata_bits);
            dec_ref_bits(_py, entry_points_bits);
            return Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel());
        }
    };
    let provides_extra_bits = match alloc_string_list_bits(_py, &payload.provides_extra) {
        Some(bits) => bits,
        None => {
            dec_ref_bits(_py, path_bits);
            dec_ref_bits(_py, name_bits);
            dec_ref_bits(_py, version_bits);
            dec_ref_bits(_py, metadata_bits);
            dec_ref_bits(_py, entry_points_bits);
            dec_ref_bits(_py, requires_dist_bits);
            return Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel());
        }
    };
    let requires_python_bits = match payload.requires_python.as_deref() {
        Some(value) => match alloc_str_bits(_py, value) {
            Ok(bits) => bits,
            Err(err) => {
                dec_ref_bits(_py, path_bits);
                dec_ref_bits(_py, name_bits);
                dec_ref_bits(_py, version_bits);
                dec_ref_bits(_py, metadata_bits);
                dec_ref_bits(_py, entry_points_bits);
                dec_ref_bits(_py, requires_dist_bits);
                dec_ref_bits(_py, provides_extra_bits);
                return Err(err);
            }
        },
        None => MoltObject::none().bits(),
    };
    let keys_and_values: [(&[u8], u64); 8] = [
        (b"path", path_bits),
        (b"name", name_bits),
        (b"version", version_bits),
        (b"metadata", metadata_bits),
        (b"entry_points", entry_points_bits),
        (b"requires_dist", requires_dist_bits),
        (b"provides_extra", provides_extra_bits),
        (b"requires_python", requires_python_bits),
    ];
    let mut pairs: Vec<u64> = Vec::with_capacity(keys_and_values.len() * 2);
    let mut owned: Vec<u64> = Vec::with_capacity(keys_and_values.len() * 2);
    for (key, value_bits) in keys_and_values {
        let key_ptr = alloc_string(_py, key);
        if key_ptr.is_null() {
            for bits in owned {
                dec_ref_bits(_py, bits);
            }
            return Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel());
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
        Err(crate::builtins::exceptions::ExceptionSentinel::exception_sentinel())
    } else {
        Ok(MoltObject::from_ptr(dict_ptr).bits())
    }
}

pub(crate) fn molt_importlib_metadata_payload_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.payload",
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
        let path = match string_arg_from_bits(_py, path_bits, "path") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload = importlib_metadata_payload(&path);
        match alloc_importlib_metadata_payload_dict_bits(_py, &payload) {
            Ok(bits) => bits,
            Err(err) => err,
        }
    })
}

pub(crate) fn molt_importlib_metadata_distributions_payload_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.distributions_payload",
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
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payloads = importlib_metadata_distributions_payload(_py, &search_paths, module_file);
        let mut item_bits: Vec<u64> = Vec::with_capacity(payloads.len());
        for payload in &payloads {
            let bits = match alloc_importlib_metadata_payload_dict_bits(_py, payload) {
                Ok(bits) => bits,
                Err(err) => {
                    for value_bits in item_bits {
                        dec_ref_bits(_py, value_bits);
                    }
                    return err;
                }
            };
            item_bits.push(bits);
        }
        let list_ptr = alloc_list(_py, item_bits.as_slice());
        for bits in item_bits {
            dec_ref_bits(_py, bits);
        }
        if list_ptr.is_null() {
            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
        } else {
            MoltObject::from_ptr(list_ptr).bits()
        }
    })
}

pub(crate) fn molt_importlib_metadata_record_payload_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.record_payload",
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
        let path = match string_arg_from_bits(_py, path_bits, "path") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let entries = importlib_metadata_record_payload(&path);
        let mut tuple_bits_vec: Vec<u64> = Vec::with_capacity(entries.len());
        for entry in entries {
            let record_path_bits = match alloc_str_bits(_py, &entry.path) {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in tuple_bits_vec {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
            let hash_bits = match entry.hash.as_deref() {
                Some(value) => match alloc_str_bits(_py, value) {
                    Ok(bits) => bits,
                    Err(err) => {
                        dec_ref_bits(_py, record_path_bits);
                        for bits in tuple_bits_vec {
                            dec_ref_bits(_py, bits);
                        }
                        return err;
                    }
                },
                None => MoltObject::none().bits(),
            };
            let size_bits = match entry.size.as_deref() {
                Some(value) => match alloc_str_bits(_py, value) {
                    Ok(bits) => bits,
                    Err(err) => {
                        if !obj_from_bits(hash_bits).is_none() {
                            dec_ref_bits(_py, hash_bits);
                        }
                        dec_ref_bits(_py, record_path_bits);
                        for bits in tuple_bits_vec {
                            dec_ref_bits(_py, bits);
                        }
                        return err;
                    }
                },
                None => MoltObject::none().bits(),
            };
            let tuple_ptr = alloc_tuple(_py, &[record_path_bits, hash_bits, size_bits]);
            dec_ref_bits(_py, record_path_bits);
            if !obj_from_bits(hash_bits).is_none() {
                dec_ref_bits(_py, hash_bits);
            }
            if !obj_from_bits(size_bits).is_none() {
                dec_ref_bits(_py, size_bits);
            }
            if tuple_ptr.is_null() {
                for bits in tuple_bits_vec {
                    dec_ref_bits(_py, bits);
                }
                return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
            }
            tuple_bits_vec.push(MoltObject::from_ptr(tuple_ptr).bits());
        }
        let list_ptr = alloc_list(_py, tuple_bits_vec.as_slice());
        for bits in tuple_bits_vec {
            dec_ref_bits(_py, bits);
        }
        if list_ptr.is_null() {
            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
        } else {
            MoltObject::from_ptr(list_ptr).bits()
        }
    })
}

pub(crate) fn molt_importlib_metadata_packages_distributions_payload_attached_body(
    _py: &crate::PyToken<'_>,
    search_paths_bits: u64,
    module_file_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let allowed = has_capability(_py, crate::CapabilityId::FsRead);
        audit_capability_decision(
            "importlib.metadata.packages_distributions_payload",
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
        let search_paths =
            match string_sequence_arg_from_bits(_py, search_paths_bits, "search paths") {
                Ok(value) => value,
                Err(bits) => return bits,
            };
        let module_file = match module_file_from_bits(_py, module_file_bits) {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload =
            importlib_metadata_packages_distributions_payload(_py, &search_paths, module_file);
        let mut pairs: Vec<u64> = Vec::with_capacity(payload.len() * 2);
        let mut owned: Vec<u64> = Vec::with_capacity(payload.len() * 2);
        for (package, providers) in payload {
            let package_bits = match alloc_str_bits(_py, &package) {
                Ok(bits) => bits,
                Err(err) => {
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return err;
                }
            };
            let providers_bits = match alloc_string_list_bits(_py, &providers) {
                Some(bits) => bits,
                None => {
                    dec_ref_bits(_py, package_bits);
                    for bits in owned {
                        dec_ref_bits(_py, bits);
                    }
                    return crate::builtins::exceptions::ExceptionSentinel::exception_sentinel();
                }
            };
            pairs.push(package_bits);
            pairs.push(providers_bits);
            owned.push(package_bits);
            owned.push(providers_bits);
        }
        let dict_ptr = alloc_dict_with_pairs(_py, &pairs);
        for bits in owned {
            dec_ref_bits(_py, bits);
        }
        if dict_ptr.is_null() {
            crate::builtins::exceptions::ExceptionSentinel::exception_sentinel()
        } else {
            MoltObject::from_ptr(dict_ptr).bits()
        }
    })
}

/// The one spec-to-module attribute phase for creation and _exec reload.
/// Assignment catches AttributeError from its RHS or setter only, as
/// CPython _init_module_attrs does; other user exceptions remain selected.
pub(crate) fn importlib_init_module_attrs_impl(
    py: &PyToken<'_>,
    spec: u64,
    module: u64,
    override_existing: bool,
) -> Result<(), u64> {
    use crate::builtins::exceptions::ExceptionValue;
    let read = |object, name: crate::NameId| -> Result<ExceptionValue<'_, '_>, u64> {
        let key = name.bits(py);
        if key == 0 {
            return Err(MoltObject::none().bits());
        }
        let bits = crate::builtins::attributes::get_attr_name(py, object, key)
            .map_err(|()| MoltObject::none().bits())?;
        Ok(ExceptionValue::adopt(py, bits))
    };
    let should_set = |name: crate::NameId| -> Result<bool, u64> {
        if override_existing {
            return Ok(true);
        }
        let key = name.bits(py);
        if key == 0 {
            return Err(MoltObject::none().bits());
        }
        Ok(getattr_optional_bits(py, module, key)?
            .map(|bits| ExceptionValue::adopt(py, bits))
            .is_none_or(|value| obj_from_bits(value.bits()).is_none()))
    };
    let assign =
        |name: crate::NameId, get: &mut dyn FnMut() -> Result<u64, u64>| -> Result<(), u64> {
            let outcome = (|| {
                let value = get()?;
                let value = ExceptionValue::adopt(py, value);
                let key = name.bits(py);
                if key == 0 {
                    return Err(MoltObject::none().bits());
                }
                crate::builtins::attributes::mutate_attr_name(
                    py,
                    module,
                    key,
                    crate::builtins::attr::DescriptorMutation::Set(value.bits()),
                    molt_cpython_abi::hooks::AttributeMutation::Normal,
                )
                .map_err(|()| MoltObject::none().bits())?;
                if exception_pending(py) {
                    Err(MoltObject::none().bits())
                } else {
                    Ok(())
                }
            })();
            if outcome.is_err() && clear_pending_if_kind(py, &[crate::BuiltinExc::AttributeError]) {
                Ok(())
            } else {
                outcome
            }
        };
    if should_set(crate::NameId::DunderName)? {
        assign(crate::NameId::DunderName, &mut || {
            read(spec, crate::NameId::Name).map(ExceptionValue::into_bits)
        })?;
    }
    if should_set(crate::NameId::DunderLoader)? {
        let mut loader = read(spec, crate::NameId::Loader)?;
        if obj_from_bits(loader.bits()).is_none() {
            let locations = read(spec, crate::NameId::SubmoduleSearchLocations)?;
            if !obj_from_bits(locations.bits()).is_none() {
                // CPython reads `_bootstrap_external.NamespaceLoader` here. Its
                // implicit namespace construction deliberately bypasses __init__
                // and retains the exact path object, as _init_module_attrs does.
                let class = external_global(py, crate::NameId::NamespaceLoader)?;
                let new_name = ExceptionValue::adopt(
                    py,
                    crate::NameId::DunderNew
                        .owned_bits(py)
                        .ok_or_else(|| MoltObject::none().bits())?,
                );
                let new = ExceptionValue::adopt(
                    py,
                    crate::builtins::attributes::get_attr_name(py, class.bits(), new_name.bits())
                        .map_err(|()| MoltObject::none().bits())?,
                );
                let created = unsafe { call_callable1(py, new.bits(), class.bits()) };
                if exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
                loader = ExceptionValue::adopt(py, created);
                let path_name = ExceptionValue::adopt(
                    py,
                    crate::NameId::PrivatePath
                        .owned_bits(py)
                        .ok_or_else(|| MoltObject::none().bits())?,
                );
                crate::builtins::attributes::mutate_attr_name(
                    py,
                    loader.bits(),
                    path_name.bits(),
                    crate::builtins::attr::DescriptorMutation::Set(locations.bits()),
                    molt_cpython_abi::hooks::AttributeMutation::Normal,
                )
                .map_err(|()| MoltObject::none().bits())?;
                if exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
                let loader_name = crate::NameId::Loader.bits(py);
                if loader_name == 0 {
                    return Err(MoltObject::none().bits());
                }
                crate::builtins::attributes::mutate_attr_name(
                    py,
                    spec,
                    loader_name,
                    crate::builtins::attr::DescriptorMutation::Set(loader.bits()),
                    molt_cpython_abi::hooks::AttributeMutation::Normal,
                )
                .map_err(|()| MoltObject::none().bits())?;
                if exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
                // This compatibility assignment is outside CPython's caught
                // setter try: even AttributeError must propagate here.
                let file_name = crate::NameId::DunderFile.bits(py);
                if file_name == 0 {
                    return Err(MoltObject::none().bits());
                }
                crate::builtins::attributes::mutate_attr_name(
                    py,
                    module,
                    file_name,
                    crate::builtins::attr::DescriptorMutation::Set(MoltObject::none().bits()),
                    molt_cpython_abi::hooks::AttributeMutation::Normal,
                )
                .map_err(|()| MoltObject::none().bits())?;
                if exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
            }
        }
        assign(crate::NameId::DunderLoader, &mut || {
            inc_ref_bits(py, loader.bits());
            Ok(loader.bits())
        })?;
    }
    if should_set(crate::NameId::DunderPackage)? {
        assign(crate::NameId::DunderPackage, &mut || {
            read(spec, crate::NameId::Parent).map(ExceptionValue::into_bits)
        })?;
    }
    assign(crate::NameId::DunderSpec, &mut || {
        inc_ref_bits(py, spec);
        Ok(spec)
    })?;
    if should_set(crate::NameId::DunderPath)? {
        let locations = read(spec, crate::NameId::SubmoduleSearchLocations)?;
        if !obj_from_bits(locations.bits()).is_none() {
            assign(crate::NameId::DunderPath, &mut || {
                read(spec, crate::NameId::SubmoduleSearchLocations).map(ExceptionValue::into_bits)
            })?;
        }
    }
    let has_location = read(spec, crate::NameId::HasLocation)?;
    if crate::object::ops::truth_value(py, obj_from_bits(has_location.bits()))
        .map_err(|()| MoltObject::none().bits())?
    {
        if should_set(crate::NameId::DunderFile)? {
            assign(crate::NameId::DunderFile, &mut || {
                read(spec, crate::NameId::Origin).map(ExceptionValue::into_bits)
            })?;
        }
        if !crate::object::ops_sys::runtime_target_at_least(py, 3, 15)
            && should_set(crate::NameId::DunderCached)?
        {
            let cached = read(spec, crate::NameId::Cached)?;
            if !obj_from_bits(cached.bits()).is_none() {
                assign(crate::NameId::DunderCached, &mut || {
                    read(spec, crate::NameId::Cached).map(ExceptionValue::into_bits)
                })?;
            }
        }
    }
    Ok(())
}

pub(in super::super) fn importlib_module_from_spec_impl(_py: &PyToken<'_>, spec_bits: u64) -> u64 {
    let loader_name = crate::NameId::Loader.bits(_py);
    if loader_name == 0 {
        return MoltObject::none().bits();
    }
    let create_module_name = crate::NameId::CreateModule.bits(_py);
    if create_module_name == 0 {
        return MoltObject::none().bits();
    }
    use crate::builtins::exceptions::ExceptionValue;
    let spec = ExceptionValue::pin(_py, spec_bits);
    let read_loader = || -> Result<ExceptionValue<'_, '_>, u64> {
        let bits = crate::builtins::attributes::get_attr_name(_py, spec.bits(), loader_name)
            .map_err(|()| MoltObject::none().bits())?;
        Ok(ExceptionValue::adopt(_py, bits))
    };
    let mut module_bits = MoltObject::none().bits();
    let out = (|| -> Result<u64, u64> {
        let mut shared_extension = false;
        let present = {
            let loader = read_loader()?;
            crate::builtins::types::runs_native_create(_py, loader.bits())?
                || getattr_optional_bits(_py, loader.bits(), create_module_name)?
                    .map(|bits| ExceptionValue::adopt(_py, bits))
                    .is_some()
        };
        // hasattr and invocation are independent descriptor observations.
        // A present None/non-callable reaches the normal call error.
        let loader = present.then(&read_loader).transpose()?;
        let direct = match &loader {
            Some(loader) => crate::builtins::types::runs_native_create(_py, loader.bits())?,
            None => false,
        };
        if direct {
            // The native body leaves the module to this caller.
        } else if let Some(loader) = loader {
            let create = ExceptionValue::adopt(
                _py,
                crate::builtins::attributes::get_attr_name(_py, loader.bits(), create_module_name)
                    .map_err(|()| MoltObject::none().bits())?,
            );
            shared_extension =
                crate::builtins::types::compiled_loader::is_canonical_extension_alias_create(
                    _py,
                    loader.bits(),
                    create.bits(),
                );
            drop(loader);
            let created = unsafe { call_callable1(_py, create.bits(), spec.bits()) };
            if exception_pending(_py) {
                molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(_py, created));
                return Err(MoltObject::none().bits());
            }
            module_bits = created;
        } else {
            let exec_name = crate::NameId::ExecModule.bits(_py);
            if exec_name == 0 {
                return Err(MoltObject::none().bits());
            }
            let present = {
                let loader = read_loader()?;
                getattr_optional_bits(_py, loader.bits(), exec_name)?
                    .map(|bits| ExceptionValue::adopt(_py, bits))
                    .is_some()
            };
            if present {
                return Err(raise_exception::<_>(
                    _py,
                    BuiltinExc::ImportError,
                    "loaders that define exec_module() must also define create_module()",
                ));
            }
        }

        if obj_from_bits(module_bits).is_none() {
            let name = crate::builtins::module_table::spec_name(_py, spec.bits())?;
            module_bits = crate::molt_module_new_attached_body(_py, name.bits());
            if exception_pending(_py) {
                return Err(MoltObject::none().bits());
            }
        }

        if !shared_extension {
            importlib_init_module_attrs_impl(_py, spec_bits, module_bits, false)?;
        }
        Ok(module_bits)
    })();

    let result = match out {
        Ok(bits) => bits,
        Err(err) => {
            if !obj_from_bits(module_bits).is_none() {
                molt_cpython_abi::api::errors::with_preserved_error(|| {
                    dec_ref_bits(_py, module_bits)
                });
            }
            err
        }
    };
    molt_cpython_abi::api::errors::with_preserved_error(|| drop(spec));
    result
}

pub(super) fn importlib_module_dict_ptr_for_state(
    _py: &PyToken<'_>,
    module_bits: u64,
) -> Result<*mut u8, u64> {
    let Some(module_ptr) = obj_from_bits(module_bits).as_ptr() else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "module state expects module object",
        ));
    };
    if unsafe { object_type_id(module_ptr) } != TYPE_ID_MODULE {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "module state expects module object",
        ));
    }
    let dict_bits = unsafe { module_dict_bits(module_ptr) };
    let Some(dict_ptr) = obj_from_bits(dict_bits).as_ptr() else {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "module dict missing",
        ));
    };
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        return Err(raise_exception::<_>(
            _py,
            BuiltinExc::TypeError,
            "module dict missing",
        ));
    }
    Ok(dict_ptr)
}

pub(crate) fn molt_importlib_spec_from_file_location_payload_attached_body(
    _py: &crate::PyToken<'_>,
    path_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let path = match string_arg_from_bits(_py, path_bits, "path") {
            Ok(value) => value,
            Err(bits) => return bits,
        };
        let payload = importlib_spec_from_file_location_payload(&path);
        let path_bits = match alloc_str_bits(_py, &payload.path) {
            Ok(bits) => bits,
            Err(err) => return err,
        };
        let package_root_bits = match payload.package_root.as_deref() {
            Some(root) => match alloc_str_bits(_py, root) {
                Ok(bits) => bits,
                Err(err) => {
                    dec_ref_bits(_py, path_bits);
                    return err;
                }
            },
            None => MoltObject::none().bits(),
        };
        let is_package_bits = MoltObject::from_bool(payload.is_package).bits();
        let keys_and_values: [(&[u8], u64); 3] = [
            (b"path", path_bits),
            (b"is_package", is_package_bits),
            (b"package_root", package_root_bits),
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

include!("../../attached_exports_generated/builtins/platform_importlib_ffi/metadata_spec.rs");
