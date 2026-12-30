//! The file loader classes of the pinned `_bootstrap_external`
//! (`docs/design/foundation/import_native_default_finders.md`, section 15).
//!
//! A module that the build compiled from a file has a `SourceFileLoader` before
//! its first statement. The runtime makes the four classes with all their
//! members, so an import runs no line of the pinned module. A member that stays
//! Python runs that module at its first call.

use super::compiled_loader::{execute_body_in, loader_class_module};
use super::pinned_members::{NativeBody, positional, publish_pinned_members};
use super::*;
use crate::BuiltinExc;
use crate::builtins::exceptions::ExceptionValue;
use crate::intrinsics::generated::IntrinsicDefaultValue;
use crate::intrinsics::public_objects_generated::{PublicObjectId, PublicSignatureSpec};

fn none_bits() -> u64 {
    MoltObject::none().bits()
}

/// One class of the pinned module, with every member of its class statement.
fn external_class(
    py: &PyToken<'_>,
    slot: &AtomicU64,
    identity: PublicObjectId,
    bases: &[u64],
    natives: &[NativeBody],
) -> u64 {
    if bases.contains(&0) {
        return 0;
    }
    init_cached_runtime_class_with_bases(
        py,
        slot,
        identity.identity().name.as_str(),
        bases,
        RuntimeClassLayout::PYTHON_HEAP_DICT,
        |_, dict_ptr| {
            loader_class_module(py, dict_ptr, crate::NameId::FrozenImportlibExternal)
                && publish_pinned_members(py, identity, dict_ptr, natives)
        },
    )
}

/// The base of each loader that runs Python code from a file or an archive.
pub(crate) fn loader_basics_class(py: &PyToken<'_>) -> u64 {
    external_class(
        py,
        &types_state(py).loader_basics_class,
        PublicObjectId::ImportlibLoaderBasicsType,
        &[builtin_classes(py).object],
        &[
            NativeBody::new(
                crate::NameId::CreateModule,
                fn_ref!(molt_importlib_loader_basics_create_module),
                positional(&[b"self", b"spec"]),
            ),
            NativeBody::new(
                crate::NameId::ExecModule,
                fn_ref!(molt_importlib_loader_basics_exec_module),
                positional(&[b"self", b"module"]),
            ),
        ],
    )
}

pub(crate) fn source_loader_class(py: &PyToken<'_>) -> u64 {
    let state = types_state(py);
    let class = external_class(
        py,
        &state.source_loader_class,
        PublicObjectId::ImportlibSourceLoaderType,
        &[loader_basics_class(py)],
        &[NativeBody::new(
            crate::NameId::GetCode,
            fn_ref!(molt_importlib_source_loader_get_code),
            positional(&[b"self", b"fullname"]),
        )],
    );
    record_member(
        py,
        class,
        crate::NameId::SourceToCode,
        &state.source_to_code,
    )
}

pub(crate) fn file_loader_class(py: &PyToken<'_>) -> u64 {
    let state = types_state(py);
    // The `_check_name` wrapper of the pinned module has this signature.
    const GET_FILENAME: PublicSignatureSpec = PublicSignatureSpec {
        arity: 4,
        vararg: true,
        varkw: true,
        defaults: &[IntrinsicDefaultValue::None],
        ..positional(&[b"self", b"name"])
    };
    let class = external_class(
        py,
        &state.file_loader_class,
        PublicObjectId::ImportlibFileLoaderType,
        &[builtin_classes(py).object],
        &[
            NativeBody::new(
                crate::NameId::DunderInit,
                fn_ref!(molt_importlib_file_loader_init),
                positional(&[b"self", b"fullname", b"path"]),
            ),
            NativeBody::new(
                crate::NameId::DunderEq,
                fn_ref!(molt_importlib_file_loader_eq),
                positional(&[b"self", b"other"]),
            ),
            NativeBody::new(
                crate::NameId::DunderHash,
                fn_ref!(molt_importlib_file_loader_hash),
                positional(&[b"self"]),
            ),
            NativeBody::new(
                crate::NameId::GetFilename,
                fn_ref!(molt_importlib_file_loader_get_filename),
                GET_FILENAME,
            ),
        ],
    );
    record_member(py, class, crate::NameId::GetData, &state.file_get_data)
}

