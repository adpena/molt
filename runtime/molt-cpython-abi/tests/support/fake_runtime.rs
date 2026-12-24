//! Shared ownership-bearing dictionary/string runtime for ABI fixture binaries.
//! The real runtime remains the semantic oracle; this model supplies the hook
//! capabilities and terminal foreign-owner release needed by native C fixtures.

use molt_cpython_abi::abi_types::{self, MoltTypeTag, PyTypeObject};
use molt_cpython_abi::bridge::GLOBAL_BRIDGE;
use molt_cpython_abi::hooks::{
    BorrowedHandleResult, DictHashSource, OwnedHandleResult, RuntimeHooks,
};
use molt_lang_obj_model::MoltObject;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

mod sequences;

enum Value {
    Integer(i128),
    PatternInteger { byte: u8, length: usize },
    Float(f64),
    Complex(f64, f64),
    Opaque { supports_subscript: bool },
    ManagedType,
    CFunction { method: bool },
    Method { function: u64, receiver: u64 },
    String(Vec<u8>),
    Bytes(Vec<u8>),
    // The C view borrows an opaque key-table identity across hash map
    // growth, vector relocation and clears.
    Dict(Vec<Option<(u64, u64)>>, Box<u8>),
    List(Vec<u64>),
    Tuple(Vec<Option<u64>>),
    Iterator { source: u64, index: usize },
    Module(u64),
    Foreign(usize),
}
struct Entry {
    refs: usize,
    value: Value,
    on_retire: Option<fn(u64)>,
}
static NEXT: AtomicU64 = AtomicU64::new(0x6400_0000);
static VALUES: LazyLock<Mutex<HashMap<u64, Entry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn allocate(value: Value) -> u64 {
    let address = NEXT.fetch_add(0x10, Ordering::Relaxed) as usize;
    let bits = MoltObject::from_ptr(std::ptr::with_exposed_provenance_mut(address)).bits();
    VALUES.lock().unwrap().insert(
        bits,
        Entry {
            refs: 1,
            value,
            on_retire: None,
        },
    );
    bits
}
/// Numeric fixtures use this same real reference-count owner, not token-only
/// heap addresses or a second scalar identity table.
pub fn live_numeric_count() -> usize {
    VALUES
        .lock()
        .unwrap()
        .values()
        .filter(|entry| {
            matches!(
                entry.value,
                Value::Integer(_)
                    | Value::PatternInteger { .. }
                    | Value::Float(_)
                    | Value::Complex(_, _)
            )
        })
        .count()
}
pub fn heap_integer(value: i128) -> u64 {
    allocate(Value::Integer(value))
}
/// Boundary-control payload: a positive repeated-byte integer, not a BigInt
/// implementation. Its actual lifetime uses the same fixture Entry owner.
pub fn pattern_integer(byte: u8, length: usize) -> u64 {
    assert!(byte != 0 && length > 0);
    allocate(Value::PatternInteger { byte, length })
}
fn integer_pattern(bits: u64) -> Option<(u8, usize)> {
    match VALUES.lock().unwrap().get(&bits).map(|entry| &entry.value) {
        Some(Value::PatternInteger { byte, length }) => Some((*byte, *length)),
        _ => None,
    }
}
pub fn heap_float(value: f64) -> u64 {
    allocate(Value::Float(value))
}
pub fn heap_complex(real: f64, imag: f64) -> u64 {
    allocate(Value::Complex(real, imag))
}
pub fn integer_value(bits: u64) -> Option<i128> {
    let value = MoltObject::from_bits(bits);
    if let Some(integer) = value.as_int() {
        return Some(i128::from(integer));
    }
    if let Some(boolean) = value.as_bool() {
        return Some(i128::from(boolean));
    }
    match VALUES.lock().unwrap().get(&bits).map(|entry| &entry.value) {
        Some(Value::Integer(value)) => Some(*value),
        _ => None,
    }
}
pub fn float_value(bits: u64) -> Option<f64> {
    if let Some(value) = MoltObject::from_bits(bits).as_float() {
        return Some(value);
    }
    match VALUES.lock().unwrap().get(&bits).map(|entry| &entry.value) {
        Some(Value::Float(value)) => Some(*value),
        _ => None,
    }
}
pub fn complex_value(bits: u64) -> Option<(f64, f64)> {
    match VALUES.lock().unwrap().get(&bits).map(|entry| &entry.value) {
        Some(Value::Complex(real, imag)) => Some((*real, *imag)),
        _ => None,
    }
}
pub unsafe extern "C" fn numeric_identity_new(bits: u64) -> OwnedHandleResult {
    let value = MoltObject::from_bits(bits);
    if let Some(integer) = value.as_int() {
        OwnedHandleResult::ok(heap_integer(i128::from(integer)))
    } else if let Some(float) = value.as_float() {
        OwnedHandleResult::ok(heap_float(float))
    } else {
        OwnedHandleResult::error()
    }
}
pub unsafe extern "C" fn scalar_payload_borrowed(
    _bits: u64,
    kind: MoltTypeTag,
) -> BorrowedHandleResult {
    // This fixture owns exact carriers only, never managed intrinsic fields.
    match kind {
        MoltTypeTag::Int | MoltTypeTag::Float | MoltTypeTag::Complex => {
            BorrowedHandleResult::missing()
        }
        _ => BorrowedHandleResult::error(),
    }
}
pub unsafe extern "C" fn float_payload(bits: u64, out: *mut f64) -> i32 {
    if out.is_null() {
        return -1;
    }
    let Some(value) = float_value(bits) else {
        return -1;
    };
    unsafe { out.write(value) };
    0
}
pub unsafe extern "C" fn int_sign(bits: u64) -> i32 {
    if integer_pattern(bits).is_some() {
        1
    } else {
        integer_value(bits).map_or(0, |value| value.signum() as i32)
    }
}
pub unsafe extern "C" fn int_num_bits(bits: u64, out: *mut usize) -> i32 {
    if out.is_null() {
        return -1;
    }
    if let Some((byte, length)) = integer_pattern(bits) {
        unsafe { out.write((length - 1) * 8 + (8 - byte.leading_zeros()) as usize) };
        return 0;
    }
    let Some(value) = integer_value(bits) else {
        return -1;
    };
    unsafe { out.write((128 - value.unsigned_abs().leading_zeros()) as usize) };
    0
}
pub unsafe extern "C" fn int_to_bytes(
    bits: u64,
    out: *mut u8,
    length: usize,
    little: i32,
    signed: i32,
) -> i32 {
    use molt_cpython_abi::hooks::{
        INT_BYTES_INVALID, INT_BYTES_NEGATIVE_UNSIGNED, INT_BYTES_OK, INT_BYTES_OVERFLOW,
    };
    if let Some((byte, width)) = integer_pattern(bits) {
        if length > isize::MAX as usize || (length != 0 && out.is_null()) {
            return INT_BYTES_INVALID;
        }
        for index in 0..length {
            unsafe {
                out.add(if little != 0 {
                    index
                } else {
                    length - 1 - index
                })
                .write(if index < width { byte } else { 0 })
            };
        }
        return if length < width || (signed != 0 && length == width && byte & 128 != 0) {
            INT_BYTES_OVERFLOW
        } else {
            INT_BYTES_OK
        };
    }
    let Some(value) = integer_value(bits) else {
        return INT_BYTES_INVALID;
    };
    if length > isize::MAX as usize || (length != 0 && out.is_null()) {
        return INT_BYTES_INVALID;
    }
    if value < 0 && signed == 0 {
        return INT_BYTES_NEGATIVE_UNSIGNED;
    }
    let bytes = value.to_le_bytes();
    for index in 0..length {
        let byte = bytes
            .get(index)
            .copied()
            .unwrap_or(if value < 0 { 255 } else { 0 });
        unsafe {
            out.add(if little != 0 {
                index
            } else {
                length - 1 - index
            })
            .write(byte)
        };
    }
    let fits = if length >= 16 {
        true
    } else if length == 0 {
        value == 0 || signed != 0 && value == -1
    } else {
        let width = length * 8;
        if signed != 0 {
            -(1i128 << (width - 1)) <= value && value < 1i128 << (width - 1)
        } else {
            value >= 0 && value < 1i128 << width
        }
    };
    if fits {
        INT_BYTES_OK
    } else {
        INT_BYTES_OVERFLOW
    }
}
pub unsafe extern "C" fn int_from_bytes(
    data: *const u8,
    length: usize,
    little: i32,
    signed: i32,
) -> u64 {
    if length > 16 || (length != 0 && data.is_null()) {
        return 0;
    }
    let mut bytes = [0u8; 16];
    for (index, byte) in bytes.iter_mut().take(length).enumerate() {
        *byte = unsafe {
            data.add(if little != 0 {
                index
            } else {
                length - 1 - index
            })
            .read()
        };
    }
    if length != 0 && signed != 0 && bytes[length - 1] & 128 != 0 {
        bytes[length..].fill(255);
    }
    heap_integer(i128::from_le_bytes(bytes))
}

