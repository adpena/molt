use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::type_names::object_type_name;
use crate::intrinsics::generated::{INTRINSICS, IntrinsicDefaultValue, IntrinsicSpec};
use crate::intrinsics::public_objects_generated::{PublicObjectId, PublicObjectKind};
use crate::object::ops::{DICT_STRING_BINDING_LIMIT, dict_bind_string_entries};
use crate::runtime_flags::{self, RuntimeFlag};
// `resolve_symbol` address-takes every intrinsic via `resolve_core_symbol`, so
// production artifacts must keep it unreachable. Unit tests are the only direct
// resolver users; shipped native and wasm artifacts install a per-app resolver.
use crate::builtins::module_table::ModuleNamespaceRole;
#[cfg(test)]
use crate::intrinsics::generated::resolve_symbol;
use crate::{
    MoltObject, PyToken, TYPE_ID_DICT, TYPE_ID_FUNCTION, TYPE_ID_MODULE, TYPE_ID_STRING,
    TYPE_ID_TUPLE, alloc_string, dec_ref_bits, dict_get_in_place, dict_set_in_place,
    exception_pending, inc_ref_bits, module_dict_bits, obj_from_bits, object_type_id,
    raise_exception, runtime_state, string_bytes, string_len,
};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Per-app runtime-callable resolver function pointer.
///
/// Backends emit a per-app function/table resolver
/// `molt_app_resolve_callable(name_ptr, name_len) -> u64` into the user object
/// covering exactly the runtime callables the app reaches by name. The app
/// bootstrap registers it here (via `molt_set_app_callable_resolver`) before
/// runtime initialization. Intrinsic resolution and dynamic builtin-function
/// materialization both consume this one executable authority, which keeps
/// monolithic generated resolvers native-unreachable so the linker dead-strips
/// every unused intrinsic and builtin callable.
static APP_CALLABLE_RESOLVER_ADDRESS: AtomicUsize = AtomicUsize::new(0);

/// Register the per-app runtime-callable resolver. One-shot: only the first
/// call (the compiler-generated main stub, run before `molt_runtime_init`)
/// takes effect.
///
/// `fn_ptr` is the address of the backend-emitted app resolver, an
/// `extern "C" fn(*const u8, usize) -> u64` that returns the function
/// pointer/table index for `name[..len]` or 0 when the app does not reference
/// that callable.
#[unsafe(no_mangle)]
pub extern "C" fn molt_set_app_callable_resolver(fn_ptr: u64) -> u64 {
    let Some(resolver_address) = crate::provenance::abi::address(fn_ptr) else {
        return 1;
    };
    if resolver_address == 0 {
        return 1;
    }
    // The executable carrier is itself the one-shot state: zero is empty and
    // the single successful CAS publishes the complete value atomically.
    let _ = APP_CALLABLE_RESOLVER_ADDRESS.compare_exchange(
        0,
        resolver_address,
        Ordering::Release,
        Ordering::Acquire,
    );
    0
}

pub(crate) fn try_app_resolve_runtime_callable(symbol: &str) -> Option<u64> {
    let resolver_address = APP_CALLABLE_RESOLVER_ADDRESS.load(Ordering::Acquire);
    if resolver_address == 0 {
        return None;
    }
    let name_bytes = symbol.as_bytes();
    let fn_ptr: u64 = unsafe {
        // Function addresses and wasm table indices are not data pointers. Keep
        // the payload integer-valued until the one typed executable conversion.
        let resolver_ptr = crate::provenance::abi::function_ptr(
            u64::try_from(resolver_address).expect("supported function carriers fit in u64"),
        )?;
        let resolver: extern "C" fn(*const u8, usize) -> u64 = core::mem::transmute(resolver_ptr);
        resolver(name_bytes.as_ptr(), name_bytes.len())
    };
    if fn_ptr == 0 { None } else { Some(fn_ptr) }
}

/// A manifest intrinsic's typed identity and the executable target the
/// installed app authority reaches (HF-881). A resolver supplies only the
/// target (`try_app_resolve_target`); the identity is the generated catalog
/// key in `spec.callable`, never the resolved address. A raw compiler
/// primitive has no identity and never becomes a function object.
fn resolve_intrinsic_callable(spec: &IntrinsicSpec) -> Option<RuntimeCallableRef> {
    let callable = spec.callable?;
    let target = try_app_resolve_target(spec.symbol)?;
    Some(RuntimeCallableRef {
        key: callable.key(),
        target,
    })
}

/// Resolve a runtime callable's executable target through the installed app
/// authority.
///
/// When the per-app resolver is registered, delegate to it. Otherwise return
/// `None` in production builds so the full generated resolver stays
/// dead-strippable. Without an app resolver, unit tests use generated intrinsic
/// and builtin fixtures; neither address-taking fixture is a production root.
pub(crate) fn try_app_resolve_target(symbol: &str) -> Option<*const ()> {
    if APP_CALLABLE_RESOLVER_ADDRESS.load(Ordering::Acquire) != 0 {
        // An installed resolver's miss is authoritative, including in tests.
        return crate::provenance::abi::function_ptr(try_app_resolve_runtime_callable(symbol)?);
    }
    #[cfg(test)]
    {
        resolve_symbol(symbol)
            .or_else(|| crate::builtins::functions::resolve_test_python_builtin_symbol(symbol))
    }
    #[cfg(not(test))]
    {
        // Non-test native: the app resolver must be registered before any
        // resolution. `resolve_symbol` is intentionally not referenced here so it
        // (and the address-of expressions for every intrinsic in
        // `resolve_core_symbol`) are dead-stripped from the final binary.
        None
    }
}

fn module_dict_ptr(module_ptr: *mut u8) -> Option<*mut u8> {
    if module_ptr.is_null() {
        return None;
    }
    unsafe {
        if object_type_id(module_ptr) != TYPE_ID_MODULE {
            return None;
        }
    }
    let dict_bits = unsafe { module_dict_bits(module_ptr) };
    match obj_from_bits(dict_bits).as_ptr() {
        Some(ptr) if unsafe { object_type_id(ptr) == TYPE_ID_DICT } => Some(ptr),
        _ => None,
    }
}

fn ensure_registry_memory_error(py: &PyToken<'_>, message: &'static str) {
    if !exception_pending(py) {
        raise_exception::<()>(py, BuiltinExc::MemoryError, message);
    }
}

struct OwnedExactDict<'guard> {
    ptr: *mut u8,
    _owner: crate::PtrDropGuard<'guard>,
}

impl<'guard> OwnedExactDict<'guard> {
    #[cfg(test)]
    fn empty(py: &'guard PyToken<'guard>) -> Option<Self> {
        let ptr = crate::alloc_dict_with_pairs(py, &[]);
        if ptr.is_null() {
            ensure_registry_memory_error(py, "intrinsic registry dictionary allocation failed");
            return None;
        }
        Some(Self {
            ptr,
            _owner: crate::PtrDropGuard::new(py, ptr),
        })
    }

    fn copy(py: &'guard PyToken<'guard>, live: *mut u8) -> Option<Self> {
        if exception_pending(py) {
            return None;
        }
        let staged_bits = crate::object::ops_dict::molt_dict_copy_attached_body(
            py,
            MoltObject::from_ptr(live).bits(),
        );
        let Some(ptr) = obj_from_bits(staged_bits).as_ptr() else {
            ensure_registry_memory_error(py, "intrinsic registry dictionary copy failed");
            return None;
        };
        let owner = crate::PtrDropGuard::new(py, ptr);
        if unsafe { object_type_id(ptr) } != TYPE_ID_DICT || exception_pending(py) {
            if !exception_pending(py) {
                raise_exception::<()>(
                    py,
                    BuiltinExc::RuntimeError,
                    "dictionary copy returned a non-dict",
                );
            }
            return None;
        }
        Some(Self { ptr, _owner: owner })
    }
}

/// Whole-namespace staging, reserved for the unbounded seeding of the `builtins`
/// namespace. Bounded registry and namespace bindings never copy a live
/// namespace: they commit through one `dict_bind_string_entries` transition.
struct StagedDictPublication<'guard> {
    live: *mut u8,
    staged: OwnedExactDict<'guard>,
}

impl<'guard> StagedDictPublication<'guard> {
    fn prepare(py: &'guard PyToken<'guard>, live: *mut u8) -> Option<Self> {
        Some(Self {
            live,
            staged: OwnedExactDict::copy(py, live)?,
        })
    }

    fn staged_ptr(&self) -> *mut u8 {
        self.staged.ptr
    }

