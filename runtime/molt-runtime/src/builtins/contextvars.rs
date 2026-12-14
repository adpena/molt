//! One Context/ContextVar/Token authority for Python, scheduling and the C API.
//! Root reads are retained while holding the actual runtime GIL, before any
//! callback can replace the root. Root replacement publishes before releasing.
//! This follows CPython 3.14.8 context_get_vars/context_set_vars and the checked
//! token allocation in 3.13.16; it does not change recorded reference versions.
use crate::BuiltinExc;
mod native;
#[cfg(test)]
mod tests;
pub(crate) mod trie;
use crate::object::builders::PtrDropGuard;
use crate::object::type_ids::TYPE_ID_OBJECT;
use crate::object::{ObjectShapeId, object_shape_id, object_type_id};
use crate::{
    MoltObject, PyToken, dec_ref_bits, exception_pending, inc_ref_bits, obj_from_bits,
    raise_exception,
};
use molt_codegen_abi::ContextProperty;
pub use native::*;
use std::cell::Cell;

molt_codegen_abi::define_context_payloads!(trie::Cursor);

thread_local! {
    // A zero current pointer means no Context has been materialized. Contexts
    // entered on this thread own the previous edge; TLS owns only the head.
    static CURRENT:Cell<u64> = const { Cell::new(0) };
    static DORMANT_TASK:Cell<usize> = const { Cell::new(0) };
    // An empty independently scheduled task needs isolation without allocation.
    // This owned predecessor moves into Context.previous on first use.
    static DORMANT_PREVIOUS:Cell<u64> = const { Cell::new(0) };
}
fn none() -> u64 {
    MoltObject::none().bits()
}
fn owned(py: &PyToken<'_>, bits: u64) -> u64 {
    if bits != 0 {
        inc_ref_bits(py, bits);
    }
    bits
}
fn release(py: &PyToken<'_>, bits: u64) {
    if bits != 0 {
        dec_ref_bits(py, bits);
    }
}
fn checked(py: &PyToken<'_>, bits: u64, shape: ObjectShapeId, label: &str) -> Option<*mut u8> {
    let p = obj_from_bits(bits).as_ptr();
    if let Some(p) = p
        && unsafe { object_type_id(p) == TYPE_ID_OBJECT && object_shape_id(p) == shape }
    {
        return Some(p);
    }
    raise_exception::<()>(
        py,
        BuiltinExc::TypeError,
        &format!("an instance of {label} was expected"),
    );
    None
}
pub(crate) fn is_context(bits: u64) -> bool {
    obj_from_bits(bits).as_ptr().is_some_and(|p| unsafe {
        object_type_id(p) == TYPE_ID_OBJECT && object_shape_id(p) == ObjectShapeId::Context
    })
}
fn context_ptr(bits: u64) -> *mut Context {
    obj_from_bits(bits).as_ptr().expect("Context").cast()
}
fn variable_ptr(bits: u64) -> *const Variable {
    obj_from_bits(bits).as_ptr().expect("ContextVar").cast()
}
fn var_hash(bits: u64) -> u32 {
    let hash = unsafe { (*variable_ptr(bits)).hash } as u64;
    (hash ^ (hash >> u32::BITS)) as u32
}
fn alloc_unpublished<T>(py: &PyToken<'_>, class: u64) -> Option<*mut u8> {
    if class == 0 || exception_pending(py) {
        return None;
    }
    let class_ptr = obj_from_bits(class).as_ptr()?;
    // Native class construction has sealed the full extent, including shared
    // backing after the typed prefix. Keep publication with the typed caller.
    let size = unsafe { crate::object::layout::class_cached_layout_size(class_ptr) }?;
    debug_assert!(
        size >= std::mem::size_of::<T>()
            + unsafe { crate::object::class_reserved_layout_tail(py, class_ptr) }
    );
    obj_from_bits(crate::object::builders::alloc_class_instance(
        py, size, class,
    ))
    .as_ptr()
}
fn alloc<T>(py: &PyToken<'_>, class: u64, value: T) -> Option<u64> {
    let p = alloc_unpublished::<T>(py, class)?;
    unsafe {
        p.cast::<T>().write(value);
        crate::object::gc::gc_publish_initialized(py, p);
    }
    Some(MoltObject::from_ptr(p).bits())
}
pub(crate) fn new_context(py: &PyToken<'_>) -> Option<u64> {
    alloc(
        py,
        context_class(py),
        Context {
            root: 0,
            previous: 0,
            len: 0,
            entered: ContextEntryState::Idle,
        },
    )
}
pub(crate) fn current(py: &PyToken<'_>) -> Option<u64> {
    let existing = CURRENT.with(Cell::get);
    if existing != 0 {
        return Some(existing);
    }
    let bits = new_context(py)?;
    let task = DORMANT_TASK.with(Cell::get);
    if task != 0 {
        // Install the attachment before exposing the Context as entered. The
        // attachment and TLS are separate physical owners of the same object.
        crate::async_rt::cancellation::materialize_task_context(py, task as *mut u8, bits);
        unsafe {
            let ctx = context_ptr(bits);
            (*ctx).entered = ContextEntryState::Entered;
            (*ctx).previous = DORMANT_PREVIOUS.with(|v| v.replace(0));
        }
    }
    CURRENT.with(|v| v.set(bits));
    Some(bits)
}
pub(crate) fn copy_context(py: &PyToken<'_>, source: u64) -> Option<u64> {
    checked(py, source, ObjectShapeId::Context, "Context")?;
    let (root, len) = unsafe {
        let c = context_ptr(source);
        (owned(py, (*c).root), (*c).len)
    };
    let mut pin = (root != 0).then(|| PtrDropGuard::new(py, obj_from_bits(root).as_ptr().unwrap()));
    let out = alloc(
        py,
        context_class(py),
        Context {
            root,
            previous: 0,
            len,
            entered: ContextEntryState::Idle,
        },
    )?;
    if let Some(pin) = &mut pin {
        pin.release();
    }
    Some(out)
}
pub(crate) fn copy_current(py: &PyToken<'_>) -> Option<u64> {
    let c = current(py)?;
    copy_context(py, c)
}
pub(crate) fn enter(py: &PyToken<'_>, bits: u64) -> bool {
    if checked(py, bits, ObjectShapeId::Context, "Context").is_none() {
        return false;
    }
    unsafe {
        let ctx = context_ptr(bits);
        if (*ctx).entered == ContextEntryState::Entered {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                "cannot enter context: Context is already entered",
            );
            return false;
        }
        inc_ref_bits(py, bits);
        (*ctx).previous = CURRENT.with(|v| v.replace(bits));
        (*ctx).entered = ContextEntryState::Entered;
    }
    true
}
pub(crate) fn exit(py: &PyToken<'_>, bits: u64) -> bool {
    if checked(py, bits, ObjectShapeId::Context, "Context").is_none() {
        return false;
    }
    unsafe {
        let ctx = context_ptr(bits);
        if (*ctx).entered == ContextEntryState::Idle {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                "cannot exit context: Context is not entered",
            );
            return false;
        }
        if CURRENT.with(Cell::get) != bits {
            raise_exception::<()>(
                py,
                BuiltinExc::RuntimeError,
                "cannot exit context: Context is not current",
            );
            return false;
        }
        let previous = (&raw mut (*ctx).previous).replace(0);
        (*ctx).entered = ContextEntryState::Idle;
        CURRENT.with(|v| v.set(previous));
    }
    dec_ref_bits(py, bits);
    true
}
pub(crate) struct EnteredContext<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
}
impl<'a, 'py> EnteredContext<'a, 'py> {
    pub(crate) fn enter(py: &'a PyToken<'py>, bits: u64) -> Option<Self> {
        enter(py, bits).then_some(Self { py, bits })
    }
}
impl Drop for EnteredContext<'_, '_> {
    fn drop(&mut self) {
        exit(self.py, self.bits);
    }
}

