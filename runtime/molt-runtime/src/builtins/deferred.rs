//! Deferred import declarations (CPython 3.15, Objects/lazyimportobject.c).
//! A root owns its declaration's builtins mapping and absolute import name.
//! A projection owns its parent and attribute. Resolution always consults the
//! current import hook; publication belongs to the namespace being read.

use crate::builtins::frames::frame_stack_source_entry;
use crate::object::{MoltHeader, alloc_object, object_type_id};
use crate::{
    BuiltinExc, MoltObject, PyToken, RuntimeName, inc_ref_bits, obj_from_bits, raise_exception,
};
use std::sync::Mutex;

#[repr(C)]
#[derive(Clone, Copy)]
struct Declaration {
    builtins: u64,
    source: u64,
    attribute: u64,
    code: u64,
    line: i64,
    location: u64,
    kind: Binding,
}

#[derive(Clone, Copy)]
enum Binding {
    Import,
    Projection,
}

/// Visit and detach the same four owned references without projecting any
/// non-reference fields. Clearing an edge leaves a null word.
pub(crate) unsafe fn owned_slots(ptr: *mut u8) -> [*mut u64; 4] {
    let value = ptr.cast::<Declaration>();
    unsafe {
        [
            &raw mut (*value).builtins,
            &raw mut (*value).source,
            &raw mut (*value).attribute,
            &raw mut (*value).code,
        ]
    }
}
pub(crate) fn is_declaration(bits: u64) -> bool {
    obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_LAZY_IMPORT })
}

#[derive(Clone, Copy, Default)]
pub(crate) struct DeclarationOrigin {
    code: u64,
    line: i64,
    location: u64,
}

impl DeclarationOrigin {
    fn current() -> Self {
        let frame = frame_stack_source_entry();
        let code = frame.map_or(0, |entry| entry.code_bits);
        let line = frame.map_or(0, |entry| entry.source_line());
        let location = frame.map_or(0, |entry| entry.frozen_location_word());
        Self {
            code,
            line,
            location,
        }
    }
}

fn allocate(
    py: &PyToken<'_>,
    builtins: u64,
    source: u64,
    attribute: u64,
    origin: DeclarationOrigin,
    kind: Binding,
) -> u64 {
    let DeclarationOrigin {
        code,
        line,
        location,
    } = origin;
    let size = size_of::<MoltHeader>() + size_of::<Declaration>();
    let ptr = alloc_object(py, size, crate::TYPE_ID_LAZY_IMPORT);
    if ptr.is_null() {
        return raise_exception(
            py,
            BuiltinExc::MemoryError,
            "unable to allocate lazy import",
        );
    }
    for bits in [builtins, source, attribute, code] {
        if bits != 0 {
            inc_ref_bits(py, bits);
        }
    }
    unsafe {
        ptr.cast::<Declaration>().write(Declaration {
            builtins,
            source,
            attribute,
            code,
            line,
            location,
            kind,
        });
    }
    unsafe {
        crate::object::gc::gc_publish_initialized(py, ptr);
    }
    MoltObject::from_ptr(ptr).bits()
}

/// A root's source is an absolute Unicode name. IMPORT_FROM stores a child
/// whose source is another declaration. The source slots hold the ancestors
/// throughout arbitrary callbacks, including when a module binding is deleted.
pub(crate) fn root(py: &PyToken<'_>, builtins: u64, name: u64, fromlist: u64) -> u64 {
    allocate(
        py,
        builtins,
        name,
        fromlist,
        DeclarationOrigin::current(),
        Binding::Import,
    )
}

pub(crate) fn projection(py: &PyToken<'_>, parent: u64, name: u64) -> u64 {
    let ptr = obj_from_bits(parent)
        .as_ptr()
        .expect("IMPORT_FROM declaration");
    let fields = unsafe { &*ptr.cast::<Declaration>() };
    if matches!(fields.kind, Binding::Import)
        && obj_from_bits(fields.attribute)
            .as_ptr()
            .is_some_and(|p| unsafe {
                object_type_id(p) == crate::TYPE_ID_TUPLE
                    && crate::object::layout::tuple_storage_len(p) != 0
            })
    {
        match loaded_attribute(py, fields.source, name) {
            Ok(Some(value)) => return value,
            Ok(None) => {}
            Err(error) => return error,
        }
    }
    allocate(
        py,
        0,
        parent,
        name,
        DeclarationOrigin::current(),
        Binding::Projection,
    )
}

use super::exceptions::ExceptionValue;
use super::module_table::{ModuleExecutionGuard, ModuleLockFailure};