pub(crate) fn source_file_loader_class(py: &PyToken<'_>) -> u64 {
    external_class(
        py,
        &types_state(py).source_file_loader_class,
        PublicObjectId::ImportlibSourceFileLoaderType,
        &[file_loader_class(py), source_loader_class(py)],
        &[],
    )
}

/// `SourceFileLoader(name, path)` (owned).
pub(crate) fn source_file_loader<'a, 'py>(
    py: &'a PyToken<'py>,
    name: u64,
    path: u64,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let class = source_file_loader_class(py);
    if class == 0 {
        return Err(none_bits());
    }
    let loader = unsafe { crate::call::dispatch::call_callable2(py, class, name, path) };
    if exception_pending(py) {
        return Err(none_bits());
    }
    Ok(ExceptionValue::adopt(py, loader))
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_loader_basics_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, loader_basics_class(py))
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_source_loader_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, source_loader_class(py))
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_file_loader_type_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, file_loader_class(py))
    })
}

/// The class that the pinned `class` statement binds (owned).
pub(crate) fn molt_importlib_source_file_loader_type_attached_body(
    _py: &crate::PyToken<'_>,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        crate::state::cache::retain_cached_result(py, source_file_loader_class(py))
    })
}

// --- Is a loader the one that reads the file? -------------------------------

/// Keep the function that a new class has as `name`, and return the class. No
/// program has seen the class before its first caller returns.
fn record_member(py: &PyToken<'_>, class: u64, name: crate::NameId, slot: &AtomicU64) -> u64 {
    if class == 0 {
        return 0;
    }
    let function = init_atomic_bits(py, slot, || {
        let read = || unsafe {
            let class = obj_from_bits(class).as_ptr()?;
            let dict = obj_from_bits(class_dict_bits(class)).as_ptr()?;
            dict_get_in_place(py, dict, name.bits(py)).ok()?
        };
        let Some(function) = read() else {
            return 0;
        };
        inc_ref_bits(py, function);
        function
    });
    if function == 0 { 0 } else { class }
}

/// Keep the code that the pinned class statement gave to a recorded function.
pub(super) fn record_body(py: &PyToken<'_>, function: u64) -> Result<(), ()> {
    let state = types_state(py);
    for (recorded, code) in [
        (&state.source_to_code, &state.source_to_code_code),
        (&state.file_get_data, &state.file_get_data_code),
    ] {
        if recorded.load(AtomicOrdering::Acquire) != function {
            continue;
        }
        let bits = init_atomic_bits(py, code, || unsafe {
            let bits = crate::object::layout::ensure_function_code_bits(
                py,
                crate::ptr_from_bits(function),
            );
            if exception_pending(py) || obj_from_bits(bits).is_none() {
                return 0;
            }
            inc_ref_bits(py, bits);
            bits
        });
        return if bits == 0 { Err(()) } else { Ok(()) };
    }
    Ok(())
}

/// Whether `function` is a recorded one with the code it was compiled with. A
/// function without recorded code still waits for its body.
fn is_recorded(function: u64, recorded: &AtomicU64, code: &AtomicU64) -> bool {
    let code = code.load(AtomicOrdering::Acquire);
    recorded.load(AtomicOrdering::Acquire) == function
        && (code == 0
            || unsafe { crate::object::layout::function_code_bits(crate::ptr_from_bits(function)) }
                == code)
}

/// A member of a loader, as a read of the attribute gives it.
struct Member<'a, 'py> {
    /// The function that a call of the member runs on this loader.
    function: Option<ExceptionValue<'a, 'py>>,
    /// The value that the attribute read gave. A read that no program can
    /// change is not made.
    value: Option<ExceptionValue<'a, 'py>>,
}