pub fn fresh_handle() -> u64 {
    allocate(Value::Opaque {
        supports_subscript: false,
    })
}
/// A logical subscript capability independent of the physical object shell.
pub fn subscriptable_handle() -> u64 {
    allocate(Value::Opaque {
        supports_subscript: true,
    })
}
/// A real managed Type identity for the bounded subtype-provider fixture.
pub fn managed_type_handle() -> u64 {
    allocate(Value::ManagedType)
}
pub fn contains(bits: u64) -> bool {
    VALUES.lock().unwrap().contains_key(&bits)
}
/// Attach fixture observations to the one owner registry. The observer runs
/// once, after terminal value release, even when a container retires its child.
pub fn observe_retirement(bits: u64, observer: fn(u64)) {
    let mut values = VALUES.lock().unwrap();
    let entry = values.get_mut(&bits).expect("observe a live fixture owner");
    assert!(entry.on_retire.replace(observer).is_none());
}
pub unsafe extern "C" fn method_new(function: u64, receiver: u64) -> OwnedHandleResult {
    unsafe {
        inc_ref(function);
        inc_ref(receiver);
    }
    OwnedHandleResult::ok(allocate(Value::Method { function, receiver }))
}
pub unsafe extern "C" fn method_part(
    bits: u64,
    part: molt_cpython_abi::hooks::MethodPart,
) -> BorrowedHandleResult {
    let values = VALUES.lock().unwrap();
    match values.get(&bits).map(|entry| &entry.value) {
        Some(Value::Method { function, receiver }) => BorrowedHandleResult::ok(match part {
            molt_cpython_abi::hooks::MethodPart::Function => *function,
            molt_cpython_abi::hooks::MethodPart::Receiver => *receiver,
        }),
        _ => BorrowedHandleResult::error(),
    }
}
pub unsafe extern "C" fn register_c_function(
    _: u64,
    flags: std::os::raw::c_int,
    _: u64,
    _: bool,
    _: u64,
    _: *const u8,
    _: usize,
) -> u64 {
    allocate(Value::CFunction {
        method: flags & abi_types::METH_METHOD != 0,
    })
}