/// An explicit resolve has no publication target. A by-name read owns the
/// snapshot received from the namespace, even if the binding disappears.
enum Destination {
    Explicit,
    Namespace { dictionary: u64, key: u64 },
}

pub(super) fn read_binding(
    py: &PyToken<'_>,
    dictionary: u64,
    key: u64,
    owned: u64,
) -> Result<Option<u64>, ()> {
    if !is_declaration(owned) {
        return Ok(Some(owned));
    }
    let snapshot = ExceptionValue::adopt(py, owned);
    let dictionary = ExceptionValue::pin(py, dictionary);
    let key = ExceptionValue::pin(py, key);
    force(
        py,
        snapshot.bits(),
        Destination::Namespace {
            dictionary: dictionary.bits(),
            key: key.bits(),
        },
    )
}

pub(crate) fn resolve(py: &PyToken<'_>, declaration: u64) -> u64 {
    if !is_declaration(declaration) {
        return raise_exception(py, BuiltinExc::TypeError, "expected a lazy import");
    }
    let snapshot = ExceptionValue::pin(py, declaration);
    match force(py, snapshot.bits(), Destination::Explicit) {
        Ok(Some(bits)) => bits,
        Ok(None) => unreachable!("explicit resolution has no row"),
        Err(()) => MoltObject::none().bits(),
    }
}

fn force(py: &PyToken<'_>, declaration: u64, target: Destination) -> Result<Option<u64>, ()> {
    let guard = match ModuleExecutionGuard::force(py, declaration) {
        Ok(guard) => guard,
        Err(ModuleLockFailure::Exception) => return Err(()),
        Err(ModuleLockFailure::Cycle) => {
            let name = display_name(declaration, true);
            let none = MoltObject::none().bits();
            super::exceptions::raise_structured_import_error(
                py,
                BuiltinExc::ImportCycleError,
                format!("cannot import name '{name}' (most likely due to a circular import)")
                    .as_bytes(),
                request(declaration).0.source,
                none,
                none,
            );
            return Err(());
        }
    };
    let result = ExceptionValue::adopt(py, resolve_import(py, declaration));
    if crate::exception_pending(py) {
        add_declaration_cause(py, declaration);
        return Err(());
    }
    if let Destination::Namespace { dictionary, key } = target {
        if let Some(ptr) = obj_from_bits(dictionary).as_ptr()
            && unsafe { crate::object_is_exact_builtin_dict(py, ptr) }
        {
            let displaced = unsafe {
                crate::object::ops::dict_replace_if_same(py, ptr, key, declaration, result.bits())?
            };
            drop(guard);
            drop(displaced);
        } else if let Some(live) = super::modules::raw_namespace_item(py, dictionary, key)? {
            let live = ExceptionValue::adopt(py, live);
            if live.bits() == declaration {
                let written =
                    crate::molt_setitem_method_attached_body(py, dictionary, key, result.bits());
                crate::dec_ref_bits(py, written);
                if crate::exception_pending(py) {
                    return Err(());
                }
            }
        }
    }
    Ok(Some(result.into_bits()))
}

/// Only a plain dotted import delays the remaining path on its package.
/// A projected alias needs the complete request on first use.
#[derive(Clone, Copy)]
pub(crate) enum ImportProjection {
    Package,
    Child,
    Members,
}

fn request(mut value: u64) -> (Declaration, Vec<u64>) {
    let mut attributes = Vec::new();
    loop {
        let fields = unsafe {
            *obj_from_bits(value)
                .as_ptr()
                .expect("retained declaration")
                .cast::<Declaration>()
        };
        match fields.kind {
            Binding::Import => return (fields, attributes),
            Binding::Projection => {
                attributes.push(fields.attribute);
                value = fields.source;
            }
        }
    }
}

