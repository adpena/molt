//! Runtime-owned compiled import loaders.
//!
//! Generated module metadata needs the loader before `importlib.machinery`
//! exists. These ordinary heap classes are the authority shared by that
//! metadata, importlib and the machinery facade.

use super::*;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::builtins::functions::native_callable::NativeCallableKind;
use molt_codegen_abi::{CompiledExtensionLoaderPayload, NamespaceRegistryRow};

use super::pinned_members::{NativeBody, positional, publish_pinned_members};
use crate::intrinsics::generated::IntrinsicDefaultValue;
use crate::intrinsics::public_objects_generated::PublicObjectId;
use crate::intrinsics::public_objects_generated::PublicSignatureSpec;

pub(super) fn loader_class_module(
    py: &PyToken<'_>,
    dict_ptr: *mut u8,
    module: crate::NameId,
) -> bool {
    let Some(bits) = module.owned_bits(py) else {
        return false;
    };
    let published = set_class_method(py, dict_ptr, crate::NameId::DunderModule, bits);
    dec_ref_bits(py, bits);
    published
}

/// `find_spec(cls, fullname, path=None, target=None)`.
const FIND_SPEC: PublicSignatureSpec = PublicSignatureSpec {
    defaults: &[IntrinsicDefaultValue::None, IntrinsicDefaultValue::None],
    ..positional(&[b"cls", b"fullname", b"path", b"target"])
};

fn configure_compiled_loader_methods(py: &PyToken<'_>, class_bits: u64, dict_ptr: *mut u8) -> bool {
    let methods = [
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::CreateModule,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_importlib_compiled_loader_create_module),
            2,
            RuntimeMethodSignature::new(&[b"self", b"_spec"], false, false),
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::ExecModule,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_importlib_compiled_loader_exec_module),
            2,
            RuntimeMethodSignature::new(&[b"self", b"module"], false, false),
        ),
        RuntimeClassMethodSpec::with_signature(
            crate::NameId::LoadModule,
            NativeCallableKind::MethodDescriptor,
            fn_ref!(molt_importlib_compiled_loader_load_module),
            2,
            RuntimeMethodSignature::new(&[b"self", b"fullname"], false, false),
        ),
    ];
    // 3.15 removed `load_module`, the last row.
    let kept = methods.len() - usize::from(crate::object::ops_sys::runtime_target_minor(py) >= 15);
    loader_class_module(py, dict_ptr, crate::NameId::ImportlibMachinery)
        && configure_runtime_class_methods(py, class_bits, dict_ptr, &methods[..kept])
}

/// CPython's two importers are never instantiated: their loader methods are
/// static, and `load_module` is a class method that 3.15 removed.
fn compiled_loader_derived_class(py: &PyToken<'_>, frozen: bool) -> u64 {
    let state = types_state(py);
    // Molt has no frozen bytecode: PathFinder serves CPython's frozen names.
    let (slot, name, identity, find_spec, create_module, exec_module) = if frozen {
        (
            &state.compiled_loader_frozen_class,
            crate::NameId::FrozenImporter,
            PublicObjectId::ImportlibFrozenImporterType,
            fn_ref!(molt_importlib_frozen_importer_find_spec),
            fn_ref!(molt_importlib_frozen_importer_create_module),
            fn_ref!(molt_importlib_frozen_importer_exec_module),
        )
    } else {
        (
            &state.compiled_loader_builtin_class,
            crate::NameId::BuiltinImporter,
            PublicObjectId::ImportlibBuiltinImporterType,
            fn_ref!(molt_importlib_compiled_loader_find_spec),
            fn_ref!(molt_importlib_importer_create_module),
            fn_ref!(molt_importlib_importer_exec_module),
        )
    };
    init_cached_runtime_class_configured(
        py,
        slot,
        name.as_str(),
        RuntimeClassLayout::PYTHON_HEAP_DICT,
        |_, dict_ptr| {
            loader_class_module(py, dict_ptr, crate::NameId::FrozenImportlib)
                && publish_pinned_members(
                    py,
                    identity,
                    dict_ptr,
                    &[
                        NativeBody::new(crate::NameId::FindSpec, find_spec, FIND_SPEC),
                        NativeBody::new(
                            crate::NameId::CreateModule,
                            create_module,
                            positional(&[b"spec"]),
                        ),
                        NativeBody::new(
                            crate::NameId::ExecModule,
                            exec_module,
                            positional(&[b"module"]),
                        ),
                        NativeBody::new(
                            crate::NameId::LoadModule,
                            fn_ref!(molt_importlib_importer_load_module),
                            positional(if frozen {
                                &[b"cls", b"fullname"]
                            } else {
                                &[b"self", b"fullname"]
                            }),
                        ),
                    ],
                )
        },
    )
}

pub(crate) fn compiled_loader_builtin_class(py: &PyToken<'_>) -> u64 {
    compiled_loader_derived_class(py, false)
}

pub(crate) fn compiled_loader_frozen_class(py: &PyToken<'_>) -> u64 {
    compiled_loader_derived_class(py, true)
}

pub(crate) fn molt_importlib_frozen_importer_find_spec_attached_body(
    _py: &crate::PyToken<'_>,
    _class_bits: u64,
    _fullname_bits: u64,
    _path_bits: u64,
    _target_bits: u64,
) -> u64 {
    MoltObject::none().bits()
}