struct Loader<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
    /// The class, when it is `SourceFileLoader` itself with the attribute
    /// protocol of `object`. The members then come from the class.
    exact: Option<*mut u8>,
}

impl<'a, 'py> Loader<'a, 'py> {
    fn new(py: &'a PyToken<'py>, bits: u64) -> Result<Self, u64> {
        let class = types_state(py)
            .source_file_loader_class
            .load(AtomicOrdering::Acquire);
        let mut exact = None;
        if class != 0
            && type_of_bits(py, bits) == class
            && let Some(class) = obj_from_bits(class).as_ptr()
            && crate::builtins::attributes::reads_as_object(py, class).map_err(|()| none_bits())?
        {
            exact = Some(class);
        }
        Ok(Self { py, bits, exact })
    }

    fn member(&self, name: crate::NameId) -> Result<Member<'a, 'py>, u64> {
        let py = self.py;
        let key = name.bits(py);
        if key == 0 {
            return Err(none_bits());
        }
        if let Some(class) = self.exact {
            let own = obj_from_bits(self.bits)
                .as_ptr()
                .map(|ptr| unsafe { crate::object::instance_dict_bits(ptr) })
                .and_then(|dict| obj_from_bits(dict).as_ptr().filter(|_| dict != 0));
            let shadowed = match own {
                Some(dict) => unsafe { dict_get_in_place(py, dict, key) }
                    .map_err(|_| none_bits())?
                    .is_some(),
                None => false,
            };
            if !shadowed {
                let defined =
                    unsafe { crate::builtins::attr::class_attr_lookup_raw_mro(py, class, key) }
                        .map_err(|()| none_bits())?;
                if let Some(function) = defined.filter(|&bits| is_function(bits)) {
                    return Ok(Member {
                        function: Some(ExceptionValue::pin(py, function)),
                        value: None,
                    });
                }
            }
        }
        let value = attribute(py, self.bits, name)?;
        let function = obj_from_bits(value.bits())
            .as_ptr()
            .filter(|&ptr| unsafe {
                object_type_id(ptr) == crate::TYPE_ID_BOUND_METHOD
                    && crate::bound_method_self_bits(ptr) == self.bits
            })
            .map(|ptr| unsafe { crate::bound_method_func_bits(ptr) })
            .filter(|&bits| is_function(bits))
            .map(|bits| ExceptionValue::pin(py, bits));
        Ok(Member {
            function,
            value: Some(value),
        })
    }