fn resolve_import(py: &PyToken<'_>, declaration: u64) -> u64 {
    let (root, attributes) = request(declaration);
    let projection = match root.kind {
        Binding::Import if attributes.is_empty() && !has_fromlist(root.attribute) => {
            ImportProjection::Package
        }
        Binding::Import => ImportProjection::Members,
        Binding::Projection => unreachable!("request traverses projections"),
    };
    let Some(_recursion) = crate::state::recursion::RecursionGuard::enter_with_message(
        py,
        "maximum recursion depth exceeded while resolving a lazy import",
    ) else {
        return MoltObject::none().bits();
    };
    let narrowed = match (obj_from_bits(root.attribute).as_ptr(), attributes.last()) {
        (Some(tuple), Some(first))
            if unsafe {
                object_type_id(tuple) == crate::TYPE_ID_TUPLE
                    && crate::object::layout::tuple_storage_len(tuple) != 0
            } =>
        {
            let packed = crate::alloc_tuple(py, &[*first]);
            if packed.is_null() {
                return MoltObject::none().bits();
            }
            Some(ExceptionValue::adopt(
                py,
                MoltObject::from_ptr(packed).bits(),
            ))
        }
        _ => None,
    };
    let fromlist = narrowed
        .as_ref()
        .map_or(root.attribute, ExceptionValue::bits);

    let result =
        super::platform::force_import(py, root.builtins, root.source, fromlist, projection);
    let mut current = ExceptionValue::adopt(py, result);
    // A projection's __getattr__ may execute arbitrary code. Keep the initial
    // module alive until the last lookup, even after replacing current.
    let _module = (!attributes.is_empty()).then(|| ExceptionValue::pin(py, current.bits()));
    for name in attributes.into_iter().rev() {
        if crate::exception_pending(py) {
            break;
        }
        let next = crate::builtins::modules::molt_module_import_from_attached_body(
            py,
            current.bits(),
            name,
        );
        current = ExceptionValue::adopt(py, next);
        if is_declaration(current.bits()) {
            current = ExceptionValue::adopt(py, resolve(py, current.bits()));
        }
    }

    if crate::exception_pending(py) {
        return MoltObject::none().bits();
    }
    if is_declaration(current.bits()) {
        return resolve(py, current.bits());
    }
    if let Err(error) =
        super::module_table::lazy_import_policy(py).discard(py, &display_name(declaration, false))
    {
        return error;
    }
    current.into_bits()
}
fn spelling(py: &PyToken<'_>, text: &str) -> Result<u64, u64> {
    let ptr = crate::alloc_string(py, text.as_bytes());
    if ptr.is_null() {
        Err(MoltObject::none().bits())
    } else {
        Ok(MoltObject::from_ptr(ptr).bits())
    }
}

fn loaded_attribute(py: &PyToken<'_>, name: u64, attr: u64) -> Result<Option<u64>, u64> {
    use crate::builtins::{exceptions::ExceptionValue, module_table, platform};
    let Some(text) = crate::string_obj_to_owned(obj_from_bits(name)) else {
        return Ok(None);
    };
    let result = (|| {
        let dictionary = module_table::existing_module_dictionary(py);
        let Some(module) = module_table::module_lookup(py, &text)? else {
            return Ok(None);
        };
        let module = ExceptionValue::adopt(py, module);
        let Some(ptr) = obj_from_bits(module.bits())
            .as_ptr()
            .filter(|p| unsafe { object_type_id(*p) == crate::TYPE_ID_MODULE })
        else {
            return Ok(None);
        };
        if platform::public_module_is_initializing(
            py,
            module.bits(),
            module_table::ModuleImportPolicy::Python,
        )? {
            return Ok(None);
        }
        if dictionary != module_table::existing_module_dictionary(py) {
            return Ok(None);
        }
        let Some(current) = module_table::module_lookup(py, &text)? else {
            return Ok(None);
        };
        let current = ExceptionValue::adopt(py, current);
        if current.bits() != module.bits() {
            return Ok(None);
        }
        let value = crate::builtins::modules::raw_namespace_item(
            py,
            unsafe { crate::module_dict_bits(ptr) },
            attr,
        )
        .map_err(|()| MoltObject::none().bits())?;
        if let Some(bits) = value
            && is_declaration(bits)
        {
            crate::dec_ref_bits(py, bits);
            return Ok(None);
        }
        Ok(value)
    })();
    if result.is_err() && crate::exception_pending(py) {
        let error = ExceptionValue::adopt(py, crate::molt_exception_last_pending_attached_body(py));
        if crate::builtins::exceptions::exception_matches_kind(
            py,
            error.bits(),
            BuiltinExc::Exception,
        ) {
            crate::clear_exception(py);
            return Ok(None);
        }
    }
    result
}
/// A bare dotted import may postpone child loading only along the
/// canonical package chain. An alias or a non-package requires the whole
/// request. A missing prefix is checked again after loading the root.
pub(crate) fn package_prefix<'a>(
    py: &PyToken<'_>,
    builtins: u64,
    absolute: &'a str,
) -> Result<Option<&'a str>, u64> {
    let Some((root, _)) = absolute.split_once('.') else {
        return Ok(None);
    };
    if super::module_table::interpreter_builtins_dictionary(py) != Some(builtins) {
        return Ok(None);
    }
    let name = crate::NameId::DunderName.bits(py);
    let path = crate::NameId::DunderPath.bits(py);
    for (end, _) in absolute.match_indices('.') {
        let prefix = &absolute[..end];
        let key = ExceptionValue::adopt(py, spelling(py, prefix)?);
        let Some(cached) = loaded_attribute(py, key.bits(), name)? else {
            return Ok(Some(root));
        };
        let cached = ExceptionValue::adopt(py, cached);
        if crate::string_obj_to_owned(obj_from_bits(cached.bits())).as_deref() != Some(prefix) {
            return Ok(None);
        }
        let Some(value) = loaded_attribute(py, key.bits(), path)? else {
            return Ok(None);
        };
        crate::dec_ref_bits(py, value);
    }
    let key = ExceptionValue::adopt(py, spelling(py, absolute)?);
    if let Some(value) = loaded_attribute(py, key.bits(), name)? {
        crate::dec_ref_bits(py, value);
        return Ok(None);
    }
    Ok(Some(root))
}