/// CPython's `_frozen_importlib_external.PathFinder`, seeded into
/// `sys.meta_path` at bootstrap. The bodies live with the import helpers in
/// `platform_importlib_ffi/path_finder.rs`.
pub(crate) fn path_finder_class(py: &PyToken<'_>) -> u64 {
    let state = types_state(py);
    init_cached_runtime_class_configured(
        py,
        &state.path_finder_class,
        crate::NameId::PathFinder.as_str(),
        RuntimeClassLayout::PYTHON_HEAP_DICT,
        |_, dict_ptr| {
            loader_class_module(py, dict_ptr, crate::NameId::FrozenImportlibExternal)
                && publish_pinned_members(
                    py,
                    PublicObjectId::ImportlibPathFinderType,
                    dict_ptr,
                    &[
                        NativeBody::new(
                            crate::NameId::FindSpec,
                            fn_ref!(molt_importlib_path_finder_find_spec),
                            FIND_SPEC,
                        ),
                        NativeBody::new(
                            crate::NameId::PrivateGetSpec,
                            fn_ref!(molt_importlib_path_finder_get_spec),
                            PublicSignatureSpec {
                                defaults: &[IntrinsicDefaultValue::None],
                                ..FIND_SPEC
                            },
                        ),
                        NativeBody::new(
                            crate::NameId::PrivatePathHooks,
                            fn_ref!(molt_importlib_path_finder_path_hooks),
                            positional(&[b"path"]),
                        ),
                        NativeBody::new(
                            crate::NameId::PrivatePathImporterCache,
                            fn_ref!(molt_importlib_path_finder_path_importer_cache),
                            positional(&[b"cls", b"path"]),
                        ),
                        NativeBody::new(
                            crate::NameId::InvalidateCaches,
                            fn_ref!(molt_importlib_path_finder_invalidate_caches),
                            positional(&[]),
                        ),
                    ],
                )
        },
    )
}

/// A method of the image finder.
struct ImageFinderMethod<'a> {
    name: crate::NameId,
    body: crate::builtins::functions::RuntimeCallableRef,
    arguments: &'a [&'a [u8]],
    defaults: &'a [u64],
    /// The first minor version of Python 3 that has it.
    since: i64,
}

/// The path-entry finder of a directory that holds compiled modules. CPython
/// has no such class. It is not a `FileFinder`: `pkgutil` would then list the
/// disk. The bodies are in `platform_importlib_ffi/image_finder.rs`.
pub(crate) fn image_finder_class(py: &PyToken<'_>) -> u64 {
    let none = MoltObject::none().bits();
    let optional = [none];
    let methods: [ImageFinderMethod; 5] = [
        ImageFinderMethod {
            name: crate::NameId::FindSpec,
            body: fn_ref!(molt_importlib_image_finder_find_spec),
            arguments: &[b"self", b"fullname", b"target"],
            defaults: &optional,
            since: 12,
        },
        ImageFinderMethod {
            name: crate::NameId::IterModules,
            body: fn_ref!(molt_importlib_image_finder_iter_modules),
            arguments: &[b"self", b"prefix"],
            defaults: &optional,
            since: 12,
        },
        ImageFinderMethod {
            name: crate::NameId::InvalidateCaches,
            body: fn_ref!(molt_importlib_image_finder_invalidate_caches),
            arguments: &[b"self"],
            defaults: &[],
            since: 12,
        },
        // PathFinder.discover is new in 3.15.
        ImageFinderMethod {
            name: crate::NameId::Discover,
            body: fn_ref!(molt_importlib_image_finder_discover),
            arguments: &[b"self", b"parent"],
            defaults: &optional,
            since: 15,
        },
        ImageFinderMethod {
            name: crate::NameId::PrivateFindChildren,
            body: fn_ref!(molt_importlib_image_finder_find_children),
            arguments: &[b"self"],
            defaults: &[],
            since: 15,
        },
    ];
    let minor = crate::object::ops_sys::runtime_target_minor(py);
    init_cached_runtime_class_configured(
        py,
        &types_state(py).image_finder_class,
        crate::NameId::MoltImageFinder.as_str(),
        RuntimeClassLayout::PYTHON_HEAP_DICT,
        |class_bits, dict_ptr| {
            loader_class_module(py, dict_ptr, crate::NameId::ImportlibMachinery)
                && methods
                    .into_iter()
                    .filter(|method| minor >= method.since)
                    .all(|method| {
                        let function = crate::builtins::methods::builtin_func_bits_with_signature(
                            py,
                            NativeCallableSpec::declared(
                                NativeCallableKind::MethodDescriptor,
                                class_bits,
                                method.name,
                            ),
                            method.body,
                            method.arguments.len() as u64,
                            method.defaults,
                            0,
                            method.arguments,
                            false,
                            false,
                        );
                        set_class_method(py, dict_ptr, method.name, function)
                    })
        },
    )
}

pub(crate) fn is_image_finder(py: &PyToken<'_>, finder: u64) -> bool {
    let class = types_state(py)
        .image_finder_class
        .load(AtomicOrdering::Acquire);
    class != 0 && type_of_bits(py, finder) == class
}

/// Run a compiled body in the namespace of `module`. Its metadata stays.
pub(super) fn execute_body_in(
    py: &PyToken<'_>,
    body: &str,
    run_name: &str,
    module_bits: u64,
) -> u64 {
    match crate::builtins::modules::execute_compiled_module(
        py,
        body,
        run_name,
        None,
        false,
        crate::builtins::modules::ExecutionMetadata::LoaderNamespace { module_bits },
    ) {
        Ok(executed) => {
            dec_ref_bits(py, executed);
            MoltObject::none().bits()
        }
        Err(error) => error.into_import_error(py, body),
    }
}

/// The loader of a body that has no source file: a C extension, or the provider
/// of its exports. The registry row lives in a private word of an exact
/// non-subclassable loader. Public ModuleSpec.name mutations do not retarget executable linkage.
fn compiled_extension_loader(py: &PyToken<'_>, requested: NamespaceRegistryRow) -> u64 {
    let class = init_cached_runtime_class_configured(
        py,
        &types_state(py).compiled_extension_loader_class,
        crate::NameId::MoltExtensionLoader.as_str(),
        RuntimeClassLayout {
            semantics: ClassSemanticPolicy::heap(true, false),
            native_module: None,
            layout_size: CompiledExtensionLoaderPayload::INSTANCE_BYTES as i64,
            native_state: Some(crate::object::ObjectShapeId::Plain),
            native_slots: None,
        },
        // The canonical immutable class has only canonical built-in bases.
        |class_bits, dict_ptr| configure_compiled_loader_methods(py, class_bits, dict_ptr),
    );
    let Some(class_ptr) = obj_from_bits(class).as_ptr() else {
        return MoltObject::none().bits();
    };
    let loader = unsafe { alloc_instance_for_class(py, class_ptr) };
    if let Some(ptr) = obj_from_bits(loader).as_ptr() {
        unsafe {
            ptr.cast::<CompiledExtensionLoaderPayload>()
                .write(CompiledExtensionLoaderPayload { requested })
        };
    }
    loader
}