    unsafe fn publish(&self, py: &'guard PyToken<'guard>) {
        unsafe { crate::object::ops::dict_publish_staged(py, self.live, self.staged.ptr) };
    }
}

fn named_dict_value(py: &PyToken<'_>, dict_ptr: *mut u8, name: &[u8]) -> Result<Option<u64>, ()> {
    let key_ptr = alloc_string(py, name);
    if key_ptr.is_null() {
        ensure_registry_memory_error(py, "intrinsic registry key allocation failed");
        return Err(());
    }
    let key_bits = MoltObject::from_ptr(key_ptr).bits();
    let value = unsafe { dict_get_in_place(py, dict_ptr, key_bits) };
    dec_ref_bits(py, key_bits);
    value
}

/// Checked insertion into a dictionary no other code observes yet: the staged
/// `builtins` namespace or a new runtime registry. A failed write can never leak
/// a partial namespace; live namespaces bind through `bind_names`.
fn checked_dict_insert(py: &PyToken<'_>, dict_ptr: *mut u8, name: &[u8], value_bits: u64) -> bool {
    if value_bits == 0 {
        ensure_registry_memory_error(py, "intrinsic registry value allocation failed");
        return false;
    }
    let key_ptr = alloc_string(py, name);
    if key_ptr.is_null() {
        ensure_registry_memory_error(py, "intrinsic registry key allocation failed");
        return false;
    }
    let key_bits = MoltObject::from_ptr(key_ptr).bits();
    let inserted = unsafe { dict_set_in_place(py, dict_ptr, key_bits, value_bits) };
    dec_ref_bits(py, key_bits);
    if !inserted {
        ensure_registry_memory_error(py, "intrinsic registry dictionary update failed");
    }
    inserted
}

/// Publish the runtime-backed Python namespace before the compiler's module
/// metadata can recursively import Python code. The caller must hold the
/// canonical module initialization transaction. There is no lazy refill after
/// publication: dictionary edits and deletions remain authoritative.
pub(crate) fn publish_python_native_namespace(
    py: &PyToken<'_>,
    provider: &str,
    module_bits: u64,
) -> bool {
    let is_builtins =
        ModuleNamespaceRole::from_name(provider) == Some(ModuleNamespaceRole::Builtins);
    let types = molt_codegen_abi::RuntimeClassExport::publishes_in(crate::NameId::from_bytes(
        provider.as_bytes(),
    ));
    if !is_builtins
        && !types
        && !crate::builtins::functions::PYTHON_BUILTIN_FUNCTIONS
            .iter()
            .any(|spec| spec.public.identity().module.as_str() == provider)
    {
        return true;
    }
    let Some(live) = obj_from_bits(module_bits)
        .as_ptr()
        .and_then(module_dict_ptr)
    else {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            "native provider initializer must publish a module",
        );
        return false;
    };
    let Some(publication) = StagedDictPublication::prepare(py, live) else {
        return false;
    };
    let staged = publication.staged_ptr();
    if types && !crate::builtins::types::publish_runtime_types(py, staged) {
        return false;
    }
    if is_builtins {
        for (name, bits) in crate::builtins::classes::public_builtin_classes(py) {
            if bits == 0 || exception_pending(py) {
                return false;
            }
            if !checked_dict_insert(py, staged, name.as_bytes(), bits) {
                return false;
            }
        }
        let minor = crate::object::ops_sys::runtime_target_minor(py) as u32;
        for spec in molt_obj_model::builtin_exception_specs() {
            let Some(name) = spec.public_name(minor, cfg!(target_os = "windows")) else {
                continue;
            };
            let bits = crate::builtins::exceptions::exception_class_bits(py, spec.kind());
            if bits == 0 {
                ensure_registry_memory_error(py, "builtin exception materialization failed");
                return false;
            }
            inc_ref_bits(py, bits);
            let inserted = checked_dict_insert(py, staged, name.as_bytes(), bits);
            dec_ref_bits(py, bits);
            if !inserted {
                return false;
            }
        }
    }
    for spec in crate::builtins::functions::PYTHON_BUILTIN_FUNCTIONS {
        // The per-app resolver is the executable/profile authority. Excluded
        // providers stay unavailable; allocation errors must never be skipped.
        if spec.since_minor > crate::object::ops_sys::runtime_target_minor(py)
            || spec.public.identity().module.as_str() != provider
            || crate::builtins::classes::is_public_builtin_class_name(
                spec.public.identity().name.as_str(),
            )
            || try_app_resolve_target(spec.runtime_name).is_none()
        {
            continue;
        }
        let Some(bits) =
            crate::builtins::functions::alloc_python_builtin_function_bits(py, *spec, module_bits)
        else {
            ensure_registry_memory_error(py, "builtin callable materialization failed");
            return false;
        };
        let inserted = checked_dict_insert(
            py,
            staged,
            spec.public.identity().name.as_str().as_bytes(),
            bits,
        );
        dec_ref_bits(py, bits);
        if !inserted {
            return false;
        }
    }
    if is_builtins {
        for (name, bits) in [
            ("None", MoltObject::none().bits()),
            ("False", MoltObject::from_bool(false).bits()),
            ("True", MoltObject::from_bool(true).bits()),
            ("Ellipsis", crate::ellipsis_bits(py)),
            ("NotImplemented", crate::not_implemented_bits(py)),
            // A compiled program keeps its assert statements.
            ("__debug__", MoltObject::from_bool(true).bits()),
        ] {
            if !checked_dict_insert(py, staged, name.as_bytes(), bits) {
                return false;
            }
        }
    }
    unsafe {
        publication.publish(py);
    }
    !exception_pending(py)
}

/// Finalize foreign-provider aliases after the builtins initializer has
/// published its base namespace and cache/table projections. Recursive provider
/// imports can then use that namespace. Admission precedes module execution;
/// an excluded provider is never initialized merely to fill a public alias.
pub(crate) fn publish_python_builtin_aliases(py: &PyToken<'_>, module_bits: u64) -> bool {
    let Some(builtins) = obj_from_bits(module_bits)
        .as_ptr()
        .and_then(module_dict_ptr)
    else {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            "builtins initializer must publish a module",
        );
        return false;
    };
    for spec in crate::builtins::functions::PYTHON_BUILTIN_FUNCTIONS {
        if spec.since_minor > crate::object::ops_sys::runtime_target_minor(py)
            || ModuleNamespaceRole::from_name(spec.public.identity().module.as_str())
                == Some(ModuleNamespaceRole::Builtins)
            || crate::builtins::classes::is_public_builtin_class_name(
                spec.public.identity().name.as_str(),
            )
            || try_app_resolve_target(spec.runtime_name).is_none()
        {
            continue;
        }
        let Some(id) =
            crate::builtins::module_table::module_id_of(spec.public.identity().module.as_str())
        else {
            raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "admitted native provider is absent from the module registry",
            );
            return false;
        };
        let provider = crate::builtins::module_table::module_ensure(py, id);
        let _provider_owner = obj_from_bits(provider)
            .as_ptr()
            .map(|__ptr| crate::PtrDropGuard::new(py, __ptr));
        if exception_pending(py) {
            return false;
        }
        let Some(namespace) = obj_from_bits(provider).as_ptr().and_then(module_dict_ptr) else {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                "native provider initializer returned a non-module",
            );
            return false;
        };
        let value = match named_dict_value(
            py,
            namespace,
            spec.public.identity().name.as_str().as_bytes(),
        ) {
            Ok(Some(value)) => value,
            Ok(None) => {
                raise_exception::<()>(
                    py,
                    BuiltinExc::ImportError,
                    "admitted native provider did not publish its callable",
                );
                return false;
            }
            Err(()) => return false,
        };
        inc_ref_bits(py, value);
        let displaced = bind_names(
            py,
            builtins,
            &[(spec.public.identity().name.as_str(), value)],
        );
        dec_ref_bits(py, value);
        let Some(displaced) = displaced else {
            return false;
        };
        drop(displaced);
        if exception_pending(py) {
            return false;
        }
    }
    !exception_pending(py)
}

/// The position of one intrinsic in the generated `INTRINSICS` list.
#[derive(Clone, Copy)]
struct IntrinsicRow(usize);

impl IntrinsicRow {
    fn find(name: &str) -> Option<Self> {
        INTRINSICS
            .binary_search_by_key(&name, |spec| spec.name)
            .ok()
            .map(Self)
    }

    fn spec(self) -> &'static IntrinsicSpec {
        &INTRINSICS[self.0]
    }
}