pub unsafe extern "C" fn inc_ref(bits: u64) {
    // Inline scalars have no runtime heap owner. A heap handle must belong to
    // this registry; accepting an unknown handle would hide a split allocator.
    if !MoltObject::from_bits(bits).is_ptr() {
        return;
    }
    let retain = || {
        let mut values = VALUES.lock().unwrap();
        let value = values
            .get_mut(&bits)
            .expect("retain unknown fixture heap owner");
        let previous = value.refs;
        value.refs += 1;
        Some(u32::try_from(previous).unwrap())
    };
    if GLOBAL_BRIDGE
        .transition_runtime_owner_add(bits, false, 0, retain)
        .is_none()
    {
        let _ = retain();
    }
}
pub unsafe extern "C" fn dec_ref(bits: u64) {
    if !MoltObject::from_bits(bits).is_ptr() {
        return;
    }
    let release = || {
        let mut values = VALUES.lock().unwrap();
        let value = values
            .get_mut(&bits)
            .expect("release unknown fixture heap owner");
        let previous = value.refs;
        value.refs = previous
            .checked_sub(1)
            .expect("fixture runtime ownership underflow");
        u32::try_from(previous).unwrap()
    };
    let restore = || {
        VALUES.lock().unwrap().get_mut(&bits).unwrap().refs += 1;
    };
    let terminal = match GLOBAL_BRIDGE.transition_runtime_owner_release(bits, 0, release, restore) {
        Some(outcome) => {
            if outcome.should_finalize() {
                drop(GLOBAL_BRIDGE.retire_runtime_object_deferred(bits));
                assert_eq!(release(), 1);
            }
            outcome.should_finalize()
        }
        None => release() == 1,
    };
    if !terminal {
        return;
    }
    let Entry {
        value, on_retire, ..
    } = VALUES.lock().unwrap().remove(&bits).unwrap();
    match value {
        Value::Dict(entries, _) => {
            for (key, value) in entries.into_iter().flatten() {
                unsafe {
                    dec_ref(key);
                    dec_ref(value);
                }
            }
        }
        Value::Method { function, receiver } => unsafe {
            dec_ref(function);
            dec_ref(receiver);
        },
        Value::Foreign(address) => unsafe {
            molt_cpython_abi::bridge::molt_foreign_object_release(address)
        },
        Value::Module(dict) => unsafe { dec_ref(dict) },
        Value::List(items) => {
            for item in items {
                unsafe { dec_ref(item) };
            }
        }
        Value::Tuple(items) => {
            for item in items.into_iter().flatten() {
                unsafe { dec_ref(item) };
            }
        }
        Value::Iterator { source, .. } => unsafe { dec_ref(source) },
        Value::Integer(_)
        | Value::PatternInteger { .. }
        | Value::Float(_)
        | Value::Complex(_, _)
        | Value::Bytes(_)
        | Value::String(_)
        | Value::Opaque { .. }
        | Value::ManagedType
        | Value::CFunction { .. } => {}
    }
    if let Some(observer) = on_retire {
        observer(bits);
    }
}
/// View admission uses this fixture's actual owner, never the permissive stub.
pub unsafe extern "C" fn try_mark_abi_view(bits: u64, _present: i32) -> i32 {
    if !MoltObject::from_bits(bits).is_ptr() {
        return 1;
    }
    i32::from(
        VALUES
            .lock()
            .unwrap()
            .get(&bits)
            .is_some_and(|value| value.refs > 0),
    )
}
pub unsafe extern "C" fn ref_count(bits: u64) -> usize {
    VALUES
        .lock()
        .unwrap()
        .get(&bits)
        .map_or(0, |value| value.refs)
}
pub unsafe extern "C" fn foreign_new(address: usize) -> u64 {
    allocate(Value::Foreign(address))
}
pub unsafe extern "C" fn alloc_dict() -> u64 {
    allocate(Value::Dict(Vec::new(), Box::new(0)))
}
pub unsafe extern "C" fn alloc_module(name: *const u8, len: usize) -> u64 {
    let dict = unsafe { alloc_dict() };
    let key = unsafe { alloc_str(b"__name__".as_ptr(), 8) };
    let value = unsafe { alloc_str(name, len) };
    assert_eq!(
        unsafe { dict_mutate(dict, key, value, 0, None, std::ptr::null_mut()) },
        0
    );
    unsafe {
        dec_ref(key);
        dec_ref(value);
    }
    allocate(Value::Module(dict))
}
pub unsafe extern "C" fn module_get_dict(module: u64) -> BorrowedHandleResult {
    match VALUES
        .lock()
        .unwrap()
        .get(&module)
        .map(|entry| &entry.value)
    {
        Some(Value::Module(dict)) => BorrowedHandleResult::ok(*dict),
        _ => BorrowedHandleResult::error(),
    }
}
pub unsafe extern "C" fn dict_resolve(
    bits: u64,
    _: molt_cpython_abi::hooks::DictResolve,
) -> BorrowedHandleResult {
    if VALUES
        .lock()
        .unwrap()
        .get(&bits)
        .is_some_and(|entry| matches!(entry.value, Value::Dict(..)))
    {
        BorrowedHandleResult::ok(bits)
    } else {
        BorrowedHandleResult::missing()
    }
}
fn key_equal(values: &HashMap<u64, Entry>, left: u64, right: u64) -> bool {
    if left == right {
        return true;
    }
    let integer = |bits| {
        MoltObject::from_bits(bits)
            .as_int()
            .map(i128::from)
            .or_else(|| match values.get(&bits).map(|entry| &entry.value) {
                Some(Value::Integer(value)) => Some(*value),
                _ => None,
            })
    };
    if let (Some(left), Some(right)) = (integer(left), integer(right)) {
        return left == right;
    }
    match (values.get(&left), values.get(&right)) {
        (
            Some(Entry {
                value: Value::String(left),
                ..
            }),
            Some(Entry {
                value: Value::String(right),
                ..
            }),
        ) => left == right,
        _ => false,
    }
}
fn dict_index(values: &HashMap<u64, Entry>, dict: u64, key: u64) -> Option<usize> {
    let Value::Dict(entries, _) = &values.get(&dict)?.value else {
        return None;
    };
    entries
        .iter()
        .position(|row| row.is_some_and(|(stored, _)| key_equal(values, stored, key)))
}
// The fixture follows the hook transaction: storage commit, publication, then
// displaced-owner retirement. No callback or finalizer runs under VALUES.
pub unsafe extern "C" fn dict_mutate(
    dict: u64,
    key: u64,
    value: u64,
    delete: u8,
    publish: Option<molt_cpython_abi::hooks::DictPublishCallback>,
    context: *mut std::ffi::c_void,
) -> i32 {
    if !matches!(
        unsafe { dict_resolve(dict, molt_cpython_abi::hooks::DictResolve::Mutable) }.decode(),
        molt_cpython_abi::hooks::DecodedHandleResult::Ok(_)
    ) {
        unsafe {
            molt_cpython_abi::api::errors::PyErr_SetString(
                (&raw mut abi_types::PyExc_TypeError).cast(),
                c"fixture mutation requires a dictionary".as_ptr(),
            );
        }
        return -1;
    }
    if delete == 0 {
        unsafe {
            inc_ref(key);
            inc_ref(value);
        }
    }
    let displaced = {
        let mut values = VALUES.lock().unwrap();
        let index = dict_index(&values, dict, key);
        let Value::Dict(entries, _) = &mut values.get_mut(&dict).unwrap().value else {
            unreachable!("dictionary admitted above");
        };
        if delete != 0 {
            let Some(index) = index else {
                return 1;
            };
            entries[index].take()
        } else if let Some(index) = index {
            // Preserve the original equal key and its position. The incoming
            // extra key owner retires alongside the displaced value.
            Some((
                key,
                std::mem::replace(&mut entries[index].as_mut().unwrap().1, value),
            ))
        } else {
            entries.push(Some((key, value)));
            None
        }
    };
    let status = publish.map_or(0, |publish| unsafe { publish(context) });
    if let Some((key, value)) = displaced {
        unsafe {
            dec_ref(key);
            dec_ref(value);
        }
    }
    status
}
pub unsafe extern "C" fn dict_pop(dict: u64, key: u64) -> OwnedHandleResult {
    let removed = {
        let mut values = VALUES.lock().unwrap();
        let index = dict_index(&values, dict, key);
        let Some(Entry {
            value: Value::Dict(entries, _),
            ..
        }) = values.get_mut(&dict)
        else {
            drop(values);
            unsafe {
                molt_cpython_abi::api::errors::PyErr_SetString(
                    (&raw mut abi_types::PyExc_TypeError).cast(),
                    c"fixture pop requires a dictionary".as_ptr(),
                );
            }
            return OwnedHandleResult::error();
        };
        index.and_then(|index| entries[index].take())
    };
    match removed {
        Some((key, value)) => {
            unsafe { dec_ref(key) };
            OwnedHandleResult::ok(value)
        }
        None => OwnedHandleResult::missing(),
    }
}
pub unsafe extern "C" fn dict_get(
    dict: u64,
    key: u64,
    _: DictHashSource,
    _: i64,
) -> BorrowedHandleResult {
    let values = VALUES.lock().unwrap();
    let Some(Entry {
        value: Value::Dict(entries, _),
        ..
    }) = values.get(&dict)
    else {
        return BorrowedHandleResult::error();
    };
    dict_index(&values, dict, key)
        .map(|index| entries[index].unwrap().1)
        .map_or_else(BorrowedHandleResult::missing, BorrowedHandleResult::ok)
}
pub unsafe extern "C" fn dict_snapshot(
    dict: u64,
    output: *mut molt_cpython_abi::abi_types::DictViewState,
) -> i32 {
    let values = VALUES.lock().unwrap();
    let Some(Entry {
        value: Value::Dict(entries, keys),
        ..
    }) = values.get(&dict)
    else {
        return -1;
    };
    let Some(output) = (unsafe { output.as_mut() }) else {
        return -1;
    };
    output.used = entries.iter().flatten().count() as isize;
    output.keys = std::ptr::from_ref(keys.as_ref()).cast_mut().cast();
    0
}
pub unsafe extern "C" fn dict_len(dict: u64) -> usize {
    let values = VALUES.lock().unwrap();
    let Some(Entry {
        value: Value::Dict(entries, _),
        ..
    }) = values.get(&dict)
    else {
        return 0;
    };
    entries.iter().flatten().count()
}
pub unsafe extern "C" fn dict_next(
    dict: u64,
    position: *mut usize,
    out_key: *mut u64,
    out_value: *mut u64,
    out_hash: *mut i64,
) -> i32 {
    // This store compares keys by identity, so it keeps no hash.
    if !out_hash.is_null() {
        unsafe { *out_hash = 0 };
    }
    if position.is_null() {
        return 0;
    }
    let values = VALUES.lock().unwrap();
    let Some(Entry {
        value: Value::Dict(entries, _),
        ..
    }) = values.get(&dict)
    else {
        return 0;
    };
    let start = unsafe { *position };
    let Some((index, &(key, value))) = entries
        .iter()
        .enumerate()
        .skip(start)
        .find_map(|(index, row)| row.as_ref().map(|pair| (index, pair)))
    else {
        return 0;
    };
    unsafe {
        *position = index + 1;
        if !out_key.is_null() {
            *out_key = key;
        }
        if !out_value.is_null() {
            *out_value = value;
        }
    }
    1
}
pub unsafe extern "C" fn dict_op(op: u32, dict: u64) -> u64 {
    assert_eq!(op, molt_cpython_abi::DictOp::Clear as u32);
    let entries = {
        let mut values = VALUES.lock().unwrap();
        let Some(Entry {
            value: Value::Dict(entries, _),
            ..
        }) = values.get_mut(&dict)
        else {
            return 0;
        };
        std::mem::take(entries)
    };
    for (key, value) in entries.into_iter().flatten() {
        unsafe {
            dec_ref(key);
            dec_ref(value);
        }
    }
    MoltObject::none().bits()
}
pub unsafe extern "C" fn alloc_bytes(data: *const u8, len: usize) -> u64 {
    let bytes = if len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
    };
    allocate(Value::Bytes(bytes))
}
pub unsafe extern "C" fn bytes_data(bits: u64, out_len: *mut usize) -> *const u8 {
    let values = VALUES.lock().unwrap();
    let Some(Entry {
        value: Value::Bytes(bytes),
        ..
    }) = values.get(&bits)
    else {
        return std::ptr::null();
    };
    if !out_len.is_null() {
        unsafe { *out_len = bytes.len() };
    }
    bytes.as_ptr()
}
/// The caller transfers each existing owned edge into this fixture tuple.
pub fn list_values(bits: u64) -> Option<Vec<u64>> {
    match VALUES.lock().unwrap().get(&bits).map(|entry| &entry.value) {
        Some(Value::List(items)) => Some(items.clone()),
        _ => None,
    }
}
pub fn tuple_from_owned(items: Vec<u64>) -> u64 {
    allocate(Value::Tuple(items.into_iter().map(Some).collect()))
}
pub unsafe extern "C" fn alloc_str(data: *const u8, len: usize) -> u64 {
    let mut bytes = if data.is_null() || len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
    };
    bytes.push(0);
    allocate(Value::String(bytes))
}
pub unsafe extern "C" fn str_data(bits: u64, out_len: *mut usize) -> *const u8 {
    let values = VALUES.lock().unwrap();
    if let Some(Entry {
        value: Value::String(bytes),
        ..
    }) = values.get(&bits)
    {
        if !out_len.is_null() {
            unsafe {
                *out_len = bytes.len() - 1;
            }
        }
        return bytes.as_ptr();
    }
    std::ptr::null()
}
pub unsafe extern "C" fn classify_heap(bits: u64) -> MoltTypeTag {
    let values = VALUES.lock().unwrap();
    match values.get(&bits).map(|entry| &entry.value) {
        Some(Value::Integer(_) | Value::PatternInteger { .. }) => MoltTypeTag::Int,
        Some(Value::Float(_)) => MoltTypeTag::Float,
        Some(Value::Complex(_, _)) => MoltTypeTag::Complex,
        Some(Value::ManagedType) => MoltTypeTag::Type,
        Some(Value::CFunction { .. }) => MoltTypeTag::RuntimeCallable,
        Some(Value::Method { .. }) => MoltTypeTag::BoundMethod,
        Some(Value::String(_)) => MoltTypeTag::Str,
        Some(Value::Bytes(_)) => MoltTypeTag::Bytes,
        Some(Value::Dict(..)) => MoltTypeTag::Dict,
        Some(Value::List(_)) => MoltTypeTag::List,
        Some(Value::Tuple(_)) => MoltTypeTag::Tuple,
        Some(Value::Module(_)) => MoltTypeTag::Module,
        _ => MoltTypeTag::Other,
    }
}
// Storage classification does not supply Python class identity. Public type
// predicates and diagnostic text admission use the runtime class hook, exactly
// as the production provider does. Native declarations retain a FOREIGN owner
// in this process-lifetime class table and project to their original physical
// type. They are not managed Type identities or a second PyType shell.
struct Classes {
    type_class: u64,
    string: u64,
    boolean: u64,
    integer: u64,
    float: u64,
    complex: u64,
    bytes: u64,
    tuple: u64,
    dict: u64,
    module: u64,
    list: u64,
    function: u64,
    method: u64,
    python_method: u64,
    opaque: u64,
}
static CLASSES: OnceLock<Classes> = OnceLock::new();