/// The loader of row `name`, which has no source file (owned).
#[cfg(test)]
pub(crate) fn loader_of_row(py: &PyToken<'_>, name: &str) -> u64 {
    let id = crate::builtins::module_table::module_registry()
        .and_then(|registry| registry.id_of(name))
        .expect("a test registry row");
    compiled_extension_loader(
        py,
        NamespaceRegistryRow::new(id as usize).expect("row word"),
    )
}

/// The row that a loader of `compiled_extension_loader` holds.
fn compiled_loader_row(py: &PyToken<'_>, loader: u64) -> Option<NamespaceRegistryRow> {
    let class = types_state(py)
        .compiled_extension_loader_class
        .load(AtomicOrdering::Acquire);
    let ptr = obj_from_bits(loader).as_ptr()?;
    if class == 0 || unsafe { crate::object::object_class_bits(ptr) } != class {
        return None;
    }
    Some(unsafe { (*ptr.cast::<CompiledExtensionLoaderPayload>()).requested })
}

pub(crate) fn extension_for_compiled_loader(
    py: &PyToken<'_>,
    loader: u64,
) -> Option<crate::builtins::module_table::CompiledExtension> {
    compiled_loader_row(py, loader)
        .and_then(crate::builtins::module_table::compiled_extension_for_row)
}

pub(crate) fn is_canonical_extension_alias_create(
    py: &PyToken<'_>,
    loader: u64,
    callable: u64,
) -> bool {
    if !extension_for_compiled_loader(py, loader).is_some_and(|extension| extension.is_alias()) {
        return false;
    }
    // Heap loader instances may shadow create_module. Inspect the actual
    // bound callable without another attribute read or Python callback.
    obj_from_bits(callable).as_ptr().is_some_and(|ptr| unsafe {
        object_type_id(ptr) == crate::TYPE_ID_BOUND_METHOD
            && crate::bound_method_self_bits(ptr) == loader
            && crate::call::type_policy::callable_matches_runtime_symbol(
                Some(callable),
                fn_key!(molt_importlib_compiled_loader_create_module),
            )
    })
}

/// The row of `name` in the application catalog, unless this program must not
/// see the provider. Describing a compiled module neither initializes it nor
/// publishes into `sys.modules`.
fn catalog_row(
    py: &PyToken<'_>,
    name: &str,
) -> Option<crate::builtins::module_table::CompiledModuleSpec> {
    crate::builtins::module_table::module_registry()?
        .compiled_spec(name)
        .filter(|row| program_sees(py, row))
}

/// Whether the target has the provider of a row. A user source with the same
/// name is not the Molt stdlib provider.
pub(crate) fn program_sees(
    py: &PyToken<'_>,
    row: &crate::builtins::module_table::CompiledModuleSpec,
) -> bool {
    use crate::builtins::platform::{KnownImportAbsence, known_import_absence};
    !(row.is_stdlib_provider
        && matches!(
            known_import_absence(py, row.provider_name),
            Some(KnownImportAbsence::Provider(_))
        ))
}

/// `BuiltinImporter.find_spec`: the modules that CPython implements in C. The
/// descriptor binds subclasses normally, and the spec keeps this class.
pub(crate) fn molt_importlib_compiled_loader_find_spec_attached_body(
    _py: &crate::PyToken<'_>,
    _class_bits: u64,
    fullname_bits: u64,
    _path_bits: u64,
    _target_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(name) = string_obj_to_owned(obj_from_bits(fullname_bits)) else {
            return raise_exception::<_>(py, BuiltinExc::TypeError, "module name must be str");
        };
        if !catalog_row(py, &name).is_some_and(|row| row.is_builtin) {
            return MoltObject::none().bits();
        }
        super::builtin_module_spec(py, fullname_bits).unwrap_or_else(|| MoltObject::none().bits())
    })
}

/// What `PathFinder` finds for a module that the build compiled from a file, a
/// namespace package or a linked extension (owned). A built-in module is not on
/// a path. The walk decides for the program entry: its file can have another
/// name than `__main__`.
pub(crate) fn path_catalog_spec(
    py: &PyToken<'_>,
    fullname_bits: u64,
    name: &str,
) -> Result<Option<u64>, u64> {
    let is_entry = crate::builtins::module_table::module_registry().is_some_and(|registry| {
        registry
            .id_of(name)
            .is_some_and(|id| registry.is_program_entry(id))
    });
    let Some(row) = catalog_row(py, name).filter(|row| !row.is_builtin && !is_entry) else {
        return Ok(None);
    };
    if let Some(portions) = row.namespace_portions {
        return crate::builtins::platform::compiled_namespace_spec(py, fullname_bits, portions)
            .map(Some);
    }
    let spec = compiled_module_spec(py, fullname_bits, name, row);
    if exception_pending(py) {
        return Err(MoltObject::none().bits());
    }
    Ok(Some(spec))
}

/// The owned spec of the module that a registry row describes, as the default
/// finders give it. A body that starts without a finder walk gets the same one.
pub(crate) fn compiled_module_spec(
    py: &PyToken<'_>,
    fullname_bits: u64,
    name: &str,
    metadata: crate::builtins::module_table::CompiledModuleSpec,
) -> u64 {
    let origin = metadata.origin;
    compiled_module_spec_at(py, fullname_bits, name, metadata, origin)
}