/// The root import can run arbitrary code. Check the actual return value
/// without invoking a module's __getattr__ or resolving another binding.
pub(crate) fn is_package(py: &PyToken<'_>, value: u64) -> Result<bool, u64> {
    let Some(ptr) = obj_from_bits(value).as_ptr() else {
        return Ok(false);
    };
    if unsafe { object_type_id(ptr) } != crate::TYPE_ID_MODULE
        || crate::type_of_bits(py, value) != crate::builtin_classes(py).module
    {
        return Ok(false);
    }
    let path = super::modules::raw_namespace_item(
        py,
        unsafe { crate::module_dict_bits(ptr) },
        crate::NameId::DunderPath.bits(py),
    )
    .map_err(|()| MoltObject::none().bits())?;
    if let Some(bits) = path {
        crate::dec_ref_bits(py, bits);
    }
    Ok(path.is_some())
}

fn has_fromlist(value: u64) -> bool {
    if obj_from_bits(value).is_none() {
        return false;
    }
    obj_from_bits(value).as_ptr().is_none_or(|ptr| unsafe {
        object_type_id(ptr) != crate::TYPE_ID_TUPLE
            || crate::object::layout::tuple_storage_len(ptr) != 0
    })
}

pub(crate) fn display_name(value: u64, display: bool) -> String {
    let (root, attrs) = request(value);
    let mut name = crate::string_obj_to_owned(obj_from_bits(root.source)).expect("absolute name");
    if attrs.is_empty() && display {
        if has_fromlist(root.attribute) {
            name.push_str("...");
        }
    } else if matches!(root.kind, Binding::Import)
        && !has_fromlist(root.attribute)
        && let Some(dot) = name.find('.')
    {
        name.truncate(dot);
    }
    for attr in attrs.into_iter().rev() {
        name.push('.');
        name.push_str(&crate::string_obj_to_owned(obj_from_bits(attr)).expect("projection name"));
    }
    name
}

struct PendingChild<'a, 'py> {
    path: String,
    absolute: ExceptionValue<'a, 'py>,
    /// The declaration, when a lazy import names the child itself.
    source: Option<ExceptionValue<'a, 'py>>,
}

