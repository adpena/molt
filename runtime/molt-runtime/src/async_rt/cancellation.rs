use crate::BuiltinExc;
use crate::PyToken;
use crate::TypeNameForm;
use crate::builtins::exceptions::record_exception_owned;
use crate::builtins::type_names::object_type_name;
use crate::runtime_flags::{self, RuntimeFlag};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use crate::object::heap_lifecycle::DetachedEdgeSink;
use crate::{
    ExceptionSentinel, HEADER_FLAG_BLOCK_ON, HEADER_FLAG_CANCEL_PENDING, HEADER_FLAG_SPAWN_RETAIN,
    MoltObject, PtrSlot, TYPE_ID_TUPLE, alloc_exception_from_class_bits, alloc_tuple, dec_ref_bits,
    exception_class_bits, header_from_obj_ptr, obj_from_bits, raise_exception, runtime_state,
    string_obj_to_owned, task_last_exception_drop,
};

use super::scheduler::{await_waiter_clear, wake_task_ptr};
use super::spawned_task_dec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskContextBinding {
    Inherited,
    OwnedEmpty,
    Owned(u64),
}
#[derive(Clone, Copy)]
pub(crate) struct TaskExecutionAttachment {
    pub(crate) token: u64,
    pub(crate) context: TaskContextBinding,
}

pub(crate) fn task_context_binding(py: &PyToken<'_>, task: *mut u8) -> TaskContextBinding {
    task_tokens(py)
        .lock()
        .unwrap()
        .get(&PtrSlot(task))
        .map_or(TaskContextBinding::Inherited, |entry| entry.context)
}
pub(crate) fn materialize_task_context(py: &PyToken<'_>, task: *mut u8, context: u64) {
    crate::inc_ref_bits(py, context);
    let mut table = task_tokens(py).lock().unwrap();
    let entry = table
        .get_mut(&PtrSlot(task))
        .expect("scheduled Context attachment");
    debug_assert_eq!(entry.context, TaskContextBinding::OwnedEmpty);
    entry.context = TaskContextBinding::Owned(context);
}
pub(crate) fn ensure_scheduled_context(py: &PyToken<'_>, task: *mut u8) -> bool {
    if task_context_binding(py, task) != TaskContextBinding::Inherited {
        return true;
    }
    let Some(context) = crate::builtins::contextvars::capture_scheduled_context(py) else {
        return false;
    };
    task_tokens(py)
        .lock()
        .unwrap()
        .get_mut(&PtrSlot(task))
        .expect("task token admitted before spawn")
        .context = context;
    true
}

pub(crate) struct CancelTokenEntry {
    pub(crate) parent: u64,
    pub(crate) cancelled: bool,
    pub(crate) refs: u64,
    // Immutable scheduling identity, explicitly bound by an asyncio Task spawn.
    // This does not inherit cancellation parentage and owns no guest reference.
    pub(crate) loop_handle: Option<u64>,
}

fn trace_cancel_msg() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_CANCEL_MSG)
}

fn trace_cancel_token() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_CANCEL_TOKEN)
}

pub(crate) fn default_cancel_tokens() -> HashMap<u64, CancelTokenEntry> {
    let mut map = HashMap::new();
    map.insert(
        1,
        CancelTokenEntry {
            parent: 0,
            cancelled: false,
            refs: 1,
            loop_handle: None,
        },
    );
    map
}

pub(crate) static NEXT_CANCEL_TOKEN_ID: AtomicU64 = AtomicU64::new(2);

thread_local! {
    pub(crate) static CURRENT_TOKEN: Cell<u64> = const { Cell::new(1) };
}

pub(crate) fn cancel_tokens(_py: &PyToken<'_>) -> &'static Mutex<HashMap<u64, CancelTokenEntry>> {
    &runtime_state(_py).cancel_tokens
}

pub(super) fn task_loop_handle(_py: &PyToken<'_>, task_ptr: *mut u8) -> Option<u64> {
    let token = task_tokens(_py)
        .lock()
        .unwrap()
        .get(&PtrSlot(task_ptr))
        .map(|entry| entry.token)?;
    cancel_tokens(_py).lock().unwrap().get(&token)?.loop_handle
}

pub(super) fn bind_task_loop(
    _py: &PyToken<'_>,
    task_ptr: *mut u8,
    loop_handle: u64,
) -> Result<(), &'static str> {
    let token = task_tokens(_py)
        .lock()
        .unwrap()
        .get(&PtrSlot(task_ptr))
        .map(|entry| entry.token)
        .ok_or("asyncio Task has no owned execution token")?;
    if token == 1 {
        return Err("asyncio Task requires an owned execution token");
    }
    let mut tokens = cancel_tokens(_py).lock().unwrap();
    let entry = tokens
        .get_mut(&token)
        .ok_or("asyncio Task execution token is retired")?;
    if entry.loop_handle.is_some_and(|owner| owner != loop_handle) {
        return Err("asyncio Task belongs to a different event loop");
    }
    entry.loop_handle = Some(loop_handle);
    Ok(())
}