/// The shared function of each intrinsic, one slot per row of `INTRINSICS`.
/// Each filled slot owns one reference. No Python namespace holds the table, so
/// no program reads or edits it. A function's binding metadata refuses writes,
/// so a filled slot needs no check on reuse.
pub(crate) struct IntrinsicFunctions(std::sync::OnceLock<Box<[AtomicU64]>>);

impl IntrinsicFunctions {
    pub(crate) const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }

    fn slot(&self, row: IntrinsicRow) -> &AtomicU64 {
        &self
            .0
            .get_or_init(|| INTRINSICS.iter().map(|_| AtomicU64::new(0)).collect())[row.0]
    }

    /// Detach every shared function at runtime teardown, then release them: a
    /// release can run Python, which can ask for an intrinsic again.
    pub(crate) fn clear(&self, py: &PyToken<'_>) -> bool {
        let detached: Vec<u64> = self
            .0
            .get()
            .into_iter()
            .flatten()
            .map(|slot| slot.swap(0, Ordering::AcqRel))
            .filter(|&bits| bits != 0)
            .collect();
        for &bits in &detached {
            dec_ref_bits(py, bits);
        }
        !detached.is_empty()
    }
}

/// Bind a bounded set of names in a live namespace as one transition. Keys are
/// allocated before any probe and values are borrowed. The caller receives
/// displaced ownership and releases it after its dependent metadata commits.
fn bind_names<'a, 'py>(
    _py: &'a PyToken<'py>,
    namespace: *mut u8,
    bindings: &[(&str, u64)],
) -> Option<crate::object::ops::DetachedDictReferences<'a, 'py, [u64; DICT_STRING_BINDING_LIMIT]>> {
    if bindings.len() > DICT_STRING_BINDING_LIMIT {
        raise_exception::<()>(
            _py,
            BuiltinExc::SystemError,
            "namespace binding exceeds its bound",
        );
        return None;
    }
    let mut key_owners: [Option<crate::PtrDropGuard<'_>>; DICT_STRING_BINDING_LIMIT] =
        Default::default();
    let mut entries = [(0, 0); DICT_STRING_BINDING_LIMIT];
    for ((entry, owner), &(name, value)) in entries.iter_mut().zip(&mut key_owners).zip(bindings) {
        let key = alloc_string(_py, name.as_bytes());
        if key.is_null() {
            ensure_registry_memory_error(_py, "intrinsic registry key allocation failed");
            return None;
        }
        *owner = Some(crate::PtrDropGuard::new(_py, key));
        *entry = (MoltObject::from_ptr(key).bits(), value);
    }
    match unsafe { dict_bind_string_entries(_py, namespace, &entries[..bindings.len()]) } {
        Ok(displaced) => {
            drop(key_owners);
            Some(displaced)
        }
        Err(()) => {
            ensure_registry_memory_error(_py, "intrinsic registry dictionary update failed");
            None
        }
    }
}

#[cfg(any(feature = "molt_gpu_primitives", test))]
fn find_spec(name: &str) -> Option<&'static IntrinsicSpec> {
    IntrinsicRow::find(name).map(IntrinsicRow::spec)
}

pub(crate) fn materialize_intrinsic_defaults(
    _py: &PyToken<'_>,
    defaults: &[IntrinsicDefaultValue],
) -> Option<Vec<u64>> {
    let values = defaults
        .iter()
        .map(|&default| intrinsic_default_bits(_py, default))
        .collect();
    (!exception_pending(_py)).then_some(values)
}

/// The canonical boxed value of one generated intrinsic default.
pub(super) fn intrinsic_default_bits(py: &PyToken<'_>, default: IntrinsicDefaultValue) -> u64 {
    match default {
        IntrinsicDefaultValue::None => MoltObject::none().bits(),
        IntrinsicDefaultValue::Bool(value) => MoltObject::from_bool(value).bits(),
        IntrinsicDefaultValue::Int(value) => MoltObject::from_int(value).bits(),
        IntrinsicDefaultValue::FloatBits(value) => {
            MoltObject::from_float(f64::from_bits(value)).bits()
        }
        IntrinsicDefaultValue::Missing => crate::builtins::methods::missing_bits(py),
    }
}

fn build_runtime_function(
    py: &PyToken<'_>,
    fn_ptr: RuntimeCallableRef,
    arity: u8,
    defaults: &[u64],
) -> Option<u64> {
    let bits = if defaults.is_empty() {
        crate::builtins::methods::alloc_builtin_function(py, fn_ptr, u64::from(arity))
    } else {
        crate::builtins::methods::alloc_builtin_function_with_defaults(
            py,
            fn_ptr,
            u64::from(arity),
            defaults,
        )
    };
    (bits != 0).then_some(bits)
}

fn build_intrinsic_func(
    _py: &PyToken<'_>,
    fn_ptr: RuntimeCallableRef,
    arity: u8,
    default_values: &[IntrinsicDefaultValue],
    public: Option<PublicObjectId>,
) -> Option<u64> {
    if public == Some(PublicObjectId::BuildClassBuiltin) {
        return class_builder_bits(_py);
    }
    alloc_intrinsic_func(_py, fn_ptr, arity, default_values, public)
}