fn add_declaration_cause(py: &PyToken<'_>, declaration: u64) {
    use crate::builtins::exceptions::{
        ExceptionFieldSlot, ExceptionStorage, ExceptionValue, exception_replace_field_bits,
        with_saved_raised_exception,
    };
    let fields = unsafe {
        &*obj_from_bits(declaration)
            .as_ptr()
            .expect("lazy declaration")
            .cast::<Declaration>()
    };
    let Some(code) = obj_from_bits(fields.code)
        .as_ptr()
        .filter(|p| unsafe { object_type_id(*p) == crate::TYPE_ID_CODE })
    else {
        return;
    };
    let original = ExceptionValue::adopt(py, crate::molt_exception_last_pending_attached_body(py));
    let name = display_name(declaration, true);
    with_saved_raised_exception(py, || {
        let annotate = || -> Option<()> {
            let storage = ExceptionStorage::for_exception(py, original.bits())?;
            let has_chain = storage.suppress_context()
                || [ExceptionFieldSlot::Cause, ExceptionFieldSlot::Context]
                    .into_iter()
                    .any(|field| {
                        storage
                            .metadata(py, field)
                            .is_some_and(|value| !obj_from_bits(value.bits()).is_none())
                    });
            if has_chain {
                let filename = crate::string_obj_to_owned(obj_from_bits(unsafe {
                    crate::object::layout::code_filename_bits(code)
                }))?;
                let function = crate::string_obj_to_owned(obj_from_bits(unsafe {
                    crate::object::layout::code_name_bits(code)
                }))?;
                let note = ExceptionValue::adopt(
                    py,
                    spelling(
                        py,
                        &format!(
                            "lazy import of '{name}' declared in {function} at {filename}:{}",
                            fields.line
                        ),
                    )
                    .ok()?,
                );
                if let Some(notes) = storage.metadata(py, ExceptionFieldSlot::Notes)
                    && !obj_from_bits(notes.bits()).is_none()
                {
                    let found = crate::molt_contains_attached_body(py, notes.bits(), note.bits());
                    if crate::exception_pending(py) || obj_from_bits(found).as_bool() == Some(true)
                    {
                        return None;
                    }
                }
                crate::builtins::exceptions::molt_exception_add_note_attached_body(
                    py,
                    original.bits(),
                    note.bits(),
                );
            } else {
                let cause = crate::builtins::exceptions::alloc_exception(
                    py,
                    BuiltinExc::ImportError,
                    &format!("lazy import of '{name}' raised an exception during resolution"),
                );
                if cause.is_null() {
                    return None;
                }
                let cause = ExceptionValue::adopt(py, MoltObject::from_ptr(cause).bits());
                if let Some(payload) = crate::builtins::frames::declaration_traceback_payload(
                    py,
                    fields.code,
                    fields.location,
                ) {
                    let payload = ExceptionValue::adopt(py, payload);
                    unsafe {
                        crate::builtins::exceptions::exception_publish_field_slot(
                            py,
                            crate::ptr_from_bits(cause.bits()),
                            ExceptionFieldSlot::Traceback,
                            payload.bits(),
                        )
                    };
                }
                exception_replace_field_bits(
                    py,
                    original.bits(),
                    ExceptionFieldSlot::Cause,
                    cause.bits(),
                )
                .ok()?;
            }
            Some(())
        };
        annotate();
        if crate::exception_pending(py) {
            crate::clear_exception(py);
        }
        true
    });
}

// Each source owns one reference. From-import requests carry no hook and
// never replace a plain declaration. Neither kind is visible in vars(parent).
#[derive(Default)]
pub(crate) struct ImportPolicy {
    // Private exact dict of absolute child names to retained declarations or
    // None. The guest heap charges both paths and rows, independently of the
    // public sys.lazy_modules set. The last removal retires the table too.
    pending: Mutex<Option<u64>>,
    filter: std::sync::atomic::AtomicU64,
    modules: std::sync::atomic::AtomicU64,
}

impl ImportPolicy {
    pub(crate) fn get_filter(&self, py: &PyToken<'_>) -> u64 {
        let bits = self.filter.load(std::sync::atomic::Ordering::Acquire);
        if bits == 0 {
            return MoltObject::none().bits();
        }
        inc_ref_bits(py, bits);
        bits
    }

    pub(crate) fn set_filter(&self, py: &PyToken<'_>, value: u64) -> u64 {
        if !obj_from_bits(value).is_none()
            && !crate::builtins::callable::is_callable_impl(py, value)
        {
            return raise_exception(
                py,
                BuiltinExc::ValueError,
                "filter provided but is not callable",
            );
        }
        inc_ref_bits(py, value);
        let old = self.filter.swap(value, std::sync::atomic::Ordering::AcqRel);
        if old != 0 {
            crate::dec_ref_bits(py, old);
        }
        MoltObject::none().bits()
    }

    pub(crate) fn modules(&self, py: &PyToken<'_>) -> u64 {
        use std::sync::atomic::Ordering;
        let mut bits = self.modules.load(Ordering::Acquire);
        if bits == 0 {
            let ptr = crate::alloc_set_with_entries(py, &[]);
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            let created = MoltObject::from_ptr(ptr).bits();
            bits =
                match self
                    .modules
                    .compare_exchange(0, created, Ordering::AcqRel, Ordering::Acquire)
                {
                    Ok(_) => created,
                    Err(existing) => {
                        crate::dec_ref_bits(py, created);
                        existing
                    }
                };
        }
        inc_ref_bits(py, bits);
        bits
    }

    pub(super) fn retire(&self, py: &PyToken<'_>) {
        use std::sync::atomic::Ordering;
        let pending = self.pending.lock().unwrap().take();
        if let Some(dictionary) = pending {
            crate::dec_ref_bits(py, dictionary);
        }
        for slot in [&self.filter, &self.modules] {
            let value = slot.swap(0, Ordering::AcqRel);
            if value != 0 {
                crate::dec_ref_bits(py, value);
            }
        }
    }