/// The same spec from a finder that spells the file of the row `origin`.
pub(crate) fn compiled_module_spec_at(
    py: &PyToken<'_>,
    fullname_bits: u64,
    name: &str,
    metadata: crate::builtins::module_table::CompiledModuleSpec,
    origin: &str,
) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        if metadata.is_builtin {
            return super::builtin_module_spec(py, fullname_bits)
                .unwrap_or_else(|| MoltObject::none().bits());
        }
        let is_package = metadata.is_package;
        let origin_ptr = alloc_string(py, origin.as_bytes());
        if origin_ptr.is_null() {
            return MoltObject::none().bits();
        }
        let origin_bits = MoltObject::from_ptr(origin_ptr).bits();
        let loader = if metadata.has_location {
            super::source_loader::source_file_loader(py, fullname_bits, origin_bits)
        } else {
            let row = crate::builtins::module_table::module_registry()
                .and_then(|registry| NamespaceRegistryRow::new(registry.id_of(name)? as usize));
            Ok(crate::builtins::exceptions::ExceptionValue::adopt(
                py,
                row.map_or(MoltObject::none().bits(), |row| {
                    compiled_extension_loader(py, row)
                }),
            ))
        };
        let loader = match loader {
            Ok(loader) => loader,
            Err(error) => {
                dec_ref_bits(py, origin_bits);
                return error;
            }
        };
        if loader.bits() == 0 || obj_from_bits(loader.bits()).is_none() || exception_pending(py) {
            dec_ref_bits(py, origin_bits);
            return MoltObject::none().bits();
        }
        let spec = super::module_spec::alloc_module_spec(
            py,
            fullname_bits,
            loader.bits(),
            origin_bits,
            MoltObject::from_bool(is_package).bits(),
        );
        dec_ref_bits(py, origin_bits);
        let Some(spec_bits) = spec else {
            return MoltObject::none().bits();
        };
        if metadata.has_location {
            let Some(key) = crate::NameId::HasLocation.owned_bits(py) else {
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            };
            let located = crate::builtins::attributes::mutate_attr_name(
                py,
                spec_bits,
                key,
                crate::builtins::attr::DescriptorMutation::Set(MoltObject::from_bool(true).bits()),
                molt_cpython_abi::hooks::AttributeMutation::Normal,
            );
            dec_ref_bits(py, key);
            if located.is_err() {
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            }
        }
        // A static extension package has a descriptive origin rather than a
        // directory. Leave its canonical empty locations intact; never insert
        // an empty path (which would accidentally authorize cwd discovery).
        if is_package
            && let Some(root) = std::path::Path::new(origin).parent()
            && !root.as_os_str().is_empty()
        {
            let root_text = root.to_string_lossy();
            let root_ptr = alloc_string(py, root_text.as_bytes());
            if root_ptr.is_null() {
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            }
            let root_bits = MoltObject::from_ptr(root_ptr).bits();
            let paths = alloc_list(py, &[root_bits]);
            dec_ref_bits(py, root_bits);
            if paths.is_null() {
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            }
            let paths_bits = MoltObject::from_ptr(paths).bits();
            let Some(attr) = crate::NameId::SubmoduleSearchLocations.owned_bits(py) else {
                dec_ref_bits(py, paths_bits);
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            };
            let result = molt_set_attr_name_attached_body(py, spec_bits, attr, paths_bits);
            dec_ref_bits(py, attr);
            dec_ref_bits(py, paths_bits);
            dec_ref_bits(py, result);
            if exception_pending(py) {
                dec_ref_bits(py, spec_bits);
                return MoltObject::none().bits();
            }
        }
        spec_bits
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_builtin_importer_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, compiled_loader_builtin_class(py))
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_frozen_importer_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, compiled_loader_frozen_class(py))
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_path_finder_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, path_finder_class(py))
    })
}

pub(crate) fn molt_importlib_compiled_loader_create_module_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    spec_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        extension_for_compiled_loader(py, self_bits).map_or_else(
            || MoltObject::none().bits(),
            |extension| extension.create(py, spec_bits),
        )
    })
}

#[cfg(test)]
fn attr_or_none(py: &PyToken<'_>, target: u64, name: &[u8]) -> Option<u64> {
    let attr = dynamic_attr_name_bits(py, name)?;
    let bits = molt_getattr_builtin_attached_body(py, target, attr, MoltObject::none().bits());
    dec_ref_bits(py, attr);
    if exception_pending(py) {
        if !obj_from_bits(bits).is_none() {
            dec_ref_bits(py, bits);
        }
        None
    } else {
        Some(bits)
    }
}

pub(crate) fn molt_importlib_compiled_loader_exec_module_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    module_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        match extension_for_compiled_loader(py, self_bits) {
            Some(extension) => extension.exec(py, module_bits),
            None => match compiled_loader_row(py, self_bits)
                .and_then(NamespaceRegistryRow::index)
                .zip(crate::builtins::module_table::module_registry())
            {
                Some((row, registry)) => exec_row(py, registry.name_of(row as u32), module_bits),
                None => raise_exception::<_>(
                    py,
                    BuiltinExc::SystemError,
                    "an extension loader has no registry row",
                ),
            },
        }
    })
}

/// `_new_module(spec.name)`. The spec's own name decides, as in CPython.
fn module_of_spec(py: &PyToken<'_>, name: u64) -> u64 {
    unsafe {
        crate::call::dispatch::call_callable1(
            py,
            crate::builtins::classes::builtin_classes(py).module,
            name,
        )
    }
}