fn initialize_class_bindings() -> Classes {
    let bind = |class: *mut PyTypeObject| unsafe {
        GLOBAL_BRIDGE
            .molt_value_for_pyobj(class.cast())
            .expect("acquire fixture native class through the installed foreign owner")
    };
    Classes {
        type_class: bind(&raw mut abi_types::PyType_Type),
        string: bind(&raw mut abi_types::PyUnicode_Type),
        boolean: bind(&raw mut abi_types::PyBool_Type),
        integer: bind(&raw mut abi_types::PyLong_Type),
        float: bind(&raw mut abi_types::PyFloat_Type),
        complex: bind(&raw mut abi_types::PyComplex_Type),
        bytes: bind(&raw mut abi_types::PyBytes_Type),
        tuple: bind(&raw mut abi_types::PyTuple_Type),
        dict: bind(&raw mut abi_types::PyDict_Type),
        module: bind(&raw mut abi_types::PyModule_Type),
        list: bind(&raw mut abi_types::PyList_Type),
        function: bind(&raw mut abi_types::PyCFunction_Type),
        method: bind(&raw mut abi_types::PyCMethod_Type),
        python_method: bind(&raw mut abi_types::PyMethod_Type),
        opaque: bind(&raw mut abi_types::MoltManaged_Type),
    }
}
pub unsafe extern "C" fn runtime_class_borrowed(bits: u64) -> BorrowedHandleResult {
    let classes = CLASSES
        .get()
        .expect("initialize fixture class bindings before C-API execution");
    let value = MoltObject::from_bits(bits);
    if value.is_bool() {
        return BorrowedHandleResult::ok(classes.boolean);
    }
    if value.is_int() {
        return BorrowedHandleResult::ok(classes.integer);
    }
    if value.is_float() {
        return BorrowedHandleResult::ok(classes.float);
    }
    let callable_class = {
        let values = VALUES.lock().unwrap();
        match values.get(&bits).map(|entry| &entry.value) {
            Some(Value::ManagedType) => Some(classes.type_class),
            Some(Value::CFunction { method: true }) => Some(classes.method),
            Some(Value::CFunction { method: false }) => Some(classes.function),
            Some(Value::Method { .. }) => Some(classes.python_method),
            _ => None,
        }
    };
    if let Some(class) = callable_class {
        return BorrowedHandleResult::ok(class);
    }
    // Specialized inline-list fixtures keep their explicit observation registries.
    // Consult their installed classifier without holding the shared value lock.
    let tag = unsafe { molt_cpython_abi::hooks::hooks_or_stubs().classify_heap(bits) };
    let class = match tag {
        MoltTypeTag::Type => classes.type_class,
        MoltTypeTag::Str => classes.string,
        MoltTypeTag::Bool => classes.boolean,
        MoltTypeTag::Int => classes.integer,
        MoltTypeTag::Float => classes.float,
        MoltTypeTag::Complex => classes.complex,
        MoltTypeTag::Bytes => classes.bytes,
        MoltTypeTag::Dict => classes.dict,
        MoltTypeTag::Module => classes.module,
        MoltTypeTag::List => classes.list,
        MoltTypeTag::Tuple => classes.tuple,
        _ => classes.opaque,
    };
    BorrowedHandleResult::ok(class)
}
pub unsafe extern "C" fn type_is_subtype(subclass: u64, class: u64) -> i32 {
    let classes = CLASSES
        .get()
        .expect("initialize fixture class bindings before C-API execution");
    i32::from(
        subclass == class
            || (subclass == classes.method && class == classes.function)
            || (subclass == classes.boolean && class == classes.integer),
    )
}
// Formatting is intentionally limited to the fixture's strings and inline
// scalars. The result always allocates or retains in this same owner registry.
unsafe fn stringify(bits: u64, repr: bool) -> OwnedHandleResult {
    let object = MoltObject::from_bits(bits);
    let text = if object.is_none() {
        "None".to_owned()
    } else if let Some(value) = object.as_bool() {
        if value { "True" } else { "False" }.to_owned()
    } else if let Some(value) = integer_value(bits) {
        value.to_string()
    } else if let Some(value) = float_value(bits) {
        value.to_string()
    } else {
        let values = VALUES.lock().unwrap();
        let Some(Entry {
            value: Value::String(bytes),
            ..
        }) = values.get(&bits)
        else {
            return OwnedHandleResult::error();
        };
        if !repr {
            drop(values);
            unsafe { inc_ref(bits) };
            return OwnedHandleResult::ok(bits);
        }
        format!("'{}'", String::from_utf8_lossy(&bytes[..bytes.len() - 1]))
    };
    OwnedHandleResult::ok(unsafe { alloc_str(text.as_ptr(), text.len()) })
}
pub unsafe extern "C" fn object_str(bits: u64) -> OwnedHandleResult {
    unsafe { stringify(bits, false) }
}
pub unsafe extern "C" fn object_repr(bits: u64) -> OwnedHandleResult {
    unsafe { stringify(bits, true) }
}
static NOT_IMPLEMENTED: LazyLock<u64> = LazyLock::new(|| {
    let bits = fresh_handle();
    unsafe {
        GLOBAL_BRIDGE
            .bind_static_pyobj_to_runtime_handle(
                &raw mut abi_types::Py_NotImplementedSentinel,
                bits,
                true,
            )
            .expect("bind fixture NotImplemented singleton")
    };
    bits
});