pub(crate) fn task_tokens(
    _py: &PyToken<'_>,
) -> &'static Mutex<HashMap<PtrSlot, TaskExecutionAttachment>> {
    &runtime_state(_py).task_tokens
}

pub(crate) fn task_tokens_by_id(
    _py: &PyToken<'_>,
) -> &'static Mutex<HashMap<u64, HashSet<PtrSlot>>> {
    &runtime_state(_py).task_tokens_by_id
}

pub(crate) fn task_cancel_messages(_py: &PyToken<'_>) -> &'static Mutex<HashMap<PtrSlot, u64>> {
    &runtime_state(_py).task_cancel_messages
}

pub(crate) fn task_has_token(_py: &PyToken<'_>, task_ptr: *mut u8) -> bool {
    let map = task_tokens(_py).lock().unwrap();
    map.contains_key(&PtrSlot(task_ptr))
}

pub(crate) fn task_cancel_message_args(_py: &PyToken<'_>, task_ptr: *mut u8) -> Option<u64> {
    if task_ptr.is_null() {
        return None;
    }
    let map = task_cancel_messages(_py).lock().unwrap();
    map.get(&PtrSlot(task_ptr)).copied()
}

pub(crate) fn task_cancel_message_set(_py: &PyToken<'_>, task_ptr: *mut u8, msg_bits: u64) {
    crate::gil_assert();
    if task_ptr.is_null() {
        return;
    }
    let msg_obj = obj_from_bits(msg_bits);
    if trace_cancel_msg() {
        let msg_desc = string_obj_to_owned(msg_obj)
            .unwrap_or_else(|| object_type_name(_py, TypeNameForm::TpName, msg_obj.bits()));
        eprintln!(
            "molt cancel msg set task=0x{:x} msg={}",
            task_ptr as usize, msg_desc
        );
    }
    let args_ptr = if msg_obj.is_none() {
        alloc_tuple(_py, &[])
    } else {
        alloc_tuple(_py, &[msg_bits])
    };
    if args_ptr.is_null() {
        return;
    }
    let args_bits = MoltObject::from_ptr(args_ptr).bits();
    let mut map = task_cancel_messages(_py).lock().unwrap();
    if let Some(old_bits) = map.insert(PtrSlot(task_ptr), args_bits) {
        dec_ref_bits(_py, old_bits);
    }
}

pub(crate) fn task_cancel_message_clear(_py: &PyToken<'_>, task_ptr: *mut u8) {
    crate::gil_assert();
    if task_ptr.is_null() {
        return;
    }
    let mut map = task_cancel_messages(_py).lock().unwrap();
    if let Some(old_bits) = map.remove(&PtrSlot(task_ptr)) {
        dec_ref_bits(_py, old_bits);
    }
}

/// Publish every cancellation-owned task slot empty without running Python
/// destructors.  The caller releases `sink` only after the complete task
/// ownership transaction (inline payload, scheduler side tables, and worker
/// state) has been detached.
pub(crate) fn task_cancellation_detach(
    _py: &PyToken<'_>,
    task_ptr: *mut u8,
    sink: &mut DetachedEdgeSink,
) {
    crate::gil_assert();
    if task_ptr.is_null() {
        return;
    }
    if let Some(bits) = super::scheduler::take_task_sleep(_py, task_ptr) {
        sink.detach(bits);
    }
    let task_slot = PtrSlot(task_ptr);
    if let Some(bits) = task_cancel_messages(_py).lock().unwrap().remove(&task_slot) {
        sink.detach_if_heap(bits);
    }

    let token = task_tokens(_py).lock().unwrap().remove(&task_slot);
    if let Some(attachment) = token {
        let token = attachment.token;
        if let TaskContextBinding::Owned(context) = attachment.context {
            sink.detach_if_heap(context);
        }
        let mut index = task_tokens_by_id(_py).lock().unwrap();
        if let Some(tasks) = index.get_mut(&token) {
            tasks.remove(&task_slot);
            if tasks.is_empty() {
                index.remove(&token);
            }
        }
        drop(index);
        release_token(_py, token);
    }

    if let Some(bits) = take_task_spawn_root(task_ptr) {
        sink.detach(bits);
    }
}

pub(crate) fn token_id_from_bits(bits: u64) -> Option<u64> {
    let obj = obj_from_bits(bits);
    if obj.is_none() {
        return Some(0);
    }
    obj.as_int()
        .and_then(|val| if val >= 0 { Some(val as u64) } else { None })
}

pub(crate) fn current_token_id() -> u64 {
    CURRENT_TOKEN.with(|cell| cell.get())
}

pub(crate) fn set_current_token(_py: &PyToken<'_>, id: u64) -> u64 {
    retain_token(_py, id);
    let prev = CURRENT_TOKEN.with(|cell| {
        let prev = cell.get();
        cell.set(id);
        prev
    });
    if trace_cancel_token() {
        eprintln!("molt cancel token set_current prev={} new={}", prev, id);
    }
    release_token(_py, prev);
    prev
}

pub(crate) fn retain_token(_py: &PyToken<'_>, id: u64) {
    if id == 0 || id == 1 {
        return;
    }
    let mut map = cancel_tokens(_py).lock().unwrap();
    if let Some(entry) = map.get_mut(&id) {
        entry.refs = entry.refs.saturating_add(1);
    }
}

pub(crate) fn release_token(_py: &PyToken<'_>, id: u64) {
    if id == 0 || id == 1 {
        return;
    }
    let mut map = cancel_tokens(_py).lock().unwrap();
    if let Some(entry) = map.get_mut(&id) {
        entry.refs = entry.refs.saturating_sub(1);
        if entry.refs == 0 {
            map.remove(&id);
        }
    }
}

/// The task attachment is the one owner of execution metadata; cancellation
/// lookup never determines which Context is entered.
pub(crate) fn register_task_execution(
    py: &PyToken<'_>,
    task: *mut u8,
    token: u64,
    context: TaskContextBinding,
) {
    if let TaskContextBinding::Owned(bits) = context {
        crate::inc_ref_bits(py, bits);
    }
    retain_token(py, token);
    let slot = PtrSlot(task);
    let old = task_tokens(py)
        .lock()
        .unwrap()
        .insert(slot, TaskExecutionAttachment { token, context });
    {
        let mut index = task_tokens_by_id(py).lock().unwrap();
        if let Some(old) = old
            && let Some(tasks) = index.get_mut(&old.token)
        {
            tasks.remove(&slot);
            if tasks.is_empty() {
                index.remove(&old.token);
            }
        }
        if token != 0 {
            index.entry(token).or_default().insert(slot);
        }
    }
    if let Some(old) = old {
        release_token(py, old.token);
        if let TaskContextBinding::Owned(bits) = old.context {
            dec_ref_bits(py, bits);
        }
    }
}

pub(crate) fn ensure_task_token(_py: &PyToken<'_>, task_ptr: *mut u8, fallback: u64) -> u64 {
    let task_slot = PtrSlot(task_ptr);
    let mut map = task_tokens(_py).lock().unwrap();
    if let Some(token) = map.get(&task_slot).copied() {
        return token.token;
    }
    map.insert(
        task_slot,
        TaskExecutionAttachment {
            token: fallback,
            context: TaskContextBinding::Inherited,
        },
    );
    retain_token(_py, fallback);
    if fallback != 0 {
        let mut index = task_tokens_by_id(_py).lock().unwrap();
        index.entry(fallback).or_default().insert(task_slot);
    }
    fallback
}

pub(crate) fn clear_task_token(_py: &PyToken<'_>, task_ptr: *mut u8) {
    crate::gil_assert();
    // Loop identity belongs to the token. Retire its timer before the token.
    super::scheduler::cancel_task_sleep(_py, task_ptr);
    let task_slot = PtrSlot(task_ptr);
    let mut map = task_tokens(_py).lock().unwrap();
    let token = map.remove(&task_slot);
    drop(map);
    if let Some(attachment) = token {
        let token = attachment.token;
        let mut index = task_tokens_by_id(_py).lock().unwrap();
        if let Some(tasks) = index.get_mut(&token) {
            tasks.remove(&task_slot);
            if tasks.is_empty() {
                index.remove(&token);
            }
        }
        drop(index);
        release_token(_py, token);
        if let TaskContextBinding::Owned(bits) = attachment.context {
            dec_ref_bits(_py, bits);
        }
    }
    // Keep the external root until all callback-bearing side state is empty.
    // The caller additionally owns its active queue item or manual call operand.
    let spawn_root = take_task_spawn_root(task_ptr);
    task_last_exception_drop(_py, task_ptr);
    crate::builtins::exceptions::activation_exception_state_drop(_py, task_ptr);
    await_waiter_clear(_py, task_ptr);
    if let Some(bits) = spawn_root {
        dec_ref_bits(_py, bits);
    }
}

/// Transfer the scheduler's external execution reference without releasing it.
/// Queue/current-poll custody is independent and remains valid after transfer.
pub(crate) fn take_task_spawn_root(task_ptr: *mut u8) -> Option<u64> {
    if task_ptr.is_null() {
        return None;
    }
    let taken = unsafe { (*header_from_obj_ptr(task_ptr)).take_flags(HEADER_FLAG_SPAWN_RETAIN) };
    if taken == 0 {
        return None;
    }
    spawned_task_dec();
    Some(MoltObject::from_ptr(task_ptr).bits())
}

/// A closed event loop can no longer execute its bound tasks. Transfer only
/// its external spawn owners; task-owned Context/captures remain with the task
/// until the user's remaining references (if any) are released.
pub(super) fn take_loop_spawn_roots(py: &PyToken<'_>, loop_handle: u64) -> Vec<u64> {
    let tokens: HashSet<_> = cancel_tokens(py)
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(&id, token)| (token.loop_handle == Some(loop_handle)).then_some(id))
        .collect();
    task_tokens(py)
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, attachment)| tokens.contains(&attachment.token))
        .filter_map(|(slot, _)| take_task_spawn_root(slot.0))
        .collect()
}