pub(crate) fn new_variable(py: &PyToken<'_>, name: u64, default: Option<u64>) -> Option<u64> {
    if unsafe { crate::object::ops_format::with_string_bytes(obj_from_bits(name), |_| ()) }
        .is_none()
    {
        raise_exception::<()>(
            py,
            BuiltinExc::TypeError,
            "context variable name must be a str",
        );
        return None;
    }
    let class = variable_class(py);
    if class == 0 {
        return None;
    }
    // Allocate before computing the identity hash, but keep the unpublished
    // native shape valid and locally pinned across a str-subclass hash call.
    let p = alloc_unpublished::<Variable>(py, class)?;
    let bits = MoltObject::from_ptr(p).bits();
    let mut pin = PtrDropGuard::preserving(py, p);
    let hash = crate::object::ops_hash::hash_bits_signed(py, name);
    if hash == -1 {
        return None;
    }
    let pointer_hash = crate::object::ops_hash::hash_pointer(p as u64);
    let hash = hash ^ pointer_hash;
    let hash = if hash == -1 { -2 } else { hash };
    unsafe {
        p.cast::<Variable>().write(Variable {
            name: owned(py, name),
            default: default.map_or(0, |b| owned(py, b)),
            hash,
            has_default: if default.is_some() {
                ContextDefaultState::Present
            } else {
                ContextDefaultState::Missing
            },
        });
        crate::object::gc::gc_publish_initialized(py, p);
    }
    pin.release();
    Some(bits)
}
pub(crate) fn get_variable(
    py: &PyToken<'_>,
    var: u64,
    default: Option<u64>,
) -> Option<Option<u64>> {
    checked(py, var, ObjectShapeId::ContextVar, "ContextVar")?;
    let current = CURRENT.with(Cell::get);
    let found = if current == 0 {
        None
    } else {
        trie::lookup(unsafe { (*context_ptr(current)).root }, var, var_hash(var))
    };
    let value = found
        .or(default)
        .or_else(|| unsafe { (*variable_ptr(var)).default_bits() });
    Some(value.map(|bits| owned(py, bits)))
}
pub(crate) fn set_variable(py: &PyToken<'_>, var: u64, value: u64) -> Option<u64> {
    checked(py, var, ObjectShapeId::ContextVar, "ContextVar")?;
    let ctx = current(py)?;
    let old = trie::lookup(unsafe { (*context_ptr(ctx)).root }, var, var_hash(var));
    owned(py, ctx);
    let _context_pin = PtrDropGuard::new(py, obj_from_bits(ctx).as_ptr().unwrap());
    let _old_pin = old.and_then(|bits| {
        owned(py, bits);
        obj_from_bits(bits)
            .as_ptr()
            .map(|__ptr| PtrDropGuard::new(py, __ptr))
    });
    // Token construction MUST succeed before association. It holds the actual
    // Context identity and the old value independently of later reset/GC.
    let token_ptr = alloc_unpublished::<Token>(py, token_class(py))?;
    let token = MoltObject::from_ptr(token_ptr).bits();
    let mut pin = PtrDropGuard::new(py, token_ptr);
    unsafe {
        token_ptr.cast::<Token>().write(Token {
            context: owned(py, ctx),
            variable: owned(py, var),
            old: old.map_or(0, |bits| owned(py, bits)),
            flags: ContextTokenFlags::new(old.is_some()),
        });
        crate::object::gc::gc_publish_initialized(py, token_ptr);
    }
    let root = trie::assoc(
        py,
        unsafe { (*context_ptr(ctx)).root },
        var,
        value,
        var_hash(var),
    )?;
    let prior = unsafe {
        let c = context_ptr(ctx);
        if old.is_none() {
            (*c).len += 1;
        }
        (&raw mut (*c).root).replace(root)
    };
    release(py, prior);
    pin.release();
    Some(token)
}
pub(crate) fn reset_variable(py: &PyToken<'_>, var: u64, token: u64) -> bool {
    if checked(py, var, ObjectShapeId::ContextVar, "ContextVar").is_none() {
        return false;
    }
    let Some(p) = checked(py, token, ObjectShapeId::ContextToken, "Token") else {
        return false;
    };
    let (ctx, tvar, old, flags) = unsafe {
        let t = &*p.cast::<Token>();
        (t.context, t.variable, t.old_bits(), t.flags)
    };
    if flags.used() {
        raise_exception::<()>(
            py,
            BuiltinExc::RuntimeError,
            "Token has already been used once",
        );
        return false;
    }
    if tvar != var {
        raise_exception::<()>(
            py,
            BuiltinExc::ValueError,
            "Token was created by a different ContextVar",
        );
        return false;
    }
    let Some(current) = current(py) else {
        return false;
    };
    if current != ctx {
        raise_exception::<()>(
            py,
            BuiltinExc::ValueError,
            "Token was created in a different Context",
        );
        return false;
    }
    unsafe {
        (*p.cast::<Token>()).flags.mark_used();
    }
    let prior = unsafe { (*context_ptr(ctx)).root };
    let had = trie::lookup(prior, var, var_hash(var)).is_some();
    let root = if let Some(old) = old {
        trie::assoc(py, prior, var, old, var_hash(var))
    } else {
        if !had {
            raise_exception::<()>(py, BuiltinExc::LookupError, "ContextVar has no value");
            return false;
        }
        trie::without(py, prior, var, var_hash(var))
    };
    let Some(root) = root else {
        return false;
    };
    unsafe {
        let c = context_ptr(ctx);
        (*c).root = root;
        if old.is_some() && !had {
            (*c).len += 1;
        } else if old.is_none() && had {
            (*c).len -= 1;
        }
    }
    release(py, prior);
    true
}