fn alloc_intrinsic_func(
    _py: &PyToken<'_>,
    fn_ptr: RuntimeCallableRef,
    arity: u8,
    default_values: &[IntrinsicDefaultValue],
    public: Option<PublicObjectId>,
) -> Option<u64> {
    if let Some(public) = public
        && let Some(signature) =
            public.call_signature(crate::object::ops_sys::runtime_target_at_least(_py, 3, 14))
    {
        let defaults = materialize_intrinsic_defaults(_py, signature.defaults)?;
        let spec = crate::builtins::functions::native_callable::NativeCallableSpec {
            identity: Some(public.identity_at(_py)),
            ..crate::builtins::functions::native_callable::NativeCallableSpec::uncached_function()
        };
        let bits = crate::builtins::methods::alloc_builtin_function_with_signature(
            _py, spec, fn_ptr, signature, &defaults,
        );
        if bits == 0 {
            return None;
        }
        if !super::public_objects::configure_keyword_only(_py, bits, signature)
            || !super::public_objects::configure_call_convention(_py, bits, public)
        {
            dec_ref_bits(_py, bits);
            return None;
        }
        return Some(bits);
    }
    let defaults = materialize_intrinsic_defaults(_py, default_values)?;
    let bits = build_runtime_function(_py, fn_ptr, arity, &defaults)?;
    if let Some(public) = public {
        let spec = crate::builtins::functions::native_callable::NativeCallableSpec {
            identity: Some(public.identity_at(_py)),
            ..crate::builtins::functions::native_callable::NativeCallableSpec::uncached_function()
        };
        let pointer = obj_from_bits(bits)
            .as_ptr()
            .expect("allocated native callable");
        if !unsafe {
            crate::builtins::functions::native_callable::configure_native_callable(
                _py, pointer, spec,
            )
        } {
            dec_ref_bits(_py, bits);
            return None;
        }
    }
    Some(bits)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IntrinsicResolveError {
    Unknown,
    NotCallable,
    MissingSymbol,
    AllocFailed,
}

/// Whether `bits` is the runtime's materialization of one callable: an exact
/// builtin function whose identity is the catalog key `key`, this arity, the
/// positional call ABI and exactly the canonical `__defaults__`, whose callable
/// shape user code never mutated. Declared immutable public names must also
/// match; a name, type name or callability alone never admits reuse.
#[cfg(any(feature = "molt_gpu_primitives", test))]
fn is_runtime_materialization(
    py: &PyToken<'_>,
    bits: u64,
    key: u64,
    arity: u8,
    defaults: &[IntrinsicDefaultValue],
    public: Option<PublicObjectId>,
) -> bool {
    let Some(ptr) = obj_from_bits(bits).as_ptr() else {
        return false;
    };
    unsafe {
        object_type_id(ptr) == TYPE_ID_FUNCTION
            && crate::builtins::type_ops::type_of_bits(py, bits)
                == crate::builtin_classes(py).builtin_function_or_method
            && crate::builtins::functions::CallableIdentity::of_function(ptr).is(key)
            && crate::function_arity(ptr) == u64::from(arity)
            && crate::function_call_abi(ptr) == crate::FunctionCallAbi::Positional
            && crate::function_mutation_version(ptr) == 0
            && public
                .and_then(|public| {
                    public
                        .call_signature(crate::object::ops_sys::runtime_target_at_least(py, 3, 14))
                })
                .map_or_else(
                    || {
                        crate::call::function::function_has_default_only_binding_metadata(py, ptr)
                            && function_defaults_are(py, ptr, defaults)
                    },
                    |signature| {
                        super::public_objects::signature_matches(
                            py,
                            ptr,
                            signature,
                            public.and_then(|public| {
                                super::public_objects::convention_bind_kind(py, public)
                            }),
                        )
                    },
                )
            && public.is_none_or(|public| {
                use crate::object::function_metadata::FunctionMetadataField as Field;
                let identity = public.identity_at(py);
                [
                    (Field::Name, identity.name.as_str()),
                    (Field::QualName, identity.qualname.as_str()),
                    (Field::Module, identity.module.as_str()),
                ]
                .into_iter()
                .all(|(field, name)| {
                    field.load(ptr).is_some_and(|value| {
                        crate::object::ops_format::with_string_bytes(
                            obj_from_bits(value),
                            |bytes| bytes == name.as_bytes(),
                        ) == Some(true)
                    })
                })
            })
    }
}

/// Callback-free proof of an already materialized intrinsic. This does not
/// create or publish a callable; executable identity needs no public-name check.
#[cfg(feature = "molt_gpu_primitives")]
pub(crate) fn is_named_runtime_materialization(py: &PyToken<'_>, bits: u64, name: &str) -> bool {
    let Some(callable) = find_spec(name).and_then(|spec| Some((spec, spec.callable?))) else {
        return false;
    };
    let (spec, callable) = callable;
    is_runtime_materialization(
        py,
        bits,
        callable.key(),
        spec.arity,
        spec.defaults,
        spec.public,
    )
}

/// Recognize a positional Python builtin dependency from the existing builtin
/// publication table. This does not accept an arbitrary same-named function or
/// materialize a new callable. The caller uses only the declared exact arity.
#[cfg(feature = "molt_gpu_primitives")]
pub(crate) fn is_named_python_builtin_materialization(
    py: &PyToken<'_>,
    bits: u64,
    name: &str,
) -> bool {
    let Some(spec) = crate::builtins::functions::PYTHON_BUILTIN_FUNCTIONS
        .iter()
        .find(|spec| {
            ModuleNamespaceRole::from_name(spec.public.identity().module.as_str())
                == Some(ModuleNamespaceRole::Builtins)
                && spec.public.identity().name.as_str() == name
        })
    else {
        return false;
    };
    // Only default-free positional dependencies are needed by the admitted
    // bodies. All other shapes retain their ordinary Python call path. A
    // positional-range policy binds the exact declared arity without a custom
    // binder; the raw-call check below proves that for this object.
    if !spec.defaults.is_empty()
        || !spec.kw_defaults.is_empty()
        || !spec.kwonly_params.is_empty()
        || spec.vararg.is_some()
        || spec.varkw.is_some()
        || spec
            .bind_kind
            .is_some_and(|policy| policy.requires_custom_binding())
    {
        return false;
    }
    let Some(function) = obj_from_bits(bits).as_ptr() else {
        return false;
    };
    unsafe {
        object_type_id(function) == TYPE_ID_FUNCTION
            && crate::builtins::type_ops::type_of_bits(py, bits)
                == crate::builtin_classes(py).builtin_function_or_method
            && crate::builtins::functions::CallableIdentity::of_function(function)
                .is(spec.callable.key())
            && crate::function_arity(function) == spec.arity
            && crate::function_call_abi(function) == crate::FunctionCallAbi::Positional
            && crate::function_mutation_version(function) == 0
            && function_default_bits_are(function, 0, |_| unreachable!())
            && !crate::call::bind::function_raw_positional_call_needs_binding(
                py,
                function,
                spec.arity as usize,
            )
    }
}

/// Callback-free identity of a compiler-admitted Python body. The compiler
/// compares the selected source generation with its captured reference and
/// retains the actual compiled symbol in the existing app resolver. This guard
/// checks the current executable/code/default shape, not a module/class name.
#[cfg(feature = "molt_gpu_primitives")]
pub(crate) fn is_compiled_body_materialization(
    py: &PyToken<'_>,
    bits: u64,
    symbol: &str,
    arity: u64,
    defaults: &[u64],
) -> bool {
    use crate::object::function_metadata::FunctionMetadataField;
    let Some(target) = try_app_resolve_runtime_callable(symbol) else {
        return false;
    };
    let Some(function) = obj_from_bits(bits).as_ptr() else {
        return false;
    };
    unsafe {
        // Ordinary compiled construction (`molt_func_new`) leaves the class
        // edge zero; `type_of_bits` owns the meaning of that shape.
        if object_type_id(function) != TYPE_ID_FUNCTION
            || crate::builtins::type_ops::type_of_bits(py, bits)
                != crate::builtin_classes(py).function
            || crate::function_mutation_version(function) != 0
            || crate::function_fn_ptr(function) != target
            || crate::function_arity(function) != arity
            || crate::function_call_abi(function) != crate::FunctionCallAbi::Positional
        {
            return false;
        }
        let Some(code) = obj_from_bits(crate::function_code_bits(function)).as_ptr() else {
            return false;
        };
        if object_type_id(code) != crate::TYPE_ID_CODE
            || crate::object::layout::code_frame_slot_id(code).is_none()
        {
            return false;
        }
        let Some(identity) = crate::object::layout::code_callable_identity(code) else {
            return false;
        };
        if identity.fn_ptr != target
            || identity.arity != arity
            || identity.call_abi != crate::function_call_abi(function)
            || identity.custody != crate::object::layout::function_entry_custody(function)
            || identity.trampoline_ptr != crate::function_trampoline_ptr(function)
            || !function_default_bits_are(function, defaults.len(), |i| defaults[i])
        {
            return false;
        }
        // The admitted reference cohort has no keyword-only defaults. A newly
        // constructed FunctionType can otherwise change them without changing
        // the code object or borrowing another function's mutation counter.
        let keyword_defaults = FunctionMetadataField::KeywordDefaults
            .load(function)
            .unwrap_or(MoltObject::none().bits());
        if obj_from_bits(keyword_defaults).is_none() {
            return true;
        }
        obj_from_bits(keyword_defaults)
            .as_ptr()
            .is_some_and(|dict| {
                crate::object::object_is_exact_builtin_dict(py, dict) && crate::dict_len(dict) == 0
            })
    }
}

/// Whether a function binds exactly these canonical `__defaults__`, decided
/// without allocation or Python equality. Both materialization families use
/// this owner; their caller supplies the admitted immutable default bits.
pub(super) unsafe fn function_defaults_are(
    _py: &PyToken<'_>,
    function: *mut u8,
    defaults: &[IntrinsicDefaultValue],
) -> bool {
    unsafe {
        function_default_bits_are(function, defaults.len(), |i| {
            intrinsic_default_bits(_py, defaults[i])
        })
    }
}

unsafe fn function_default_bits_are(
    function: *mut u8,
    len: usize,
    expected: impl Fn(usize) -> u64,
) -> bool {
    unsafe {
        let defaults_bits = crate::object::function_metadata::FunctionMetadataField::Defaults
            .load(function)
            .unwrap_or(MoltObject::none().bits());
        if obj_from_bits(defaults_bits).is_none() {
            return len == 0;
        }
        let Some(tuple) = obj_from_bits(defaults_bits).as_ptr() else {
            return false;
        };
        if object_type_id(tuple) != TYPE_ID_TUPLE {
            return false;
        }
        crate::object::seq_access::with_immutable_tuple_slice(tuple, |items| {
            items.len() == len
                && items
                    .iter()
                    .enumerate()
                    .all(|(i, &item)| item == expected(i))
        })
        .unwrap_or(false)
    }
}

fn resolve_intrinsic_func(
    _py: &PyToken<'_>,
    requested_name: &str,
    cache_result: bool,
) -> Result<u64, IntrinsicResolveError> {
    let Some(row) = IntrinsicRow::find(requested_name) else {
        return Err(IntrinsicResolveError::Unknown);
    };
    let spec = row.spec();
    if spec.callable.is_none() {
        return Err(IntrinsicResolveError::NotCallable);
    }
    let Some(fn_ptr) = resolve_intrinsic_callable(spec) else {
        return Err(IntrinsicResolveError::MissingSymbol);
    };
    // Materialization refuses to start under a pending exception; reuse
    // follows the same admission.
    if exception_pending(_py) {
        return Err(IntrinsicResolveError::AllocFailed);
    }
    let build = || build_intrinsic_func(_py, fn_ptr, spec.arity, spec.defaults, spec.public);
    // Public native functions have one identity even when compiled modules
    // acquire them before their public provider initializes. Internal
    // implementation handles remain private to their caller.
    let public_function = spec
        .public
        .is_some_and(|public| public.identity().kind == PublicObjectKind::BuiltinFunctionOrMethod);
    if !cache_result && !public_function {
        return build().ok_or(IntrinsicResolveError::AllocFailed);
    }
    let slot = runtime_state(_py).intrinsic_functions.slot(row);
    let bits = crate::object::init_atomic_bits(_py, slot, || build().unwrap_or(0));
    if bits == 0 {
        return Err(IntrinsicResolveError::AllocFailed);
    }
    // The slot keeps its own reference; the caller owns this one.
    inc_ref_bits(_py, bits);
    Ok(bits)
}

pub(crate) fn try_resolve_intrinsic_func(
    _py: &PyToken<'_>,
    requested_name: &str,
    cache_result: bool,
) -> Result<Option<u64>, ()> {
    if exception_pending(_py) {
        return Err(());
    }
    match resolve_intrinsic_func(_py, requested_name, cache_result) {
        Ok(bits) => Ok(Some(bits)),
        Err(
            IntrinsicResolveError::Unknown
            | IntrinsicResolveError::NotCallable
            | IntrinsicResolveError::MissingSymbol,
        ) => Ok(None),
        Err(IntrinsicResolveError::AllocFailed) => {
            ensure_registry_memory_error(_py, "intrinsic resolution failed");
            Err(())
        }
    }
}

/// Publication and implicit reads select the same typed, runtime-owned object.
pub(crate) fn class_builder_bits(py: &PyToken<'_>) -> Option<u64> {
    crate::object::builders::canonical_class_builder_bits(py, || {
        let identity = PublicObjectId::BuildClassBuiltin;
        let signature = identity
            .call_signature(crate::object::ops_sys::runtime_target_at_least(py, 3, 14))
            .expect("class builder has a generated public call signature");
        alloc_intrinsic_func(
            py,
            fn_ref!(molt_build_class_builtin),
            signature
                .arity
                .try_into()
                .expect("generated intrinsic arity fits its ABI"),
            &[],
            Some(identity),
        )
    })
}

/// Clear the per-app callable resolver after runtime shutdown in tests.
#[cfg(test)]
pub(crate) fn reset_for_testing() {
    APP_CALLABLE_RESOLVER_ADDRESS.store(0, Ordering::SeqCst);
}

/// Runtime implementation of require_intrinsic(name, namespace=None) -> function.
///
/// `_intrinsics` exports this function. The optional namespace is accepted and
/// not read: resolution is runtime-global.
pub(crate) fn molt_require_intrinsic_runtime_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    namespace_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = namespace_bits;
        let trace = runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_REQUIRE_INTRINSIC);
        let name_obj = obj_from_bits(name_bits);
        let Some(name_ptr) = name_obj.as_ptr() else {
            if trace {
                eprintln!("molt require_intrinsic: non-pointer arg bits=0x{name_bits:x}");
            }
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "intrinsic name must be str",
            );
        };
        inc_ref_bits(_py, name_bits);
        let _name_owner = crate::PtrDropGuard::new(_py, name_ptr);
        let name = unsafe {
            if object_type_id(name_ptr) != TYPE_ID_STRING {
                return if trace {
                    eprintln!(
                        "molt require_intrinsic: arg type={} bits=0x{name_bits:x}",
                        object_type_name(_py, TypeNameForm::TpName, name_obj.bits()),
                    );
                    raise_exception::<u64>(_py, BuiltinExc::TypeError, "intrinsic name must be str")
                } else {
                    raise_exception::<u64>(_py, BuiltinExc::TypeError, "intrinsic name must be str")
                };
            }
            let len = string_len(name_ptr);
            let bytes = std::slice::from_raw_parts(string_bytes(name_ptr), len);
            std::str::from_utf8(bytes).unwrap_or("")
        };
        if trace {
            let resolved =
                IntrinsicRow::find(name).and_then(|row| resolve_intrinsic_callable(row.spec()));
            eprintln!(
                "molt require_intrinsic: name={} resolved={}",
                name,
                resolved
                    .map(|callable| format!(
                        "key=0x{:x} target={:p}",
                        callable.key, callable.target
                    ))
                    .unwrap_or_else(|| "<none>".to_string())
            );
        }
        match resolve_intrinsic_func(_py, name, true) {
            Ok(func_bits) => func_bits,
            Err(IntrinsicResolveError::AllocFailed) => {
                if trace {
                    eprintln!(
                        "molt require_intrinsic: alloc_function_obj failed for {}",
                        name
                    );
                }
                if exception_pending(_py) {
                    MoltObject::none().bits()
                } else {
                    raise_exception::<u64>(
                        _py,
                        BuiltinExc::MemoryError,
                        &format!("failed to allocate intrinsic function: {name}"),
                    )
                }
            }
            Err(IntrinsicResolveError::NotCallable) => raise_exception::<u64>(
                _py,
                BuiltinExc::RuntimeError,
                &format!("intrinsic is a raw non-callable ABI: {name}"),
            ),
            Err(IntrinsicResolveError::Unknown | IntrinsicResolveError::MissingSymbol) => {
                raise_exception::<u64>(
                    _py,
                    BuiltinExc::RuntimeError,
                    &format!("intrinsic unavailable: {name}"),
                )
            }
        }
    })
}