pub(crate) fn task_cancel_pending(task_ptr: *mut u8) -> bool {
    if task_ptr.is_null() {
        return false;
    }
    unsafe {
        let header = header_from_obj_ptr(task_ptr);
        ((*header).load_synchronized_flags() & HEADER_FLAG_CANCEL_PENDING) != 0
    }
}

pub(crate) fn task_set_cancel_pending(task_ptr: *mut u8) {
    if task_ptr.is_null() {
        return;
    }
    unsafe {
        let header = header_from_obj_ptr(task_ptr);
        (*header).fetch_or_flags(HEADER_FLAG_CANCEL_PENDING);
    }
}

pub(crate) fn task_take_cancel_pending(task_ptr: *mut u8) -> bool {
    if task_ptr.is_null() {
        return false;
    }
    unsafe {
        let header = header_from_obj_ptr(task_ptr);
        (*header).take_flags(HEADER_FLAG_CANCEL_PENDING) != 0
    }
}

pub(crate) fn raise_cancelled_with_message<T: ExceptionSentinel>(
    _py: &PyToken<'_>,
    task_ptr: *mut u8,
) -> T {
    if let Some(args_bits) = task_cancel_message_args(_py, task_ptr) {
        if trace_cancel_msg() {
            let msg_desc = obj_from_bits(args_bits)
                .as_ptr()
                .filter(|ptr| unsafe { crate::object_type_id(*ptr) == TYPE_ID_TUPLE })
                .and_then(|ptr| unsafe { crate::object::seq_access::item(ptr, 0) })
                .map(obj_from_bits)
                .map(|obj| {
                    string_obj_to_owned(obj)
                        .unwrap_or_else(|| object_type_name(_py, TypeNameForm::TpName, obj.bits()))
                })
                .unwrap_or_else(|| "<none>".to_string());
            eprintln!(
                "molt cancel raise task=0x{:x} msg={}",
                task_ptr as usize, msg_desc
            );
        }
        let class_bits = exception_class_bits(_py, BuiltinExc::CancelledError);
        let ptr = alloc_exception_from_class_bits(_py, class_bits, args_bits);
        if !ptr.is_null() {
            record_exception_owned(_py, ptr);
            return T::exception_sentinel();
        }
    }
    raise_exception::<T>(_py, BuiltinExc::CancelledError, "")
}