pub unsafe extern "C" fn richcompare(
    operation: std::os::raw::c_int,
    left: u64,
    right: u64,
) -> OwnedHandleResult {
    use molt_cpython_abi::hooks::DecodedHandleResult;
    if !(0..=5).contains(&operation) {
        unsafe { molt_cpython_abi::api::errors::PyErr_BadInternalCall() };
        return OwnedHandleResult::error();
    }
    let compare = molt_cpython_abi::hooks::hooks_or_stubs().object_richcompare_builtin;
    let DecodedHandleResult::Ok(class) = unsafe { runtime_class_borrowed(left) }.decode() else {
        return OwnedHandleResult::error();
    };
    let result = unsafe { compare(class, operation, left, right) };
    if !matches!(result.decode(), DecodedHandleResult::Ok(bits) if bits == not_implemented()) {
        return result;
    }
    let DecodedHandleResult::Ok(class) = unsafe { runtime_class_borrowed(right) }.decode() else {
        return OwnedHandleResult::error();
    };
    let reflected = [4, 5, 2, 3, 0, 1][operation as usize];
    let result = unsafe { compare(class, reflected, right, left) };
    if !matches!(result.decode(), DecodedHandleResult::Ok(bits) if bits == not_implemented()) {
        return result;
    }
    if matches!(operation, 2 | 3) {
        return OwnedHandleResult::ok(
            MoltObject::from_bool(if operation == 2 {
                left == right
            } else {
                left != right
            })
            .bits(),
        );
    }
    unsafe {
        molt_cpython_abi::api::errors::PyErr_SetNone((&raw mut abi_types::PyExc_TypeError).cast())
    };
    OwnedHandleResult::error()
}