pub(crate) fn molt_load_intrinsic_runtime_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
    namespace_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let _ = namespace_bits;
        let name_obj = obj_from_bits(name_bits);
        let Some(name_ptr) = name_obj.as_ptr() else {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::TypeError,
                "intrinsic name must be str",
            );
        };
        inc_ref_bits(_py, name_bits);
        let _name_owner = crate::PtrDropGuard::new(_py, name_ptr);
        let name = unsafe {
            if object_type_id(name_ptr) != TYPE_ID_STRING {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "intrinsic name must be str",
                );
            }
            let len = string_len(name_ptr);
            let bytes = std::slice::from_raw_parts(string_bytes(name_ptr), len);
            std::str::from_utf8(bytes).unwrap_or("")
        };
        match resolve_intrinsic_func(_py, name, true) {
            Ok(func_bits) => func_bits,
            Err(
                IntrinsicResolveError::Unknown
                | IntrinsicResolveError::NotCallable
                | IntrinsicResolveError::MissingSymbol,
            ) => MoltObject::none().bits(),
            Err(IntrinsicResolveError::AllocFailed) => {
                if exception_pending(_py) {
                    MoltObject::none().bits()
                } else {
                    raise_exception::<u64>(
                        _py,
                        BuiltinExc::MemoryError,
                        &format!("failed to allocate intrinsic function: {name}"),
                    )
                }
            }
        }
    })
}

pub(crate) fn molt_runtime_active_runtime_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, { MoltObject::from_bool(true).bits() })
}