pub(crate) fn wake_tasks_for_cancelled_tokens(_py: &PyToken<'_>) {
    let mut wake_list: Vec<PtrSlot> = Vec::new();
    {
        let map = task_tokens_by_id(_py).lock().unwrap();
        for (token_id, tasks) in map.iter() {
            if token_is_cancelled(_py, *token_id) {
                wake_list.extend(tasks.iter().copied());
            }
        }
    }
    if wake_list.is_empty() {
        return;
    }
    for task_ptr in wake_list {
        let should_wake = unsafe {
            let header = header_from_obj_ptr(task_ptr.0);
            ((*header).load_synchronized_flags() & HEADER_FLAG_SPAWN_RETAIN) != 0
                || ((*header).load_synchronized_flags() & HEADER_FLAG_BLOCK_ON) != 0
        };
        if should_wake {
            wake_task_ptr(_py, task_ptr.0);
        }
    }
}

pub(crate) fn token_is_cancelled(_py: &PyToken<'_>, id: u64) -> bool {
    if id == 0 {
        return false;
    }
    let map = cancel_tokens(_py).lock().unwrap();
    let mut current = id;
    let mut depth = 0;
    while current != 0 && depth < 64 {
        let Some(entry) = map.get(&current) else {
            return false;
        };
        if entry.cancelled {
            return true;
        }
        current = entry.parent;
        depth += 1;
    }
    false
}