pub fn not_implemented() -> u64 {
    *NOT_IMPLEMENTED
}

pub fn prepare_class_bindings() {
    CLASSES.get_or_init(initialize_class_bindings);
}

pub fn wire_class_identity(hooks: &mut RuntimeHooks) {
    hooks.runtime_class_borrowed = Some(runtime_class_borrowed);
    hooks.type_is_subtype = type_is_subtype;
}

/// A provider opting into numeric identity also supplies its real storage,
/// payload and refcount authority. Individual protocol fixtures compose their
/// own classifiers explicitly; the lifecycle transaction never adds this.
pub unsafe extern "C" fn numeric_hash(bits: u64) -> i64 {
    if let Some(value) = integer_value(bits) {
        let modulus = if usize::BITS == 64 {
            (1u128 << 61) - 1
        } else {
            (1u128 << 31) - 1
        };
        let magnitude = (value.unsigned_abs() % modulus) as i64;
        let hash = if value < 0 { -magnitude } else { magnitude };
        return if hash == -1 { -2 } else { hash };
    }
    if let Some(value) = float_value(bits) {
        return unsafe {
            molt_cpython_abi::api::numbers::_Py_HashDouble(std::ptr::null_mut(), value) as i64
        };
    }
    unsafe { super::fake_complex::hash(bits) }
}