    /// Whether the loader makes its code from the bytes of its file.
    fn runs_its_file(&self) -> Result<bool, u64> {
        let state = types_state(self.py);
        type Recorded<'s> = Option<(&'s AtomicU64, &'s AtomicU64)>;
        let members: [(crate::NameId, Recorded<'_>); 3] = [
            (crate::NameId::GetCode, None),
            (
                crate::NameId::GetData,
                Some((&state.file_get_data, &state.file_get_data_code)),
            ),
            (
                crate::NameId::SourceToCode,
                Some((&state.source_to_code, &state.source_to_code_code)),
            ),
        ];
        for (name, recorded) in members {
            let Some(function) = self.member(name)?.function else {
                return Ok(false);
            };
            let original = match recorded {
                Some((function_slot, code)) => is_recorded(function.bits(), function_slot, code),
                None => unsafe {
                    crate::call::type_policy::callable_matches_runtime_symbol(
                        Some(function.bits()),
                        fn_key!(molt_importlib_source_loader_get_code),
                    )
                },
            };
            if !original {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `self.get_filename(name)`. It checks the name as in CPython.
    fn filename(&self, name: u64) -> Result<ExceptionValue<'a, 'py>, u64> {
        let member = self.member(crate::NameId::GetFilename)?;
        if member.function.as_ref().is_some_and(|function| unsafe {
            crate::call::type_policy::callable_matches_runtime_symbol(
                Some(function.bits()),
                fn_key!(molt_importlib_file_loader_get_filename),
            )
        }) {
            return checked_path(self.py, self.bits, name);
        }
        let callable = match member.value {
            Some(value) => value,
            None => attribute(self.py, self.bits, crate::NameId::GetFilename)?,
        };
        called(self.py, unsafe {
            call_callable1(self.py, callable.bits(), name)
        })
    }
}

fn is_function(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_FUNCTION)
}

fn attribute<'a, 'py>(
    py: &'a PyToken<'py>,
    object: u64,
    name: crate::NameId,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let key = name.bits(py);
    if key == 0 {
        return Err(none_bits());
    }
    crate::builtins::attributes::get_attr_name(py, object, key)
        .map(|bits| ExceptionValue::adopt(py, bits))
        .map_err(|()| none_bits())
}

fn called<'a, 'py>(py: &'a PyToken<'py>, bits: u64) -> Result<ExceptionValue<'a, 'py>, u64> {
    let value = ExceptionValue::adopt(py, bits);
    if exception_pending(py) {
        return Err(none_bits());
    }
    Ok(value)
}

fn truth(py: &PyToken<'_>, bits: u64) -> Result<bool, u64> {
    crate::object::ops::truth_value(py, obj_from_bits(bits)).map_err(|()| none_bits())
}

/// `_check_name(get_filename)`: the path, when `name` is None or the name that
/// the loader has.
fn checked_path<'a, 'py>(
    py: &'a PyToken<'py>,
    loader: u64,
    name: u64,
) -> Result<ExceptionValue<'a, 'py>, u64> {
    let own = attribute(py, loader, crate::NameId::Name)?;
    if !obj_from_bits(name).is_none() {
        let differs = called(py, crate::molt_ne_attached_body(py, own.bits(), name))?;
        if truth(py, differs.bits())? {
            let text =
                |bits| crate::object::ops_format::format_obj_str_bytes(py, obj_from_bits(bits));
            let message = [
                b"loader for ".as_slice(),
                &text(own.bits()),
                b" cannot handle ",
                &text(name),
            ]
            .concat();
            if exception_pending(py) {
                return Err(none_bits());
            }
            let none = none_bits();
            return Err(crate::builtins::exceptions::raise_import_error(
                py, &message, name, none, none,
            ));
        }
    }
    attribute(py, loader, crate::NameId::Path)
}

// --- The members with a native body -----------------------------------------

/// The caller makes the module.
pub(crate) fn molt_importlib_loader_basics_create_module_attached_body(
    _py: &crate::PyToken<'_>,
    _loader: u64,
    _spec: u64,
) -> u64 {
    none_bits()
}

/// The one place where file code starts to run. CPython reads the source or the
/// `.pyc` here and executes it. A compiled program has the body of every file
/// that its build saw. Another file does not exist for this program.
pub(crate) fn molt_importlib_loader_basics_exec_module_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
    module: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        execute_file_code(py, loader, module).unwrap_or_else(|error| error)
    })
}

fn execute_file_code(py: &PyToken<'_>, loader: u64, module: u64) -> Result<u64, u64> {
    let name = attribute(py, module, crate::NameId::DunderName)?;
    let quoted = |bits| crate::object::ops_format::format_obj_bytes(py, obj_from_bits(bits));
    let loader = Loader::new(py, loader)?;
    let cause = if loader.runs_its_file()? {
        let path = loader.filename(name.bits())?;
        let text = |bits| string_obj_to_owned(obj_from_bits(bits));
        if let (Some(registry), Some(path), Some(name)) = (
            crate::builtins::module_table::module_registry(),
            text(path.bits()),
            text(name.bits()),
        ) && let Some(body) = registry.source_at(py, &path, &name)?
        {
            return Ok(execute_body_in(py, body, &name, module));
        }
        [
            b"the build did not compile ".as_slice(),
            &quoted(path.bits()),
        ]
        .concat()
    } else {
        b"its loader makes code that the build did not compile".to_vec()
    };
    let module_name = quoted(name.bits());
    if exception_pending(py) {
        return Err(none_bits());
    }
    let message = [b"No module named ".as_slice(), &module_name, b": ", &cause].concat();
    Err(crate::builtins::exceptions::raise_module_not_found(
        py,
        &message,
        name.bits(),
    ))
}