// --- Cancel token FFI ---

/// # Safety
/// `parent_bits` must be either `None` or an integer token id.
pub(crate) unsafe fn molt_cancel_token_new_attached_body(
    _py: &crate::PyToken<'_>,
    parent_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        cancel_tokens(_py);
        let parent_id = {
            let parent_obj = obj_from_bits(parent_bits);
            if parent_obj.is_none() {
                current_token_id()
            } else if let Some(val) = parent_obj.as_int() {
                if val == -1 {
                    0
                } else if val >= 0 {
                    val as u64
                } else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::ValueError,
                        "cancel token parent must be >= 0 or -1",
                    );
                }
            } else {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token parent must be int or None",
                );
            }
        };
        let id = NEXT_CANCEL_TOKEN_ID.fetch_add(1, AtomicOrdering::Relaxed);
        if trace_cancel_token() {
            eprintln!("molt cancel token new id={} parent={}", id, parent_id);
        }
        let mut map = cancel_tokens(_py).lock().unwrap();
        map.insert(
            id,
            CancelTokenEntry {
                parent: parent_id,
                cancelled: false,
                refs: 1,
                loop_handle: None,
            },
        );
        MoltObject::from_int(id as i64).bits()
    })
}

/// # Safety
/// `token_bits` must be an integer token id.
pub(crate) unsafe fn molt_cancel_token_clone_attached_body(
    _py: &crate::PyToken<'_>,
    token_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match token_id_from_bits(token_bits) {
            Some(id) => id,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token id must be int",
                );
            }
        };
        retain_token(_py, id);
        MoltObject::none().bits()
    })
}

/// # Safety
/// `token_bits` must be an integer token id.
pub(crate) unsafe fn molt_cancel_token_drop_attached_body(
    _py: &crate::PyToken<'_>,
    token_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match token_id_from_bits(token_bits) {
            Some(id) => id,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token id must be int",
                );
            }
        };
        release_token(_py, id);
        MoltObject::none().bits()
    })
}

/// # Safety
/// `token_bits` must be an integer token id.
pub(crate) unsafe fn molt_cancel_token_cancel_attached_body(
    _py: &crate::PyToken<'_>,
    token_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match token_id_from_bits(token_bits) {
            Some(id) => id,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token id must be int",
                );
            }
        };
        let mut map = cancel_tokens(_py).lock().unwrap();
        if let Some(entry) = map.get_mut(&id) {
            entry.cancelled = true;
        }
        drop(map);
        wake_tasks_for_cancelled_tokens(_py);
        MoltObject::none().bits()
    })
}

/// # Safety
/// `token_bits` must be an integer token id.
pub(crate) unsafe fn molt_cancel_token_is_cancelled_attached_body(
    _py: &crate::PyToken<'_>,
    token_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match token_id_from_bits(token_bits) {
            Some(id) => id,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token id must be int",
                );
            }
        };
        MoltObject::from_bool(token_is_cancelled(_py, id)).bits()
    })
}

/// # Safety
/// `token_bits` must be an integer token id or `None`.
pub(crate) unsafe fn molt_cancel_token_set_current_attached_body(
    _py: &crate::PyToken<'_>,
    token_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let id = match token_id_from_bits(token_bits) {
            Some(0) => 1,
            Some(id) => id,
            None => {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::TypeError,
                    "cancel token id must be int",
                );
            }
        };
        let prev = set_current_token(_py, id);
        MoltObject::from_int(prev as i64).bits()
    })
}

/// # Safety
/// Requires the cancel token tables to be initialized by the runtime.
pub(crate) unsafe fn molt_cancel_token_get_current_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        cancel_tokens(_py);
        MoltObject::from_int(current_token_id() as i64).bits()
    })
}

include!("../attached_exports_generated/async_rt/cancellation.rs");