include!("../attached_exports_generated/intrinsics/registry.rs");

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::Ordering;

    /// The shared function an intrinsic's slot holds.
    fn shared_function(py: &PyToken<'_>, name: &str) -> Option<u64> {
        let slot = runtime_state(py)
            .intrinsic_functions
            .slot(IntrinsicRow::find(name).expect("intrinsic row"));
        Some(slot.load(Ordering::Acquire)).filter(|&bits| bits != 0)
    }

    #[test]
    fn compiled_intrinsic_handles_bind_manifest_defaults_without_public_attributes() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                for symbol in [
                    "molt_require_intrinsic_runtime",
                    "molt_load_intrinsic_runtime",
                ] {
                    let name = string_bits(py, symbol);
                    let function =
                        crate::builtins::functions::molt_func_new_builtin_named_attached_body(
                            py, name, 0, 0, 0, 2,
                        );
                    assert!(!exception_pending(py));
                    let ptr = obj_from_bits(function).as_ptr().unwrap();
                    unsafe {
                        assert_eq!(
                            crate::object_class_bits(ptr),
                            crate::builtin_classes(py).builtin_function_or_method
                        );
                        let defaults = crate::call::function::function_metadata_bits(
                            py,
                            ptr,
                            crate::object::function_metadata::FunctionMetadataField::Defaults,
                        );
                        let tuple = obj_from_bits(defaults).as_ptr().unwrap();
                        assert_eq!(
                            crate::object::seq_access::with_immutable_tuple_slice(tuple, |items| {
                                items == [MoltObject::none().bits()]
                            }),
                            Some(true),
                        );
                    }
                    let request = string_bits(py, "molt_capabilities_has");
                    let resolved =
                        unsafe { crate::call::function::call_function_obj1(py, function, request) };
                    assert!(!exception_pending(py));
                    assert!(obj_from_bits(resolved).as_ptr().is_some());
                    let defaults_name = string_bits(py, "__defaults__");
                    crate::molt_get_attr_name_attached_body(py, function, defaults_name);
                    assert!(exception_pending(py));
                    assert!(crate::builtins::attr::exception_is_attribute_error(
                        py,
                        crate::exception_last_bits_noinc(py).unwrap(),
                    ));
                    crate::clear_exception(py);
                    for bits in [name, function, request, resolved, defaults_name] {
                        dec_ref_bits(py, bits);
                    }
                }
            });
        });
    }

    #[test]
    fn intrinsic_apis_borrow_names_without_leaking_a_reference() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                let name =
                    crate::object::builders::alloc_string_nointern(py, b"molt_capabilities_has");
                assert!(!name.is_null());
                let bits = MoltObject::from_ptr(name).bits();
                let owners = unsafe { (*crate::header_from_obj_ptr(name)).ref_count_snapshot() };
                for resolve in [
                    molt_require_intrinsic_runtime as unsafe extern "C" fn(u64, u64, u64) -> u64,
                    molt_load_intrinsic_runtime,
                ] {
                    let function =
                        unsafe { resolve(py.attached_context(), bits, MoltObject::none().bits()) };
                    assert!(!exception_pending(py));
                    assert!(obj_from_bits(function).as_ptr().is_some());
                    assert_eq!(
                        unsafe { (*crate::header_from_obj_ptr(name)).ref_count_snapshot() },
                        owners
                    );
                    dec_ref_bits(py, function);
                }
                dec_ref_bits(py, bits);
            });
        });
    }

    #[test]
    fn optional_intrinsic_resolution_distinguishes_failure_from_absence() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                assert_eq!(
                    try_resolve_intrinsic_func(py, "molt_not_an_intrinsic", false),
                    Ok(None)
                );
                let denied = deny_allocation();
                assert_eq!(
                    try_resolve_intrinsic_func(py, "molt_capabilities_has", false),
                    Err(())
                );
                drop(denied);
                assert!(exception_pending(py));
                crate::clear_exception(py);
            });
        });
    }

    #[test]
    fn ssl_intrinsic_presence_matches_the_network_provider() {
        assert!(resolve_symbol("molt_ssl_cert_none").is_some());
        assert!(resolve_symbol("molt_ssl_context_new").is_some());
        for name in ["molt_ssl_wrap_socket", "molt_ssl_socket_read"] {
            assert_eq!(resolve_symbol(name).is_some(), cfg!(molt_net), "{name}");
        }
    }

    #[cfg(not(feature = "stdlib_http"))]
    #[test]
    fn http_intrinsics_do_not_resolve_when_stdlib_http_is_disabled() {
        assert!(resolve_symbol("molt_http_client_connection_new").is_none());
    }

    #[cfg(not(feature = "stdlib_regex"))]
    #[test]
    fn regex_engine_intrinsics_do_not_resolve_when_stdlib_regex_is_disabled() {
        // Every `molt_re_*` entry point lives in the `molt-runtime-regex` leaf
        // crate, so nothing `molt_re_*` links when the feature is off.
        assert!(resolve_symbol("molt_re_group_values").is_none());
        assert!(resolve_symbol("molt_re_compile").is_none());
        assert!(resolve_symbol("molt_re_execute").is_none());
        assert!(resolve_symbol("molt_re_match_group").is_none());
    }

    /// Every declaration projects directly onto one canonical executable.
    #[test]
    fn intrinsic_specs_reference_canonical_runtime_signatures() {
        for spec in INTRINSICS {
            let target = find_spec(spec.symbol).expect("canonical runtime declaration");
            assert_eq!(target.name, target.symbol);
            assert_eq!(spec.arity, target.arity);
        }
    }

    #[test]
    fn builtin_spellings_and_intrinsic_names_have_distinct_metadata_authorities() {
        for (python_name, runtime_name) in [
            ("len", "molt_len"),
            ("globals", "molt_globals_builtin"),
            ("locals", "molt_locals_builtin"),
            ("vars", "molt_vars_builtin"),
            ("__import__", "molt_importlib_import_transaction"),
        ] {
            let info = crate::builtins::functions::python_builtin_function_info(python_name)
                .unwrap_or_else(|| panic!("missing generated builtin mapping for {python_name}"));
            assert_eq!(info.runtime_name, runtime_name);
            assert!(find_spec(python_name).is_none());
        }

        assert!(
            find_spec("getframe").is_none(),
            "an unlisted Python spelling must not prefix-guess molt_getframe"
        );
        assert!(find_spec("molt_getframe").is_some());
        assert!(find_spec("_molt_getframe").is_none());

        let import_info = crate::builtins::functions::python_builtin_function_info("__import__")
            .expect("generated __import__ callable metadata");
        assert_eq!(import_info.arity, 5);
        assert_eq!(
            import_info.pos_or_kw_params,
            &["name", "globals", "locals", "fromlist", "level"]
        );
        assert_eq!(
            format!("{:?}", import_info.defaults),
            "[Missing, None, EmptyTuple, Int(0)]"
        );
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "materialization identity compares native callable addresses"
    )]
    fn public_intrinsic_names_and_identity_survive_compiled_materialization() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(py, {
                // Independent CPython method declarations: suffix stripping
                // loses spelling/case; socketserver.time retains monotonic.
                // A row exists only in builds whose resolver provides it.
                for (runtime, expected) in [
                    #[cfg(feature = "stdlib_math")]
                    ("molt_math_floor", "floor"),
                    ("molt_operator_and", "and_"),
                    ("molt_operator_countof", "countOf"),
                    ("molt_operator_inv", "inv"),
                    #[cfg(feature = "stdlib_serial")]
                    ("molt_binascii_hexlify", "hexlify"),
                    #[cfg(feature = "stdlib_serial")]
                    ("molt_binascii_unhexlify", "unhexlify"),
                    ("molt_json_scanstring_obj", "scanstring"),
                    ("molt_time_monotonic", "monotonic"),
                ] {
                    let spec = find_spec(runtime).unwrap();
                    let target = app_fn_ptr(runtime);
                    let unnamed = build_intrinsic_func(py, target, spec.arity, spec.defaults, None)
                        .expect("unnamed control callable");
                    assert!(!is_runtime_materialization(
                        py,
                        unnamed,
                        target.key,
                        spec.arity,
                        spec.defaults,
                        spec.public
                    ));
                    dec_ref_bits(py, unnamed);
                    let compiled = resolve_intrinsic_func(py, runtime, false)
                        .expect("compiled public intrinsic");
                    for cache in [false, true] {
                        let function = resolve_intrinsic_func(py, runtime, cache)
                            .expect("public intrinsic materialization");
                        assert_eq!(function, compiled, "{runtime}/{cache}");
                        for field in ["__name__", "__qualname__"] {
                            let key = string_bits(py, field);
                            let value = crate::molt_get_attr_name_attached_body(py, function, key);
                            assert_eq!(
                                crate::string_obj_to_owned(obj_from_bits(value)).as_deref(),
                                Some(expected),
                                "{runtime}/{field}/{cache}"
                            );
                            dec_ref_bits(py, value);
                            dec_ref_bits(py, key);
                        }
                        assert!(!exception_pending(py));
                        dec_ref_bits(py, function);
                    }
                    dec_ref_bits(py, compiled);
                }
                // CPython publishes distinct methods even with one implementation.
                for (alias, original) in [
                    ("molt_operator_inv", "molt_operator_invert"),
                    #[cfg(feature = "stdlib_serial")]
                    ("molt_binascii_hexlify", "molt_binascii_b2a_hex"),
                    #[cfg(feature = "stdlib_serial")]
                    ("molt_binascii_unhexlify", "molt_binascii_a2b_hex"),
                ] {
                    let original_bits = resolve_intrinsic_func(py, original, true).unwrap();
                    let alias_bits = resolve_intrinsic_func(py, alias, true).unwrap();
                    assert_ne!(alias_bits, original_bits);
                    let original_ptr = obj_from_bits(original_bits).as_ptr().unwrap();
                    let alias_ptr = obj_from_bits(alias_bits).as_ptr().unwrap();
                    unsafe {
                        assert_eq!(
                            crate::function_fn_ptr(alias_ptr),
                            crate::function_fn_ptr(original_ptr)
                        );
                    }
                    let key = string_bits(py, "__name__");
                    let value = crate::molt_get_attr_name_attached_body(py, alias_bits, key);
                    assert_eq!(
                        crate::string_obj_to_owned(obj_from_bits(value)).as_deref(),
                        find_spec(alias)
                            .unwrap()
                            .public
                            .map(|id| id.identity().name.as_str())
                    );
                    for bits in [value, key, alias_bits, original_bits] {
                        dec_ref_bits(py, bits);
                    }
                    assert!(!exception_pending(py));
                }
            });
        });
    }

    #[test]
    fn non_callable_intrinsics_cannot_be_materialized_through_runtime_lookup() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            for name in [
                "molt_dict_getitem_borrowed",
                "molt_list_getitem_borrowed",
                "molt_tuple_getitem_borrowed",
                "molt_exception_pending",
                "molt_async_work_poll_and_exception_pending",
                "molt_gpu_prim_realize",
                "molt_gpu_prim_dtype",
                "molt_gpu_prim_nbytes",
                "molt_gpu_prim_free",
                "molt_gpu_prim_contiguous",
                "molt_gpu_prim_numel",
            ] {
                assert_eq!(
                    resolve_intrinsic_func(_py, name, false),
                    Err(IntrinsicResolveError::NotCallable),
                    "{name} must remain a compiler/C-ABI-only primitive"
                );
                let name_ptr = alloc_string(_py, name.as_bytes());
                assert!(!name_ptr.is_null());
                let name_bits = MoltObject::from_ptr(name_ptr).bits();
                let required = molt_require_intrinsic_runtime_attached_body(
                    _py,
                    name_bits,
                    MoltObject::none().bits(),
                );
                assert_eq!(required, MoltObject::none().bits());
                assert!(exception_pending(_py));
                let error =
                    crate::builtins::exceptions::molt_exception_last_pending_attached_body(_py);
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    _py,
                    error,
                    crate::BuiltinExc::RuntimeError
                ));
                crate::clear_exception(_py);
                dec_ref_bits(_py, error);

                let loaded = molt_load_intrinsic_runtime_attached_body(
                    _py,
                    name_bits,
                    MoltObject::none().bits(),
                );
                assert_eq!(loaded, MoltObject::none().bits());
                assert!(!exception_pending(_py));
                dec_ref_bits(_py, name_bits);
            }
        });
    }

    #[test]
    fn staged_registry_failure_leaves_live_dictionary_unchanged() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let _ = crate::molt_exception_clear_attached_body(_py);
            let live = OwnedExactDict::empty(_py).expect("live dictionary allocation");
            assert!(checked_dict_insert(
                _py,
                live.ptr,
                b"stable",
                MoltObject::from_bool(true).bits(),
            ));
            let stable_before = named_dict_value(_py, live.ptr, b"stable").unwrap();

            let publication =
                StagedDictPublication::prepare(_py, live.ptr).expect("staged dictionary copy");
            assert!(checked_dict_insert(
                _py,
                publication.staged_ptr(),
                b"partial",
                MoltObject::from_bool(true).bits(),
            ));
            assert!(!checked_dict_insert(
                _py,
                publication.staged_ptr(),
                b"rejected",
                0,
            ));
            drop(publication);

            assert!(exception_pending(_py));
            let _ = crate::molt_exception_clear_attached_body(_py);
            assert_eq!(
                named_dict_value(_py, live.ptr, b"stable").unwrap(),
                stable_before
            );
            assert_eq!(named_dict_value(_py, live.ptr, b"partial").unwrap(), None);
            assert_eq!(named_dict_value(_py, live.ptr, b"rejected").unwrap(), None);
        });
    }

    /// Deny every allocation and container growth until the guard drops.
    fn deny_allocation() -> crate::test_support::UnlimitedTrackerRestore {
        crate::resource::set_tracker(Box::new(crate::resource::LimitedTracker::new(
            &crate::resource::ResourceLimits {
                max_memory: Some(0),
                ..Default::default()
            },
        )));
        crate::test_support::restore_unlimited_tracker_on_drop()
    }

    fn string_bits(py: &PyToken<'_>, text: &str) -> u64 {
        let ptr = alloc_string(py, text.as_bytes());
        assert!(!ptr.is_null());
        MoltObject::from_ptr(ptr).bits()
    }

    /// An intrinsic's catalog identity and the target the app authority reaches.
    fn app_fn_ptr(name: &str) -> RuntimeCallableRef {
        resolve_intrinsic_callable(find_spec(name).expect("intrinsic spec"))
            .expect("test callable fixture")
    }

    fn fn_ptr_of(bits: u64) -> u64 {
        unsafe { crate::function_fn_ptr(obj_from_bits(bits).as_ptr().expect("function")) }
    }

    fn mutation_version(bits: u64) -> u64 {
        unsafe { crate::function_mutation_version(obj_from_bits(bits).as_ptr().expect("function")) }
    }

    /// Public builtin metadata is immutable; rejected writes preserve binding.
    fn reject_user_defaults(py: &PyToken<'_>, function: u64, default: i64) {
        let name = string_bits(py, "__defaults__");
        let tuple = crate::alloc_tuple(py, &[MoltObject::from_int(default).bits()]);
        assert!(!tuple.is_null());
        let tuple = MoltObject::from_ptr(tuple).bits();
        let before = mutation_version(function);
        let _ = crate::molt_set_attr_name_attached_body(py, function, name, tuple);
        assert!(exception_pending(py));
        assert!(crate::builtins::attr::exception_is_attribute_error(
            py,
            crate::exception_last_bits_noinc(py).unwrap(),
        ));
        crate::clear_exception(py);
        assert_eq!(mutation_version(function), before);
        dec_ref_bits(py, tuple);
        dec_ref_bits(py, name);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "reuse compares callable addresses from separate fn-pointer casts, which Miri's provenance model exposes as distinct"
    )]
    fn published_materialization_is_reused_without_allocation() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(_py, {
                let name = "molt_capabilities_has";
                // A failed first request leaves the slot empty for the next one.
                let denial = deny_allocation();
                assert_eq!(
                    resolve_intrinsic_func(_py, name, true),
                    Err(IntrinsicResolveError::AllocFailed)
                );
                drop(denial);
                crate::clear_exception(_py);
                assert_eq!(shared_function(_py, name), None);
                let first = resolve_intrinsic_func(_py, name, true).expect("first resolution");
                assert_eq!(shared_function(_py, name), Some(first));
                let denial = deny_allocation();
                assert_eq!(resolve_intrinsic_func(_py, name, true), Ok(first));
                assert!(!exception_pending(_py));
                drop(denial);
                dec_ref_bits(_py, first);
                dec_ref_bits(_py, first);
            });
        });
    }

    #[test]
    #[cfg_attr(miri, ignore = "reuse compares callable executable addresses")]
    fn public_dictionary_cannot_forge_intrinsic_binding_metadata() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(_py, {
                let name = "molt_capabilities_has";
                // Public dictionary spellings never replace the actual typed
                // binder owner or invalidate an unchanged intrinsic callable.
                for field in [
                    "__defaults__",
                    "__kwdefaults__",
                    "__molt_arg_names__",
                    "__molt_posonly__",
                    "__molt_kwonly_names__",
                    "__molt_vararg__",
                    "__molt_varkw__",
                    "__molt_bind_kind__",
                ] {
                    let original = resolve_intrinsic_func(_py, name, true).unwrap();
                    let ptr = obj_from_bits(original).as_ptr().unwrap();
                    unsafe {
                        assert!({
                            match crate::dynamic_attr_name_bits(_py, b"note") {
                                Some(name) => {
                                    let result = crate::call::class_init::function_set_attr_bits(
                                        _py,
                                        ptr,
                                        name,
                                        MoltObject::from_int(42).bits(),
                                    );
                                    crate::dec_ref_bits(_py, name);
                                    result
                                }
                                None => false,
                            }
                        });
                        // An unrelated attribute must not invalidate reuse.
                        assert_eq!(resolve_intrinsic_func(_py, name, true), Ok(original));
                        dec_ref_bits(_py, original);
                        let dictionary = obj_from_bits(crate::function_dict_bits(ptr))
                            .as_ptr()
                            .unwrap();
                        let key = string_bits(_py, field);
                        assert!(dict_set_in_place(
                            _py,
                            dictionary,
                            key,
                            MoltObject::from_int(1).bits()
                        ));
                        assert_eq!(mutation_version(original), 0, "{field}");
                        let replacement = resolve_intrinsic_func(_py, name, true).unwrap();
                        assert_eq!(replacement, original, "{field}");
                        assert_eq!(fn_ptr_of(replacement), fn_ptr_of(original));
                        assert_eq!(shared_function(_py, name), Some(replacement));
                        dec_ref_bits(_py, key);
                        dec_ref_bits(_py, replacement);
                    }
                    dec_ref_bits(_py, original);
                }
                assert!(!exception_pending(_py));
            });
        });
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "reuse compares callable addresses from separate fn-pointer casts, which Miri's provenance model exposes as distinct"
    )]
    fn internal_compiled_resolution_is_private_to_its_caller() {
        crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
            crate::with_gil_entry_nopanic!(_py, {
                let canonical = "molt_require_intrinsic_runtime";
                let shared = resolve_intrinsic_func(_py, canonical, true).expect("publication");
                let private =
                    resolve_intrinsic_func(_py, canonical, false).expect("private callable");
                assert_ne!(private, shared);
                assert_eq!(shared_function(_py, canonical), Some(shared));
                // Private and published handles use the same default authority.
                // Neither permits public writes to its internal binder metadata.
                reject_user_defaults(_py, private, 3);
                let spec = find_spec(canonical).unwrap();
                for function in [private, shared] {
                    assert!(unsafe {
                        function_defaults_are(
                            _py,
                            obj_from_bits(function).as_ptr().unwrap(),
                            spec.defaults,
                        )
                    });
                    assert_eq!(mutation_version(function), 0);
                }
                assert_eq!(resolve_intrinsic_func(_py, canonical, true), Ok(shared));
                for bits in [shared, shared, private] {
                    dec_ref_bits(_py, bits);
                }
                assert!(!exception_pending(_py));
            });
        });
    }

    /// A fake per-app resolver that returns a sentinel address for one known
    /// name and 0 (not found) for everything else, matching the ABI of the
    /// backend-emitted app callable resolver.
    extern "C" fn fake_app_resolver(name_ptr: *const u8, name_len: usize) -> u64 {
        let bytes = unsafe { core::slice::from_raw_parts(name_ptr, name_len) };
        if bytes == b"molt_known_intrinsic" {
            0xDEAD_BEEF
        } else {
            0
        }
    }

    #[test]
    #[cfg(feature = "molt_gpu_primitives")]
    #[cfg_attr(miri, ignore = "app resolver function address exposure")]
    fn gpu_compiled_body_requires_registered_executable_identity_and_shape() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        let resolver =
            crate::provenance::abi::expose_function_address(fake_app_resolver as *const ());
        crate::with_gil_entry_nopanic!(py, {
            let function_class = crate::builtin_classes(py).function;
            let _resolver = std::mem::DropGuard::new(
                APP_CALLABLE_RESOLVER_ADDRESS.swap(
                    usize::try_from(resolver).expect("function address fits"),
                    Ordering::SeqCst,
                ),
                |state| {
                    APP_CALLABLE_RESOLVER_ADDRESS.store(state, Ordering::SeqCst);
                },
            );
            unsafe {
                // Production shape: `molt_func_new` publishes no class edge.
                let function = crate::object::builders::alloc_test_function_obj(py, 0xDEAD_BEEF, 0);
                assert!(!function.is_null());
                assert_eq!(crate::object_class_bits(function), 0);
                let _owner = crate::PtrDropGuard::preserving(py, function);
                let bits = MoltObject::from_ptr(function).bits();
                let code = obj_from_bits(crate::ensure_function_code_bits(py, function))
                    .as_ptr()
                    .expect("published code");
                assert!(!is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_known_intrinsic",
                    0,
                    &[],
                ));
                crate::object::layout::code_set_frame_slot_id(code, 731);
                assert!(is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_known_intrinsic",
                    0,
                    &[],
                ));
                assert!(!is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_unknown_intrinsic_xyz",
                    0,
                    &[],
                ));
                assert!(!is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_known_intrinsic",
                    1,
                    &[],
                ));
                assert!(!is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_known_intrinsic",
                    0,
                    &[MoltObject::none().bits()],
                ));
                let other = crate::object::builders::alloc_test_function_obj(py, 0xF00D, 0);
                assert!(!other.is_null());
                assert!(crate::object::object_init_class_edge_unpublished(
                    py,
                    other,
                    function_class,
                    crate::object::ClassEdgeOwnership::Owned,
                ));
                let _other_owner = crate::PtrDropGuard::preserving(py, other);
                let other_code = obj_from_bits(crate::ensure_function_code_bits(py, other))
                    .as_ptr()
                    .expect("other code");
                crate::object::layout::code_set_frame_slot_id(other_code, 732);
                assert!(!is_compiled_body_materialization(
                    py,
                    MoltObject::from_ptr(other).bits(),
                    "molt_known_intrinsic",
                    0,
                    &[],
                ));
                // An explicit edge naming another class refuses admission.
                let foreign = crate::object::builders::alloc_test_function_obj(py, 0xDEAD_BEEF, 0);
                assert!(!foreign.is_null());
                assert!(crate::object::object_init_class_edge_unpublished(
                    py,
                    foreign,
                    crate::builtin_classes(py).builtin_function_or_method,
                    crate::object::ClassEdgeOwnership::Owned,
                ));
                let _foreign_owner = crate::PtrDropGuard::preserving(py, foreign);
                let foreign_code = obj_from_bits(crate::ensure_function_code_bits(py, foreign))
                    .as_ptr()
                    .expect("foreign code");
                crate::object::layout::code_set_frame_slot_id(foreign_code, 733);
                assert!(!is_compiled_body_materialization(
                    py,
                    MoltObject::from_ptr(foreign).bits(),
                    "molt_known_intrinsic",
                    0,
                    &[],
                ));
                crate::bump_function_mutation_version(function);
                assert!(!is_compiled_body_materialization(
                    py,
                    bits,
                    "molt_known_intrinsic",
                    0,
                    &[],
                ));
                assert!(!crate::exception_pending(py));
            }
        });
    }

    /// When a resolver is registered, `try_app_resolve_runtime_callable` must
    /// delegate to it: hits return the resolver's address, misses return `None`. It must NOT
    /// fall back to `resolve_symbol` on native (that path is left dead-strippable).
    #[test]
    #[cfg_attr(
        miri,
        ignore = "fn-pointer-as-u64 sentinel address comparison is not modelled under Miri's strict provenance"
    )]
    fn app_resolver_used_when_registered() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        APP_CALLABLE_RESOLVER_ADDRESS.store(0, Ordering::SeqCst);

        let ret = molt_set_app_callable_resolver(crate::provenance::abi::expose_function_address(
            fake_app_resolver as *const (),
        ));
        assert_eq!(ret, 0, "first registration should return 0 (success)");

        assert_eq!(
            try_app_resolve_runtime_callable("molt_known_intrinsic"),
            Some(0xDEAD_BEEF),
            "registered resolver must be consulted for known names"
        );
        assert_eq!(
            try_app_resolve_runtime_callable("molt_unknown_intrinsic_xyz"),
            None,
            "registered resolver returning 0 must surface as None"
        );
        for symbol in ["molt_len", "molt_vars_builtin", "molt_globals_builtin"] {
            assert_eq!(
                try_app_resolve_target(symbol),
                None,
                "installed resolver misses must not fall back to test fixtures: {symbol}"
            );
        }

        // Clean up for other tests sharing the process-global statics.
        APP_CALLABLE_RESOLVER_ADDRESS.store(0, Ordering::SeqCst);
    }

    /// The resolver registration is one-shot: a second call must be ignored so a
    /// later (e.g. attacker-controlled or re-entrant) registration cannot
    /// override the compiler-generated resolver installed by the main stub.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "fn-pointer-as-u64 sentinel address comparison is not modelled under Miri's strict provenance"
    )]
    fn app_resolver_one_shot_guard() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        APP_CALLABLE_RESOLVER_ADDRESS.store(0, Ordering::SeqCst);

        let first = molt_set_app_callable_resolver(0x1000);
        assert_eq!(first, 0, "first registration should return 0 (success)");
        assert_eq!(
            APP_CALLABLE_RESOLVER_ADDRESS.load(Ordering::SeqCst),
            0x1000,
            "resolver address should be 0x1000 after first registration"
        );

        // Second registration must be silently ignored.
        let second = molt_set_app_callable_resolver(0x2000);
        assert_eq!(second, 0, "second registration should also return 0");
        assert_eq!(
            APP_CALLABLE_RESOLVER_ADDRESS.load(Ordering::SeqCst),
            0x1000,
            "resolver address must still be 0x1000, NOT 0x2000"
        );

        // Clean up.
        APP_CALLABLE_RESOLVER_ADDRESS.store(0, Ordering::SeqCst);
    }
}