/// `sys` or `builtins` for a program that took it out of `sys.modules`. Neither
/// initializes twice: `_imp.create_builtin` puts a new module there, with a copy
/// of what the module's definition holds. The state of the interpreter is no
/// part of that: of `sys` only its functions are there, and `builtins` lacks
/// `open`, which `_io` adds, and what `site` adds. A value names its module; one
/// without a module is a constant of `builtins`. The copy comes from what the
/// interpreter's module holds now, so it lacks a function that the program
/// replaced there and has a constant that the program added.
fn core_module_again(
    py: &PyToken<'_>,
    role: crate::builtins::module_table::ModuleNamespaceRole,
    own: &str,
    name: u64,
) -> Option<u64> {
    use crate::builtins::exceptions::ExceptionValue;
    use crate::builtins::module_table::{self, ModuleNamespaceRole};
    use crate::object::ops_dict::{DictSnapshotKind, dict_snapshot};
    let state_is_apart = role == ModuleNamespaceRole::Sys;
    let source = if state_is_apart {
        let sys = crate::builtins::modules::interpreter_sys_module(py)?;
        unsafe { crate::module_dict_bits(obj_from_bits(sys).as_ptr()?) }
    } else {
        module_table::interpreter_builtins_dictionary(py)?
    };
    let source = obj_from_bits(source).as_ptr()?;
    let modules = obj_from_bits(module_table::existing_module_dictionary(py)?).as_ptr()?;
    let module = ExceptionValue::adopt(py, module_of_spec(py, name));
    let target = unsafe { crate::module_dict_bits(obj_from_bits(module.bits()).as_ptr()?) };
    let target = obj_from_bits(target).as_ptr()?;
    // The text of an attribute, `Some(None)` where it is absent, None: an error.
    let read = |object: u64, attribute: crate::NameId| match crate::lookup_attribute(
        py,
        object,
        attribute.bits(py),
    ) {
        crate::AttributeLookup::Found(bits) => {
            let value = ExceptionValue::adopt(py, bits);
            Some(string_obj_to_owned(obj_from_bits(value.bits())))
        }
        crate::AttributeLookup::Missing => Some(None),
        crate::AttributeLookup::Error => None,
    };
    let entries = unsafe { dict_snapshot(py, source, DictSnapshotKind::Entries) }?;
    for &[key, value] in entries.as_chunks::<2>().0 {
        let is_function = obj_from_bits(value)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_FUNCTION);
        let defined = match read(value, crate::NameId::DunderModule)? {
            Some(module) if module != own => false,
            Some(_) if is_function => {
                read(value, crate::NameId::DunderName)? == string_obj_to_owned(obj_from_bits(key))
            }
            _ => !state_is_apart && !is_function,
        };
        if defined && !unsafe { crate::dict_set_in_place(py, target, key, value) } {
            return None;
        }
    }
    let none = MoltObject::none().bits();
    let doc = crate::NameId::DunderDoc.bits(py);
    let made = unsafe {
        let text = crate::dict_get_in_place(py, source, doc).ok()?;
        crate::dict_set_in_place(py, target, doc, text.unwrap_or(none))
            && crate::dict_set_in_place(py, target, crate::NameId::DunderSpec.bits(py), none)
            && crate::dict_set_in_place(py, modules, name, module.bits())
    };
    made.then(|| module.into_bits())
}

/// `BuiltinImporter.create_module`. For `sys` and `builtins` it returns the
/// module that `sys.modules` holds.
pub(crate) fn molt_importlib_importer_create_module_attached_body(
    _py: &crate::PyToken<'_>,
    spec_bits: u64,
) -> u64 {
    use crate::builtins::module_table::{
        ModuleNamespaceRole, define_builtin_module, module_lookup, spec_name,
    };
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let Ok(name) = spec_name(py, spec_bits) else {
            return none;
        };
        let text = string_obj_to_owned(obj_from_bits(name.bits()));
        let provided = crate::builtins::platform::builtin_module_names(
            crate::object::ops_sys::runtime_target_minor(py),
        );
        let is_builtin = |text: &str| {
            provided.contains(&text) || catalog_row(py, text).is_some_and(|row| row.is_builtin)
        };
        let Some(text) = text.filter(|text| is_builtin(text)) else {
            let mut message = crate::format_obj(py, obj_from_bits(name.bits())).into_bytes();
            if exception_pending(py) {
                return none;
            }
            message.extend_from_slice(b" is not a built-in module");
            return crate::builtins::exceptions::raise_import_error(
                py,
                &message,
                name.bits(),
                none,
                none,
            );
        };
        if let Some(role @ (ModuleNamespaceRole::Sys | ModuleNamespaceRole::Builtins)) =
            ModuleNamespaceRole::from_name(&text)
        {
            return match module_lookup(py, &text) {
                Ok(Some(module)) => module,
                Ok(None) => core_module_again(py, role, &text, name.bits()).unwrap_or(none),
                Err(error) => error,
            };
        }
        let module = module_of_spec(py, name.bits());
        if exception_pending(py) {
            return none;
        }
        let module = crate::builtins::exceptions::ExceptionValue::adopt(py, module);
        if define_builtin_module(&text, module.bits()) {
            return module.into_bits();
        }
        // The name is one of `sys.builtin_module_names`, but the build linked no
        // body. An empty module would hide that. 3.15 has this error for a
        // listed name without an initializer.
        crate::builtins::exceptions::raise_module_not_found(
            py,
            format!("{text} module not found").as_bytes(),
            name.bits(),
        )
    })
}