    /// sys.lazy_modules is an observation, never a registry or a lock key.
    pub(crate) fn register(
        &self,
        py: &PyToken<'_>,
        root: u64,
        name: u64,
        fromlist: u64,
    ) -> Result<(), u64> {
        let text = crate::string_obj_to_owned(obj_from_bits(name)).expect("absolute name");
        let modules = ExceptionValue::adopt(py, self.modules(py));
        if crate::exception_pending(py) {
            return Err(MoltObject::none().bits());
        }
        let record = |request: &str| -> Result<(), u64> {
            let loaded = super::module_table::module_lookup(py, request)?
                .map(|bits| ExceptionValue::adopt(py, bits));
            if loaded
                .as_ref()
                .is_none_or(|m| obj_from_bits(m.bits()).is_none())
            {
                let key = ExceptionValue::adopt(py, spelling(py, request)?);
                crate::molt_set_add_attached_body(py, modules.bits(), key.bits());
                if crate::exception_pending(py) {
                    return Err(MoltObject::none().bits());
                }
            }
            Ok(())
        };
        record(&text)?;
        if has_fromlist(fromlist)
            && let Some(ptr) = obj_from_bits(fromlist).as_ptr()
            && unsafe { object_type_id(ptr) == crate::TYPE_ID_TUPLE }
        {
            let items = unsafe {
                crate::object::seq_access::with_immutable_tuple_slice(ptr, |items| items.to_vec())
            }
            .unwrap_or_default();
            for item in items {
                let attr =
                    crate::string_obj_to_owned(obj_from_bits(item)).expect("validated member");
                if let Some(existing) = loaded_attribute(py, name, item)? {
                    crate::dec_ref_bits(py, existing);
                    continue;
                }
                let child = format!("{text}.{attr}");
                record(&child)?;
                self.register_path(py, &child, None)?;
            }
        } else {
            self.register_path(py, &text, Some(root))?;
        }
        Ok(())
    }

    fn register_path(
        &self,
        py: &PyToken<'_>,
        mut path: &str,
        source: Option<u64>,
    ) -> Result<(), u64> {
        while let Some((parent, _)) = path.rsplit_once('.') {
            let cached =
                super::module_table::module_lookup(py, path)?.map(|v| ExceptionValue::adopt(py, v));
            let value = source.filter(|_| {
                cached
                    .as_ref()
                    .is_none_or(|v| obj_from_bits(v.bits()).is_none())
            });
            self.remember_child(
                py,
                path,
                value.unwrap_or(MoltObject::none().bits()),
                source.is_none(),
            )?;
            path = parent;
        }
        Ok(())
    }

    fn remember_child(
        &self,
        py: &PyToken<'_>,
        path: &str,
        value: u64,
        only_if_absent: bool,
    ) -> Result<(), u64> {
        use crate::object::ops::{dict_physical_string_row, dict_set_deferred};
        let failure = MoltObject::none().bits();
        let key = crate::object::builders::alloc_string_nointern(py, path.as_bytes());
        if key.is_null() {
            return Err(failure);
        }
        let key = ExceptionValue::adopt(py, MoltObject::from_ptr(key).bits());
        // Prepare the first table outside the lock. A concurrent first
        // insertion wins. Drop any unused candidate after releasing the lock.
        let candidate;
        let mut pending = self.pending.lock().unwrap();
        if pending.is_none() {
            drop(pending);
            let ptr = crate::alloc_dict_with_pairs(py, &[key.bits(), value]);
            if ptr.is_null() {
                return Err(failure);
            }
            candidate = ExceptionValue::adopt(py, MoltObject::from_ptr(ptr).bits());
            pending = self.pending.lock().unwrap();
            if pending.is_none() {
                *pending = Some(candidate.into_bits());
                return Ok(());
            }
        }
        let ptr = crate::ptr_from_bits(pending.expect("installed pending children"));
        if only_if_absent && unsafe { dict_physical_string_row(py, ptr, path.as_bytes()) }.is_some()
        {
            return Ok(());
        }
        let replaced = unsafe { dict_set_deferred(py, ptr, key.bits(), value) };
        drop(pending);
        drop(replaced.map_err(|()| failure)?);
        Ok(())
    }