pub fn wire_numeric(hooks: &mut RuntimeHooks) {
    hooks.foreign_new = foreign_new;
    hooks.try_mark_abi_view = try_mark_abi_view;
    hooks.object_hash = numeric_hash;
    hooks.numeric_identity_new = Some(numeric_identity_new);
    hooks.scalar_payload_borrowed = scalar_payload_borrowed;
    hooks.float_payload = float_payload;
    hooks.complex_parts = super::fake_complex::parts;
    hooks.complex_from_doubles = super::fake_complex::from_doubles;
    hooks.int_sign = int_sign;
    hooks.int_num_bits = int_num_bits;
    hooks.int_to_bytes = int_to_bytes;
    hooks.int_from_bytes = int_from_bytes;
    hooks.classify_heap = Some(classify_heap);
    hooks.inc_ref = inc_ref;
    hooks.dec_ref = dec_ref;
    hooks.ref_count = Some(ref_count);
}

/// The shared language fixture declares its Python target, independently of
/// the production interpreter owner. Version-specific tests supply their own hook.
pub unsafe extern "C" fn target_python_version()
-> molt_lang_obj_model::python_version::PythonVersionInfo {
    super::fixture_python_version((3, 12))
}

pub fn wire(hooks: &mut RuntimeHooks) {
    hooks.target_python_version = target_python_version;
    wire_numeric(hooks);
    hooks.register_c_function = Some(register_c_function);
    hooks.method_new = Some(method_new);
    hooks.method_part = method_part;
    hooks.alloc_dict = alloc_dict;
    hooks.alloc_module = alloc_module;
    hooks.module_get_dict_borrowed = module_get_dict;
    hooks.dict_mutate = dict_mutate;
    hooks.dict_pop = dict_pop;
    hooks.dict_resolve = dict_resolve;
    hooks.dict_get = dict_get;
    hooks.dict_len = dict_len;
    hooks.dict_snapshot = dict_snapshot;
    hooks.dict_next = dict_next;
    hooks.dict_op = dict_op;
    hooks.alloc_str = Some(alloc_str);
    hooks.str_data = str_data;
    hooks.classify_heap = Some(classify_heap);
    wire_class_identity(hooks);
    hooks.inc_ref = inc_ref;
    hooks.dec_ref = dec_ref;
    hooks.ref_count = Some(ref_count);
    hooks.object_str = object_str;
    hooks.object_repr = object_repr;
}

/// Enable sequence storage and Python iteration in this same owner registry.
/// Other fixture binaries retain their explicit native or specialized storage
/// capability profiles; no process-wide default or stub contract changes.
pub fn wire_sequences(hooks: &mut RuntimeHooks) {
    wire(hooks);
    sequences::wire(hooks);
}