/// `FrozenImporter.create_module`: a new module, with `__file__` when the
/// loader state names one.
pub(crate) fn molt_importlib_frozen_importer_create_module_attached_body(
    _py: &crate::PyToken<'_>,
    spec_bits: u64,
) -> u64 {
    use crate::builtins::exceptions::ExceptionValue;
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let Ok(name) = crate::builtins::module_table::spec_name(py, spec_bits) else {
            return none;
        };
        let module = module_of_spec(py, name.bits());
        if exception_pending(py) {
            return none;
        }
        let module = ExceptionValue::adopt(py, module);
        let read = |object: u64, name: crate::NameId| {
            crate::builtins::attributes::get_attr_name(py, object, name.bits(py))
                .map(|bits| ExceptionValue::adopt(py, bits))
        };
        let filename = read(spec_bits, crate::NameId::LoaderState)
            .and_then(|state| read(state.bits(), crate::NameId::Filename));
        let Ok(filename) = filename else {
            if !crate::builtins::attr::clear_attribute_error_if_pending(py) {
                return none;
            }
            return module.into_bits();
        };
        match crate::object::ops::truth_value(py, obj_from_bits(filename.bits())) {
            Ok(true) => {
                let _ = crate::molt_set_attr_name_attached_body(
                    py,
                    module.bits(),
                    crate::NameId::DunderFile.bits(py),
                    filename.bits(),
                );
            }
            Ok(false) => {}
            Err(_) => return none,
        }
        if exception_pending(py) {
            return none;
        }
        module.into_bits()
    })
}

/// `BuiltinImporter.exec_module`. As `_imp.exec_builtin`, it asks the module
/// alone, and does nothing for one that is not built in or whose body has run.
pub(crate) fn molt_importlib_importer_exec_module_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        match crate::builtins::module_table::enter_builtin_body(module_bits) {
            Some(name) => exec_row(py, name, module_bits),
            None => MoltObject::none().bits(),
        }
    })
}

/// `FrozenImporter.exec_module`. No module of this program is frozen, so
/// `_imp.get_frozen_object` has no answer.
pub(crate) fn molt_importlib_frozen_importer_exec_module_attached_body(
    _py: &crate::PyToken<'_>,
    module_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let spec = crate::NameId::DunderSpec.bits(py);
        let Ok(spec) = crate::builtins::attributes::get_attr_name(py, module_bits, spec) else {
            return none;
        };
        let spec = crate::builtins::exceptions::ExceptionValue::adopt(py, spec);
        let name = match crate::builtins::module_table::spec_name(py, spec.bits()) {
            Ok(name) => name,
            Err(error) => return error,
        };
        let quoted = crate::object::ops_format::format_obj_bytes(py, obj_from_bits(name.bits()));
        if exception_pending(py) {
            return none;
        }
        let message = [b"No such frozen object named ".as_slice(), &quoted].concat();
        crate::builtins::exceptions::raise_import_error(py, &message, name.bits(), none, none)
    })
}

/// Run the body of row `name` in the namespace of `module`.
fn exec_row(py: &PyToken<'_>, name: &str, module: u64) -> u64 {
    execute_body_in(py, name, name, module)
}

/// The first statement of `_load_module_shim`, to 3.14. False: a filter made
/// the warning an error.
fn warn_load_module(py: &PyToken<'_>) -> bool {
    let site = crate::builtins::warnings_ext::PinnedWarnSite {
        root: molt_runtime_core::RuntimeRoot::PrivateFrozenImportlib,
        filename: "<frozen importlib._bootstrap>",
        lineno: if crate::object::ops_sys::runtime_target_minor(py) < 14 {
            530
        } else {
            533
        },
    };
    crate::builtins::warnings_ext::emit_pinned_warning(
        py,
        &site,
        BuiltinExc::DeprecationWarning,
        "the load_module() method is deprecated and slated for removal in Python 3.15; \
         use exec_module() instead",
    )
}

/// The rest of `_load_module_shim(loader, fullname)`, with the spec that the
/// loader makes.
fn load_module_with(py: &PyToken<'_>, loader: u64, fullname: u64, spec: u64) -> u64 {
    let result = crate::builtins::platform::molt_importlib_load_module_from_spec_attached_body(
        py, loader, fullname, spec,
    );
    molt_cpython_abi::api::errors::with_preserved_error(|| dec_ref_bits(py, spec));
    result
}

/// `load_module` of the two importers, to 3.14. The loader itself then refuses
/// a module of another kind, as in CPython.
pub(crate) fn molt_importlib_importer_load_module_attached_body(
    _py: &crate::PyToken<'_>,
    class_bits: u64,
    fullname_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        if !warn_load_module(py) {
            return none;
        }
        match super::module_spec::alloc_module_spec(py, fullname_bits, class_bits, none, none) {
            Some(spec) => load_module_with(py, class_bits, fullname_bits, spec),
            None => none,
        }
    })
}

/// `load_module` of an extension loader: the spec of the row that it holds.
pub(crate) fn molt_importlib_compiled_loader_load_module_attached_body(
    _py: &crate::PyToken<'_>,
    self_bits: u64,
    fullname_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let none = MoltObject::none().bits();
        let row = compiled_loader_row(py, self_bits)
            .and_then(NamespaceRegistryRow::index)
            .zip(crate::builtins::module_table::module_registry())
            .and_then(|(row, registry)| {
                let name = registry.name_of(row as u32);
                Some((name, registry.compiled_spec(name)?))
            });
        let Some((name, metadata)) = row else {
            return raise_exception::<_>(
                py,
                BuiltinExc::SystemError,
                "an extension loader has no registry row",
            );
        };
        if string_obj_to_owned(obj_from_bits(fullname_bits)).as_deref() != Some(name) {
            let text =
                |bits| crate::object::ops_format::format_obj_str_bytes(py, obj_from_bits(bits));
            let message = [
                b"loader for ".as_slice(),
                name.as_bytes(),
                b" cannot handle ",
                &text(fullname_bits),
            ]
            .concat();
            if exception_pending(py) {
                return none;
            }
            return crate::builtins::exceptions::raise_import_error(
                py,
                &message,
                fullname_bits,
                none,
                none,
            );
        }
        if !warn_load_module(py) {
            return none;
        }
        let spec = compiled_module_spec(py, fullname_bits, name, metadata);
        if exception_pending(py) {
            return none;
        }
        let key = crate::NameId::Loader.bits(py);
        crate::molt_set_attr_name_attached_body(py, spec, key, self_bits);
        if exception_pending(py) {
            dec_ref_bits(py, spec);
            return none;
        }
        load_module_with(py, self_bits, fullname_bits, spec)
    })
}