    /// The importer can execute guest code. Pin its inputs and release the
    /// table before lookup, then retire only the declaration we observed.
    pub(super) fn child_on_miss(
        &self,
        py: &PyToken<'_>,
        dictionary: u64,
        key: u64,
    ) -> Result<Option<u64>, ()> {
        if self.pending.lock().unwrap().is_none() {
            return Ok(None);
        }
        let dictionary = ExceptionValue::pin(py, dictionary);
        let Some(PendingChild {
            path,
            absolute,
            source,
        }) = self.pending_child(py, dictionary.bits(), key)?
        else {
            return Ok(None);
        };
        // An absent child is a miss here. A module `__getattr__` or the
        // caller's default comes next, and only a read that finds neither
        // raises (`raise_absent_child`).
        let attempt = match &source {
            Some(root) => {
                super::platform::force_child(py, request(root.bits()).0.builtins, absolute.bits())
            }
            None => super::modules::from_import_child_attempt(absolute.bits()),
        };
        let loaded = match attempt {
            Ok(super::modules::ModuleImportOutcome::Imported(module)) => module,
            Ok(super::modules::ModuleImportOutcome::Missing { .. }) => return Ok(None),
            Err(_) => return Err(()),
        };
        let loaded = ExceptionValue::adopt(py, loaded);
        if super::platform::public_module_is_initializing(
            py,
            loaded.bits(),
            super::module_table::ModuleImportPolicy::Python,
        )
        .map_err(|_| ())?
        {
            return Ok(Some(loaded.into_bits()));
        }
        let stored = unsafe {
            crate::object::ops::dict_setdefault_in_place(
                py,
                crate::ptr_from_bits(dictionary.bits()),
                key,
                Some(loaded.bits()),
            )
        }
        .ok_or(())?;
        self.retire_child(
            py,
            &path,
            Some(
                source
                    .as_ref()
                    .map_or(MoltObject::none().bits(), ExceptionValue::bits),
            ),
        );
        Ok(Some(stored))
    }

    /// The registered row of a child that no import has bound yet.
    fn pending_child<'a, 'py>(
        &self,
        py: &'a PyToken<'py>,
        dictionary: u64,
        key: u64,
    ) -> Result<Option<PendingChild<'a, 'py>>, ()> {
        let Some(name) =
            super::modules::raw_namespace_item(py, dictionary, crate::NameId::DunderName.bits(py))?
        else {
            return Ok(None);
        };
        let name = ExceptionValue::adopt(py, name);
        let (Some(parent), Some(child)) = (
            crate::string_obj_to_owned(obj_from_bits(name.bits())),
            crate::string_obj_to_owned(obj_from_bits(key)),
        ) else {
            return Ok(None);
        };
        // A single attribute containing dots cannot stand for several
        // components of the registered path.
        if child.contains('.') {
            return Ok(None);
        }
        let path = format!("{parent}.{child}");
        let pending = self.pending.lock().unwrap();
        let Some(bits) = *pending else {
            return Ok(None);
        };
        let ptr = crate::ptr_from_bits(bits);
        let Some(index) =
            (unsafe { crate::object::ops::dict_physical_string_row(py, ptr, path.as_bytes()) })
        else {
            return Ok(None);
        };
        let row = unsafe { super::containers::dict_entries(ptr)[index] };
        Ok(Some(PendingChild {
            path,
            absolute: ExceptionValue::pin(py, row.key),
            source: (!obj_from_bits(row.value).is_none())
                .then(|| ExceptionValue::pin(py, row.value)),
        }))
    }

    /// A read found no attribute. When a lazy import registered this child,
    /// raise what the import raises. Return whether an exception is pending.
    pub(crate) fn raise_absent_child(&self, py: &PyToken<'_>, dictionary: u64, key: u64) -> bool {
        if self.pending.lock().unwrap().is_none() {
            return false;
        }
        let row = match self.pending_child(py, dictionary, key) {
            Ok(row) => row,
            Err(()) => return true,
        };
        let Some(PendingChild {
            absolute,
            source: Some(root),
            ..
        }) = row
        else {
            return false;
        };
        let result = super::platform::force_import(
            py,
            request(root.bits()).0.builtins,
            absolute.bits(),
            MoltObject::none().bits(),
            ImportProjection::Child,
        );
        crate::dec_ref_bits(py, result);
        let raised = crate::exception_pending(py);
        if raised {
            add_declaration_cause(py, root.bits());
        }
        raised
    }

    /// A read of `module.key` failed. When the import of a registered child
    /// raised, name the declaration as the cause. A module with a
    /// `__getattr__` gets the error as raised, and so does an optional read.
    pub(crate) fn explain_child_failure(&self, py: &PyToken<'_>, module: u64, key: u64) {
        if self.pending.lock().unwrap().is_none() {
            return;
        }
        let Some(module) = obj_from_bits(module)
            .as_ptr()
            .filter(|&ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_MODULE)
        else {
            return;
        };
        let dictionary = ExceptionValue::pin(py, unsafe { crate::module_dict_bits(module) });
        let mut declaration = None;
        let found = super::exceptions::with_saved_raised_exception(py, || {
            let hook = crate::NameId::DunderGetattr.bits(py);
            match super::modules::raw_namespace_item(py, dictionary.bits(), hook) {
                Ok(None) => {}
                Ok(Some(hook)) => {
                    crate::dec_ref_bits(py, hook);
                    return true;
                }
                Err(()) => return false,
            }
            match self.pending_child(py, dictionary.bits(), key) {
                Ok(row) => {
                    declaration = row.and_then(|row| row.source);
                    true
                }
                Err(()) => false,
            }
        });
        if found && let Some(root) = declaration {
            add_declaration_cause(py, root.bits());
        }
    }