/// Only independently scheduled execution roots have a Context binding. Manual
/// send/throw and nested future polling inherit the running TLS head unchanged.
pub(crate) struct ExecutionContextLease<'a, 'py> {
    py: &'a PyToken<'py>,
    binding: crate::async_rt::cancellation::TaskContextBinding,
    saved_task: usize,
    saved_previous: u64,
}
impl<'a, 'py> ExecutionContextLease<'a, 'py> {
    pub(crate) fn enter(py: &'a PyToken<'py>, task: *mut u8) -> Option<Self> {
        use crate::async_rt::cancellation::TaskContextBinding as B;
        let binding = crate::async_rt::cancellation::task_context_binding(py, task);
        if let B::Owned(ctx) = binding
            && !enter(py, ctx)
        {
            return None;
        }
        let saved_task = if matches!(binding, B::Inherited) {
            0
        } else {
            DORMANT_TASK.with(|v| {
                v.replace(if matches!(binding, B::OwnedEmpty) {
                    task as usize
                } else {
                    0
                })
            })
        };
        let saved_previous = if matches!(binding, B::Inherited) {
            0
        } else {
            DORMANT_PREVIOUS.with(|v| {
                v.replace(if matches!(binding, B::OwnedEmpty) {
                    CURRENT.with(|c| c.replace(0))
                } else {
                    0
                })
            })
        };
        Some(Self {
            py,
            binding,
            saved_task,
            saved_previous,
        })
    }
}
impl Drop for ExecutionContextLease<'_, '_> {
    fn drop(&mut self) {
        use crate::async_rt::cancellation::TaskContextBinding as B;
        if matches!(self.binding, B::Inherited) {
            return;
        }
        match self.binding {
            B::Owned(ctx) => {
                exit(self.py, ctx);
            }
            B::OwnedEmpty => {
                let ctx = CURRENT.with(Cell::get);
                if ctx == 0 {
                    CURRENT.with(|v| v.set(DORMANT_PREVIOUS.with(|p| p.replace(0))));
                } else {
                    exit(self.py, ctx);
                }
            }
            B::Inherited => {}
        }
        DORMANT_TASK.with(|v| v.set(self.saved_task));
        DORMANT_PREVIOUS.with(|v| v.set(self.saved_previous));
    }
}
pub(crate) fn capture_scheduled_context(
    py: &PyToken<'_>,
) -> Option<crate::async_rt::cancellation::TaskContextBinding> {
    use crate::async_rt::cancellation::TaskContextBinding as B;
    let ctx = CURRENT.with(Cell::get);
    if ctx == 0 {
        Some(B::OwnedEmpty)
    } else {
        copy_context(py, ctx).map(B::Owned)
    }
}
pub(crate) fn clear_thread_context(py: &PyToken<'_>) -> bool {
    let current = CURRENT.with(|v| v.replace(0));
    let previous = DORMANT_PREVIOUS.with(|v| v.replace(0));
    DORMANT_TASK.with(|v| v.set(0));
    // Teardown is a thread boundary, never ordinary C-call detach. Sever all
    // entered predecessors before any decref can call back into fresh TLS.
    let mut cursor = current;
    while cursor != 0 {
        let prior = unsafe {
            let c = context_ptr(cursor);
            (*c).entered = ContextEntryState::Idle;
            (&raw mut (*c).previous).replace(0)
        };
        release(py, cursor);
        cursor = prior;
    }
    release(py, previous);
    current != 0 || previous != 0
}
pub(crate) unsafe fn contextvars_visit_owned_edges(
    shape: ObjectShapeId,
    p: *mut u8,
    mut visit: impl FnMut(u64),
) {
    unsafe {
        match shape {
            ObjectShapeId::Context => {
                let c = &*p.cast::<Context>();
                visit(c.root);
                visit(c.previous);
            }
            ObjectShapeId::ContextVar => {
                let v = &*p.cast::<Variable>();
                visit(v.name);
                if let Some(default) = v.default_bits() {
                    visit(default);
                }
            }
            ObjectShapeId::ContextToken => {
                let t = &*p.cast::<Token>();
                visit(t.context);
                visit(t.variable);
                if let Some(old) = t.old_bits() {
                    visit(old);
                }
            }
            ObjectShapeId::ContextIterator => visit((*p.cast::<ContextIterator>()).root),
            _ => unreachable!("wrong Context shape"),
        }
    }
}
pub(crate) unsafe fn contextvars_clear_cycle_edges(
    shape: ObjectShapeId,
    p: *mut u8,
    sink: &mut crate::object::heap_lifecycle::DetachedEdgeSink,
) {
    unsafe {
        contextvars_visit_owned_edges(shape, p, |bits| sink.detach_if_heap(bits));
        match shape {
            ObjectShapeId::Context => p.cast::<Context>().write(Context {
                root: 0,
                previous: 0,
                len: 0,
                entered: ContextEntryState::Idle,
            }),
            ObjectShapeId::ContextVar => p.cast::<Variable>().write(Variable {
                name: 0,
                default: 0,
                hash: 0,
                has_default: ContextDefaultState::Missing,
            }),
            ObjectShapeId::ContextToken => p.cast::<Token>().write(Token {
                context: 0,
                variable: 0,
                old: 0,
                flags: ContextTokenFlags::CLEARED,
            }),
            ObjectShapeId::ContextIterator => p.cast::<ContextIterator>().write(ContextIterator {
                root: 0,
                mode: ContextIteratorKind::Keys,
                cursor: trie::Cursor::new(0),
            }),
            _ => unreachable!("wrong Context shape"),
        }
    }
}