#[cfg(test)]
#[path = "compiled_loader/catalog_tests.rs"]
mod catalog_tests;

include!("../../attached_exports_generated/builtins/types/compiled_loader.rs");

#[cfg(test)]
mod tests {
    use super::*;

    fn text(py: &PyToken<'_>, value: &[u8]) -> u64 {
        let ptr = alloc_string(py, value);
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    fn set_attr(py: &PyToken<'_>, target: u64, name: &[u8], value: u64) {
        let key = text(py, name);
        let result = molt_set_attr_name_attached_body(py, target, key, value);
        if !obj_from_bits(result).is_none() {
            dec_ref_bits(py, result);
        }
        dec_ref_bits(py, key);
        assert!(!exception_pending(py));
    }

    fn observed_name(py: &PyToken<'_>, module: u64, loader: u64) -> Option<String> {
        let bits = crate::builtins::platform::importlib_coerce_module_name_bits(
            py,
            module,
            loader,
            MoltObject::none().bits(),
        )
        .unwrap_or_else(|error| error);
        if exception_pending(py) {
            return None;
        }
        let value = string_obj_to_owned(obj_from_bits(bits));
        dec_ref_bits(py, bits);
        value
    }

    fn pending_exception_summary(py: &PyToken<'_>) -> String {
        if !exception_pending(py) {
            return "<none>".to_string();
        }
        let exc = crate::molt_exception_last_pending_attached_body(py);
        if obj_from_bits(exc).is_none() {
            return "<pending exception without object>".to_string();
        }
        let kind = crate::molt_exception_kind_attached_body(py, exc);
        let message = crate::builtins::exceptions::format_exception_message(
            py,
            obj_from_bits(exc).as_ptr().expect("pending exception"),
        );
        let summary = format!(
            "{}: {}",
            string_obj_to_owned(obj_from_bits(kind)).unwrap_or_else(|| "<kind>".to_string()),
            message
        );
        for bits in [kind, exc] {
            if !obj_from_bits(bits).is_none() {
                dec_ref_bits(py, bits);
            }
        }
        summary
    }

    /// Publish `sys` through the production cache-set bootstrap. Bare runtime
    /// unit tests have no linked compiled `sys` initializer.
    struct SysFixture {
        name: u64,
        module: u64,
        installed: bool,
    }

    impl SysFixture {
        fn new(py: &PyToken<'_>) -> Self {
            let name = text(py, b"sys");
            let cached = crate::molt_module_cache_get_attached_body(py, name);
            assert!(!exception_pending(py), "{}", pending_exception_summary(py));
            if !obj_from_bits(cached).is_none() {
                crate::builtins::module_table::publish_interpreter_sys_for_test(py, cached);
                return Self {
                    name,
                    module: cached,
                    installed: false,
                };
            }
            let module = crate::molt_module_new_attached_body(py, name);
            assert!(!exception_pending(py), "{}", pending_exception_summary(py));
            assert!(!obj_from_bits(module).is_none());
            let publication =
                crate::builtins::module_table::publish_interpreter_sys_for_test(py, module);
            assert!(obj_from_bits(publication).is_none());
            assert!(!exception_pending(py), "{}", pending_exception_summary(py));
            Self {
                name,
                module,
                installed: true,
            }
        }
    }

    impl Drop for SysFixture {
        fn drop(&mut self) {
            crate::with_gil_entry_nopanic!(py, {
                if self.installed {
                    clear_exception(py);
                    let removed = crate::molt_module_cache_del_attached_body(py, self.name);
                    if !obj_from_bits(removed).is_none() {
                        dec_ref_bits(py, removed);
                    }
                    clear_exception(py);
                }
                dec_ref_bits(py, self.module);
                dec_ref_bits(py, self.name);
            });
        }
    }

    #[test]
    fn importers_are_mutable_heap_types() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let builtin = compiled_loader_builtin_class(py);
            let frozen = compiled_loader_derived_class(py, true);
            // CPython derives both importers from object.
            let object = crate::builtins::classes::builtin_classes(py).object;
            assert_eq!(
                class_bases_vec(unsafe {
                    class_bases_bits(obj_from_bits(builtin).as_ptr().unwrap())
                }),
                vec![object]
            );
            assert_eq!(
                class_bases_vec(unsafe {
                    class_bases_bits(obj_from_bits(frozen).as_ptr().unwrap())
                }),
                vec![object]
            );
            let loader = unsafe { call_callable0(py, builtin) };
            assert!(!exception_pending(py));
            assert_eq!(type_of_bits(py, loader), builtin);
            // Public importers inherit ordinary object representation, as in
            // CPython; no loader-local dunder may replace that shared protocol.
            let repr_name = text(py, b"__repr__");
            for class in [builtin, frozen] {
                let class_ptr = obj_from_bits(class).as_ptr().expect("loader class");
                let dict_ptr = obj_from_bits(unsafe { class_dict_bits(class_ptr) })
                    .as_ptr()
                    .expect("loader class dict");
                assert!(
                    unsafe {
                        dict_get_in_place(py, dict_ptr, repr_name)
                            .expect("dictionary lookup succeeds")
                    }
                    .is_none()
                );
            }
            dec_ref_bits(py, repr_name);
            let marker = MoltObject::from_int(41).bits();
            set_attr(py, builtin, b"runtime_loader_marker", marker);
            let inherited = attr_or_none(py, loader, b"runtime_loader_marker")
                .expect("mutable class attribute inherited by an instance");
            assert_eq!(inherited, marker);
            let marker_name = text(py, b"runtime_loader_marker");
            let removed = crate::molt_del_attr_name_attached_body(py, builtin, marker_name);
            assert!(obj_from_bits(removed).is_none());
            assert!(!exception_pending(py));
            dec_ref_bits(py, marker_name);
            dec_ref_bits(py, loader);
        });
    }

    #[test]
    fn compiled_loader_uses_runtime_name_coercion_fallbacks() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let class = compiled_loader_builtin_class(py);
            let loader = unsafe { call_callable0(py, class) };
            assert!(!exception_pending(py));
            let name = text(py, b"original");
            let module = crate::molt_module_new_attached_body(py, name);
            assert!(!exception_pending(py));
            let invalid = MoltObject::from_int(17).bits();
            set_attr(py, module, b"__name__", invalid);

            let spec_name = text(py, b"from.spec");
            let spec = alloc_module_spec(
                py,
                spec_name,
                loader,
                MoltObject::none().bits(),
                MoltObject::none().bits(),
            )
            .expect("runtime spec");
            set_attr(py, module, b"__spec__", spec);
            let resources_name = crate::molt_importlib_resources_module_name_attached_body(
                py,
                module,
                MoltObject::none().bits(),
            );
            assert!(!exception_pending(py), "{}", pending_exception_summary(py));
            assert_eq!(
                string_obj_to_owned(obj_from_bits(resources_name)).as_deref(),
                Some("from.spec")
            );
            dec_ref_bits(py, resources_name);
            assert_eq!(
                observed_name(py, module, loader).as_deref(),
                Some("from.spec")
            );

            let rejected = crate::builtins::platform::importlib_coerce_module_name_bits(
                py,
                MoltObject::none().bits(),
                loader,
                spec,
            )
            .unwrap_or_else(|error| error);
            assert!(obj_from_bits(rejected).is_none());
            assert!(exception_pending(py));
            let setter_exc = crate::molt_exception_last_pending_attached_body(py);
            let setter_kind = crate::molt_exception_kind_attached_body(py, setter_exc);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(setter_kind)).as_deref(),
                Some("AttributeError")
            );
            clear_exception(py);
            dec_ref_bits(py, setter_kind);
            dec_ref_bits(py, setter_exc);

            set_attr(py, module, b"__name__", invalid);
            set_attr(py, module, b"__spec__", MoltObject::none().bits());
            let loader_name = text(py, b"from.loader");
            set_attr(py, loader, b"name", loader_name);
            assert_eq!(
                observed_name(py, module, loader).as_deref(),
                Some("from.loader")
            );

            set_attr(py, module, b"__name__", invalid);
            set_attr(py, loader, b"name", invalid);
            assert_eq!(observed_name(py, module, loader), None);
            assert!(exception_pending(py));
            let exc = crate::molt_exception_last_pending_attached_body(py);
            let kind = crate::molt_exception_kind_attached_body(py, exc);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(kind)).as_deref(),
                Some("TypeError")
            );
            clear_exception(py);
            for bits in [
                exc,
                kind,
                loader_name,
                spec,
                spec_name,
                module,
                name,
                loader,
            ] {
                if !obj_from_bits(bits).is_none() {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn load_module_rejects_invalid_name_without_mutating_public_entry() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let _sys = SysFixture::new(py);
            let loader =
                crate::state::cache::retain_cached_result(py, compiled_loader_builtin_class(py));
            let modules =
                crate::builtins::platform::importlib_runtime_modules_bits(py).expect("sys.modules");
            let modules_ptr = obj_from_bits(modules).as_ptr().expect("modules dict");
            let invalid_name = MoltObject::from_int(934_771).bits();
            let stale_name = text(py, b"displaced_loader_stale");
            let stale = crate::molt_module_new_attached_body(py, stale_name);
            assert!(!exception_pending(py));
            unsafe { assert!(dict_set_in_place(py, modules_ptr, invalid_name, stale)) };
            assert!(!exception_pending(py));
            let failed =
                molt_importlib_importer_load_module_attached_body(py, loader, invalid_name);
            assert!(obj_from_bits(failed).is_none());
            assert!(exception_pending(py));
            let exc = crate::molt_exception_last_pending_attached_body(py);
            let kind = crate::molt_exception_kind_attached_body(py, exc);
            assert_eq!(
                string_obj_to_owned(obj_from_bits(kind)).as_deref(),
                Some("TypeError")
            );
            clear_exception(py);
            assert_eq!(
                unsafe {
                    dict_get_in_place(py, modules_ptr, invalid_name)
                        .expect("dictionary lookup succeeds")
                },
                Some(stale)
            );
            let _ = unsafe { dict_del_in_place(py, modules_ptr, invalid_name) };
            assert!(!exception_pending(py));
            for bits in [kind, exc, stale, stale_name, modules, loader] {
                if !obj_from_bits(bits).is_none() {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }

    #[test]
    fn exec_module_requires_compiled_body_without_copying_public_module() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let sys = SysFixture::new(py);
            let target_name = text(py, b"compiled_loader_copy_target");
            let target = crate::molt_module_new_attached_body(py, target_name);
            assert!(!exception_pending(py));
            let modules =
                crate::builtins::platform::importlib_runtime_modules_bits(py).expect("sys.modules");
            let modules_ptr = obj_from_bits(modules).as_ptr().unwrap();
            assert!(unsafe { dict_set_in_place(py, modules_ptr, target_name, sys.module) });
            let outcome = exec_row(py, "compiled_loader_copy_target", target);
            assert!(obj_from_bits(outcome).is_none());
            assert!(exception_pending(py));
            assert!(pending_exception_summary(py).contains("no compiler-emitted body"));
            clear_exception(py);
            let visible = unsafe { dict_get_in_place(py, modules_ptr, target_name) }
                .unwrap()
                .unwrap();
            assert_ne!(
                visible, target,
                "direct exec never adopts or publishes a public cached module"
            );
            assert!(unsafe { dict_del_in_place(py, modules_ptr, target_name) }.unwrap());
            for bits in [modules, target, target_name] {
                if !obj_from_bits(bits).is_none() {
                    dec_ref_bits(py, bits);
                }
            }
        });
    }
}