/// A compiled program has no code object for a file. It refuses in one way,
/// whatever files the machine holds, and opens none.
pub(crate) fn molt_importlib_source_loader_get_code_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
    fullname: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let path = Loader::new(py, loader).and_then(|loader| loader.filename(fullname));
        if let Err(error) = path {
            return error;
        }
        let name = crate::object::ops_format::format_obj_bytes(py, obj_from_bits(fullname));
        if exception_pending(py) {
            return none_bits();
        }
        let message = [
            b"a compiled program has no code object for module ".as_slice(),
            &name,
        ]
        .concat();
        let none = none_bits();
        crate::builtins::exceptions::raise_import_error(py, &message, fullname, none, none)
    })
}

pub(crate) fn molt_importlib_file_loader_init_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
    fullname: u64,
    path: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        for (name, value) in [(crate::NameId::Name, fullname), (crate::NameId::Path, path)] {
            let key = name.bits(py);
            if key == 0 {
                return none_bits();
            }
            let _ = crate::molt_set_attr_name_attached_body(py, loader, key, value);
            if exception_pending(py) {
                return none_bits();
            }
        }
        none_bits()
    })
}

/// `self.__class__ == other.__class__ and self.__dict__ == other.__dict__`.
pub(crate) fn molt_importlib_file_loader_eq_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
    other: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let equal = |name| {
            let left = attribute(py, loader, name)?;
            let right = attribute(py, other, name)?;
            called(
                py,
                crate::molt_eq_attached_body(py, left.bits(), right.bits()),
            )
        };
        let compare = || {
            let classes = equal(crate::NameId::DunderClass)?;
            if !truth(py, classes.bits())? {
                return Ok(classes);
            }
            equal(crate::NameId::DunderDict)
        };
        compare().map_or_else(|error: u64| error, ExceptionValue::into_bits)
    })
}

/// `hash(self.name) ^ hash(self.path)`.
pub(crate) fn molt_importlib_file_loader_hash_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let hash_of = |name| {
            let value = attribute(py, loader, name)?;
            called(py, crate::molt_hash_builtin_attached_body(py, value.bits()))
        };
        let combine = || {
            let name = hash_of(crate::NameId::Name)?;
            let path = hash_of(crate::NameId::Path)?;
            called(
                py,
                crate::molt_bit_xor_attached_body(py, name.bits(), path.bits()),
            )
        };
        combine().map_or_else(|error: u64| error, ExceptionValue::into_bits)
    })
}

pub(crate) fn molt_importlib_file_loader_get_filename_attached_body(
    _py: &crate::PyToken<'_>,
    loader: u64,
    name: u64,
    arguments: u64,
    keywords: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        // The wrapper checks the name, then passes everything else on to a
        // function that takes one name.
        let path = match checked_path(py, loader, name) {
            Ok(path) => path,
            Err(error) => return error,
        };
        let extra = obj_from_bits(arguments)
            .as_ptr()
            .map_or(0, |ptr| unsafe { crate::tuple_len(ptr) });
        let keyword = obj_from_bits(keywords)
            .as_ptr()
            .and_then(|ptr| unsafe { crate::dict_next_entry(ptr, &mut 0) })
            .map(|entry| entry.key);
        let problem = if let Some(keyword) = keyword {
            format!(
                "got an unexpected keyword argument '{}'",
                crate::object::ops_format::format_obj_str(py, obj_from_bits(keyword))
            )
        } else if extra != 0 {
            format!("takes 2 positional arguments but {} were given", extra + 2)
        } else {
            return path.into_bits();
        };
        raise_exception::<u64>(
            py,
            BuiltinExc::TypeError,
            &format!("FileLoader.get_filename() {problem}"),
        )
    })
}

include!("../../attached_exports_generated/builtins/types/source_loader.rs");