    pub(super) fn assigned(&self, py: &PyToken<'_>, parent: u64, key: u64) {
        if self.modules.load(std::sync::atomic::Ordering::Acquire) == 0
            || self.pending.lock().unwrap().is_none()
        {
            return;
        }
        if let (Some(parent), Some(child)) = (
            crate::string_obj_to_owned(obj_from_bits(parent)),
            crate::string_obj_to_owned(obj_from_bits(key)),
        ) {
            if child.contains('.') {
                return;
            }
            self.retire_child(py, &format!("{parent}.{child}"), None);
        }
    }

    fn retire_child(&self, py: &PyToken<'_>, path: &str, expected: Option<u64>) {
        use crate::object::ops::{
            dict_physical_string_row, dict_remove_identity_with_hash_deferred,
        };
        let (removed, empty) = {
            let mut pending = self.pending.lock().unwrap();
            let Some(bits) = *pending else { return };
            let ptr = crate::ptr_from_bits(bits);
            let Some(index) = (unsafe { dict_physical_string_row(py, ptr, path.as_bytes()) })
            else {
                return;
            };
            let row = unsafe { super::containers::dict_entries(ptr)[index] };
            if expected.is_some_and(|value| value != row.value) {
                return;
            }
            let hash = row.hash.expect("live exact string").get();
            let removed =
                unsafe { dict_remove_identity_with_hash_deferred(py, ptr, row.key, hash) };
            let empty = if unsafe { super::containers::dict_len(ptr) } == 0 {
                pending.take()
            } else {
                None
            };
            (removed, empty)
        };
        drop(removed);
        if let Some(bits) = empty {
            crate::dec_ref_bits(py, bits);
        }
    }

    pub(crate) fn discard(&self, py: &PyToken<'_>, name: &str) -> Result<(), u64> {
        use crate::builtins::exceptions::ExceptionValue;
        let modules = self.modules.load(std::sync::atomic::Ordering::Acquire);
        if modules == 0 {
            return Ok(());
        }
        let key = ExceptionValue::adopt(py, spelling(py, name)?);
        crate::molt_set_discard_attached_body(py, modules, key.bits());
        if crate::exception_pending(py) {
            Err(MoltObject::none().bits())
        } else {
            Ok(())
        }
    }
}

#[test]
fn pending_children_release_the_guest_budget_and_preserve_a_newer_request() {
    use crate::resource::{
        LimitedTracker, ResourceLimits, charge_allocation, release_allocation, set_tracker,
    };
    let _transaction = crate::test_support::RuntimeTestTransaction::new();
    crate::with_gil_entry_nopanic!(py, {
        let policy = ImportPolicy::default();
        let none = MoltObject::none().bits();
        let path = "package.future";
        let name = ExceptionValue::adopt(py, spelling(py, path).unwrap());
        let first = ExceptionValue::adopt(py, root(py, none, name.bits(), none));
        let second = ExceptionValue::adopt(py, root(py, none, name.bits(), none));
        let _reset = crate::test_support::restore_unlimited_tracker_on_drop();
        set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
            max_memory: Some(0),
            ..ResourceLimits::default()
        })));
        assert!(
            policy
                .remember_child(py, path, first.bits(), false)
                .is_err()
        );
        crate::test_support::assert_and_clear_emergency_memory_error(py);

        const LIMIT: usize = 16384;
        set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
            max_memory: Some(LIMIT),
            ..ResourceLimits::default()
        })));
        policy
            .remember_child(py, path, first.bits(), false)
            .unwrap();
        policy
            .remember_child(py, path, second.bits(), false)
            .unwrap();
        policy.remember_child(py, path, none, true).unwrap();
        policy.retire_child(py, path, Some(first.bits()));
        assert!(charge_allocation(LIMIT).is_err());
        policy.retire_child(py, path, Some(second.bits()));
        charge_allocation(LIMIT).expect("last child returns the full budget");
        release_allocation(LIMIT);
        policy
            .remember_child(py, path, second.bits(), false)
            .unwrap();
        policy.retire(py);
        charge_allocation(LIMIT).expect("shutdown returns the full budget");
        release_allocation(LIMIT);
    });
}
