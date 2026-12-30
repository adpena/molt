//! Native IO member ownership, publication and access share this table.
//! Ordinary Python attributes live in the handle's instance dictionary; native
//! getsets remain data descriptors even when that dictionary contains their name.
use super::*;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::builtins::types::NativeDescriptorSelector;
use crate::builtins::types::{
    NativeDescriptorFlavor, NativeDescriptorSpec, alloc_native_descriptor,
};
use crate::object::layout::{
    native_descriptor_getter_bits, native_descriptor_name_bits, native_descriptor_operation,
    native_descriptor_owner_bits,
};
use crate::object::{StreamBacking, StreamLifecycle};
use molt_codegen_abi::IoOperation;

#[derive(Clone, Copy, PartialEq, Eq)]
enum IoClass {
    Base,
    TextBase,
    File,
    Stream(StreamClass),
}

impl IoClass {
    fn bits(self, py: &PyToken<'_>) -> u64 {
        let classes = builtin_classes(py);
        match self {
            Self::Base => classes.io_base,
            Self::TextBase => classes.text_io_base,
            Self::File => classes.file,
            Self::Stream(class) => class.bits(py),
        }
    }
}

struct IoMember {
    name: crate::NameId,
    owners: &'static [IoClass],
    operation: IoOperation,
    // FileIO.name and TextIOWrapper.mode are ordinary initialized attributes in
    // CPython. The native backing also retains operational resource metadata.
    dictionary: bool,
}

const IO_MEMBERS: &[IoMember] = &[
    IoMember {
        name: crate::NameId::DunderDict,
        owners: &[IoClass::Base],
        operation: IoOperation::Dictionary,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Closed,
        owners: &[
            IoClass::Base,
            IoClass::File,
            IoClass::Stream(StreamClass::FileIO),
            IoClass::Stream(StreamClass::BufferedReader),
            IoClass::Stream(StreamClass::BufferedWriter),
            IoClass::Stream(StreamClass::BufferedRandom),
            IoClass::Stream(StreamClass::TextIOWrapper),
            IoClass::Stream(StreamClass::BytesIO),
            IoClass::Stream(StreamClass::StringIO),
        ],
        operation: IoOperation::Closed,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Name,
        owners: &[
            IoClass::File,
            IoClass::Stream(StreamClass::BufferedReader),
            IoClass::Stream(StreamClass::BufferedWriter),
            IoClass::Stream(StreamClass::BufferedRandom),
            IoClass::Stream(StreamClass::TextIOWrapper),
        ],
        operation: IoOperation::Name,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Name,
        owners: &[IoClass::Stream(StreamClass::FileIO)],
        operation: IoOperation::Name,
        dictionary: true,
    },
    IoMember {
        name: crate::NameId::Mode,
        owners: &[
            IoClass::File,
            IoClass::Stream(StreamClass::FileIO),
            IoClass::Stream(StreamClass::BufferedReader),
            IoClass::Stream(StreamClass::BufferedWriter),
            IoClass::Stream(StreamClass::BufferedRandom),
        ],
        operation: IoOperation::Mode,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Mode,
        owners: &[IoClass::Stream(StreamClass::TextIOWrapper)],
        operation: IoOperation::Mode,
        dictionary: true,
    },
    IoMember {
        name: crate::NameId::Encoding,
        owners: &[
            IoClass::File,
            IoClass::TextBase,
            IoClass::Stream(StreamClass::TextIOWrapper),
        ],
        operation: IoOperation::Encoding,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Errors,
        owners: &[
            IoClass::File,
            IoClass::TextBase,
            IoClass::Stream(StreamClass::TextIOWrapper),
        ],
        operation: IoOperation::Errors,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Newlines,
        owners: &[
            IoClass::File,
            IoClass::TextBase,
            IoClass::Stream(StreamClass::TextIOWrapper),
            IoClass::Stream(StreamClass::StringIO),
        ],
        operation: IoOperation::Newlines,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::LineBuffering,
        owners: &[
            IoClass::File,
            IoClass::Stream(StreamClass::TextIOWrapper),
            IoClass::Stream(StreamClass::StringIO),
        ],
        operation: IoOperation::LineBuffering,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::WriteThrough,
        owners: &[IoClass::File, IoClass::Stream(StreamClass::TextIOWrapper)],
        operation: IoOperation::WriteThrough,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::LowerBuffer,
        owners: &[IoClass::File, IoClass::Stream(StreamClass::TextIOWrapper)],
        operation: IoOperation::Buffer,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Raw,
        owners: &[
            IoClass::Stream(StreamClass::BufferedReader),
            IoClass::Stream(StreamClass::BufferedWriter),
            IoClass::Stream(StreamClass::BufferedRandom),
        ],
        operation: IoOperation::Raw,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::Closefd,
        owners: &[IoClass::Stream(StreamClass::FileIO)],
        operation: IoOperation::Closefd,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::PrivateChunkSize,
        owners: &[IoClass::Stream(StreamClass::TextIOWrapper)],
        operation: IoOperation::ChunkSize,
        dictionary: false,
    },
    IoMember {
        name: crate::NameId::PrivateFinalizing,
        owners: &[
            IoClass::Stream(StreamClass::FileIO),
            IoClass::Stream(StreamClass::BufferedReader),
            IoClass::Stream(StreamClass::BufferedWriter),
            IoClass::Stream(StreamClass::BufferedRandom),
            IoClass::Stream(StreamClass::TextIOWrapper),
        ],
        operation: IoOperation::Finalizing,
        dictionary: false,
    },
];

/// The members that a program can write.
const fn is_writable(operation: IoOperation) -> bool {
    matches!(operation, IoOperation::ChunkSize | IoOperation::Finalizing)
}

/// Called once by builtin-family publication, after every anchor is sealed.
/// Stage all namespaces before publishing any descriptor into a live class.
pub(crate) fn io_publish_members(py: &PyToken<'_>) -> bool {
    unsafe {
        let getter =
            crate::builtins::methods::alloc_builtin_function(py, fn_ref!(molt_io_member_get), 2);
        let Some(getter_ptr) = obj_from_bits(getter).as_ptr() else {
            return false;
        };
        let _getter = PtrDropGuard::new(py, getter_ptr);
        let setter =
            crate::builtins::methods::alloc_builtin_function(py, fn_ref!(io_member_set), 3);
        let Some(setter_ptr) = obj_from_bits(setter).as_ptr() else {
            return false;
        };
        let _setter = PtrDropGuard::new(py, setter_ptr);
        let deleter =
            crate::builtins::methods::alloc_builtin_function(py, fn_ref!(io_member_delete), 2);
        let Some(deleter_ptr) = obj_from_bits(deleter).as_ptr() else {
            return false;
        };
        let _deleter = PtrDropGuard::new(py, deleter_ptr);
        let mut owners = Vec::new();
        let mut publications = Vec::new();
        let bases = [IoClass::Base, IoClass::TextBase, IoClass::File];
        let streams = StreamClass::ALL.map(IoClass::Stream);
        for kind in bases.into_iter().chain(streams) {
            let owner = kind.bits(py);
            let class = obj_from_bits(owner).as_ptr().unwrap();
            let dictionary = class_dict_bits(class);
            let live = obj_from_bits(dictionary).as_ptr().unwrap();
            let staged_bits = crate::object::ops_dict::molt_dict_copy_attached_body(py, dictionary);
            let Some(staged) = obj_from_bits(staged_bits).as_ptr() else {
                return false;
            };
            owners.push(PtrDropGuard::new(py, staged));
            if exception_pending(py) {
                return false;
            }
            for member in IO_MEMBERS
                .iter()
                .filter(|member| !member.dictionary && member.owners.contains(&kind))
            {
                let Some(name) = member.name.owned_bits(py) else {
                    return false;
                };
                let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
                let (setter, deleter) = if is_writable(member.operation) {
                    (setter, deleter)
                } else {
                    (MoltObject::none().bits(), MoltObject::none().bits())
                };
                let descriptor = alloc_native_descriptor(
                    py,
                    NativeDescriptorSpec {
                        flavor: match member.operation {
                            IoOperation::Finalizing => NativeDescriptorFlavor::Member,
                            _ => NativeDescriptorFlavor::GetSet,
                        },
                        operation: NativeDescriptorSelector::Io(member.operation),
                        owner,
                        name,
                        doc: MoltObject::none().bits(),
                        getter,
                        setter,
                        deleter,
                    },
                );
                let Some(descriptor_ptr) = obj_from_bits(descriptor).as_ptr() else {
                    return false;
                };
                let _descriptor = PtrDropGuard::new(py, descriptor_ptr);
                if exception_pending(py) {
                    return false;
                }
                let completed = dict_set_in_place(py, staged, name, descriptor);
                if !completed {
                    return false;
                }
            }
            publications.push((class, live, staged));
        }
        for &(_, live, staged) in &publications {
            crate::object::ops::dict_publish_staged(py, live, staged);
        }
        for &(class, _, _) in &publications {
            class_bump_layout_version(class);
        }
        true
    }
}

/// Whether CPython's getter refuses this member in the state of the stream, and
/// with what answer. `None` lets the getter read it. The buffered getters ask
/// for an open stream. Those of `TextIOWrapper` differ from each other, and
/// 3.14 changed `buffer`, `closed` and the delegated ones.
fn refuse_member(
    py: &PyToken<'_>,
    class: Option<StreamClass>,
    handle: &MoltFileHandle,
    operation: IoOperation,
) -> Option<Option<u64>> {
    let state = handle.lifecycle;
    if operation == IoOperation::Finalizing {
        return None;
    }
    if !matches!(
        state,
        StreamLifecycle::Uninitialized | StreamLifecycle::Detached
    ) {
        return None;
    }
    let uninitialized = state == StreamLifecycle::Uninitialized;
    let from_3_14 = || crate::object::ops_sys::runtime_target_at_least(py, 3, 14);
    let held = handle.buffer_bits != 0 && !obj_from_bits(handle.buffer_bits).is_none();
    let refused = || {
        lifecycle::raise_not_open(py, handle);
        Some(None)
    };
    if class != Some(StreamClass::TextIOWrapper) {
        // `StringIO` inherits these two from `_TextIOBase`, which has no state.
        let inherited = matches!(operation, IoOperation::Encoding | IoOperation::Errors);
        return if class == Some(StreamClass::StringIO) && inherited {
            None
        } else {
            refused()
        };
    }
    match operation {
        IoOperation::Encoding | IoOperation::LineBuffering | IoOperation::WriteThrough => None,
        // `mode` is an ordinary attribute that `open` stores.
        IoOperation::Mode => None,
        IoOperation::Errors if !uninitialized => None,
        IoOperation::Closed if uninitialized && from_3_14() => {
            Some(Some(MoltObject::from_bool(true).bits()))
        }
        IoOperation::Name if uninitialized && held && from_3_14() => None,
        IoOperation::Buffer if held => None,
        IoOperation::Buffer if !from_3_14() => Some(Some(MoltObject::none().bits())),
        _ => refused(),
    }
}

pub(super) unsafe fn io_member_value(
    py: &PyToken<'_>,
    object: *mut u8,
    owner: u64,
    operation: IoOperation,
) -> Option<u64> {
    unsafe {
        if operation == IoOperation::Dictionary {
            let dictionary = crate::object::field_storage::materialize(py, object)?;
            inc_ref_bits(py, dictionary);
            return Some(dictionary);
        }
        // Explicit IOBase.closed on a concrete file still observes the base
        // marker. The descriptor's declaring owner, not its receiver storage,
        // determines which closed protocol it exposes.
        if operation == IoOperation::Closed && owner == builtin_classes(py).io_base {
            return io_base_is_closed(py, MoltObject::from_ptr(object).bits())
                .ok()
                .map(|closed| MoltObject::from_bool(closed).bits());
        }
        if object_type_id(object) != TYPE_ID_FILE_HANDLE {
            return matches!(
                operation,
                IoOperation::Encoding | IoOperation::Errors | IoOperation::Newlines
            )
            .then_some(MoltObject::none().bits());
        }
        let handle_ptr = file_handle_ptr(object);
        if handle_ptr.is_null() {
            return None;
        }
        if operation == IoOperation::Raw {
            return file_handle_raw_bits(py, object);
        }
        let class = StreamClass::of_stream(py, object);
        if let Some(refused) = refuse_member(py, class, &*handle_ptr, operation) {
            return refused;
        }
        // A closed `StringIO` answers for its codec, not for its newlines.
        let decoder = match operation {
            IoOperation::Newlines => Some(crate::NameId::Newlines),
            IoOperation::LineBuffering => Some(crate::NameId::LineBuffering),
            _ => None,
        };
        if let Some(name) = decoder
            && file_handle_is_closed(&*handle_ptr)
            && class == Some(StreamClass::StringIO)
        {
            closed::refuse(py, object, name);
            return None;
        }
        if matches!(
            operation,
            IoOperation::Name | IoOperation::Mode | IoOperation::Closed
        ) {
            let underlying = {
                let handle = &*handle_ptr;
                let value = handle.buffer_bits;
                if !(operation == IoOperation::Mode && handle.layer.is_some())
                    && value != 0
                    && !obj_from_bits(value).is_none()
                {
                    Some(value)
                } else {
                    None
                }
            };
            if let Some(underlying) = underlying {
                inc_ref_bits(py, underlying);
                let _owner = molt_runtime_core::OwnedRuntimeValue::from_owned_bits(
                    py.core_token(),
                    underlying,
                );
                let name = match operation {
                    IoOperation::Name => crate::NameId::Name,
                    IoOperation::Mode => crate::NameId::Mode,
                    IoOperation::Closed => crate::NameId::Closed,
                    _ => unreachable!(),
                };
                // Two text streams can stand above each other.
                let _depth = crate::state::recursion::RecursionGuard::enter(py)?;
                let name = name.owned_bits(py)?;
                let _name =
                    molt_runtime_core::OwnedRuntimeValue::from_owned_bits(py.core_token(), name);
                // No native handle reference/lock spans user attribute lookup.
                let value =
                    molt_getattr_builtin_attached_body(py, underlying, name, missing_bits(py));
                return (!exception_pending(py)).then_some(value);
            }
        }
        let handle = &*handle_ptr;
        match operation {
            IoOperation::Dictionary | IoOperation::Raw => unreachable!(),
            IoOperation::Closed => {
                Some(MoltObject::from_bool(file_handle_is_closed(handle)).bits())
            }
            IoOperation::Name => {
                if handle.name_bits == 0 {
                    return None;
                }
                inc_ref_bits(py, handle.name_bits);
                Some(handle.name_bits)
            }
            IoOperation::Mode => {
                let value = alloc_string(py, file_handle_mode(py, handle).as_bytes());
                (!value.is_null()).then(|| MoltObject::from_ptr(value).bits())
            }
            IoOperation::Encoding | IoOperation::Errors => {
                // `StringIO` inherits both from `_TextIOBase`, which has none.
                let value = handle.layer.as_ref().and_then(|layer| {
                    if operation == IoOperation::Encoding {
                        layer.encoding()
                    } else {
                        layer.errors()
                    }
                });
                let Some(value) = value else {
                    return Some(MoltObject::none().bits());
                };
                let value = alloc_string(py, value.as_bytes());
                (!value.is_null()).then(|| MoltObject::from_ptr(value).bits())
            }
            IoOperation::Newlines => {
                let seen = match (&handle.layer, &handle.backing) {
                    (Some(layer), _) => layer.newlines(),
                    (None, StreamBacking::Owned(state)) => {
                        match state.backend.lock().unwrap().as_ref()? {
                            MoltFileBackend::Text(text) => text.newlines,
                            MoltFileBackend::File(_) | MoltFileBackend::Memory(_) => return None,
                        }
                    }
                    _ => return None,
                };
                newlines_value(py, seen)
            }
            IoOperation::LineBuffering => {
                let answer = handle
                    .layer
                    .as_ref()
                    .is_some_and(|layer| layer.line_buffering());
                Some(MoltObject::from_bool(answer).bits())
            }
            IoOperation::WriteThrough => handle
                .layer
                .as_ref()
                .map(|layer| MoltObject::from_bool(layer.write_through()).bits()),
            IoOperation::Buffer => {
                handle.layer.as_ref()?;
                let value = handle.buffer_bits;
                if value == 0 {
                    return Some(MoltObject::none().bits());
                }
                inc_ref_bits(py, value);
                Some(value)
            }
            IoOperation::Closefd => Some(MoltObject::from_bool(handle.closefd).bits()),
            IoOperation::ChunkSize => handle
                .layer
                .as_ref()
                .map(|layer| int_bits_from_i64(py, layer.chunk_size() as i64)),
            IoOperation::Finalizing => Some(MoltObject::from_bool(handle.finalizing).bits()),
        }
    }
}

/// Initialize only the table's ordinary dictionary members before publication.
/// Later Python writes never alter operational file metadata in native backing.
pub(super) unsafe fn io_initialize_dictionary_members(py: &PyToken<'_>, object: *mut u8) -> bool {
    unsafe {
        let class = object_class_bits(object);
        for member in IO_MEMBERS.iter().filter(|member| member.dictionary) {
            if !member.owners.iter().any(|owner| {
                crate::object::class_layout::is_real_subtype(py, class, owner.bits(py))
            }) {
                continue;
            }
            let Some(value) = io_member_value(py, object, class, member.operation) else {
                if exception_pending(py) {
                    return false;
                }
                continue;
            };
            let _value = obj_from_bits(value)
                .as_ptr()
                .map(|__ptr| PtrDropGuard::new(py, __ptr));
            let Some(name) = member.name.owned_bits(py) else {
                return false;
            };
            let _name = PtrDropGuard::new(py, obj_from_bits(name).as_ptr().unwrap());
            let Some(dictionary) = crate::object::field_storage::materialize(py, object) else {
                return false;
            };
            let completed =
                dict_set_in_place(py, obj_from_bits(dictionary).as_ptr().unwrap(), name, value);
            if !completed {
                return false;
            }
        }
        true
    }
}

pub(crate) fn molt_io_member_get_attached_body(
    _py: &crate::PyToken<'_>,
    descriptor: u64,
    instance: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        unsafe {
            let Some(descriptor) = obj_from_bits(descriptor)
                .as_ptr()
                .filter(|&ptr| object_type_id(ptr) == crate::TYPE_ID_NATIVE_DESCRIPTOR)
            else {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member descriptor",
                );
            };
            let Some(object) = obj_from_bits(instance).as_ptr() else {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member receiver",
                );
            };
            let Some(NativeDescriptorSelector::Io(operation)) =
                native_descriptor_operation(descriptor)
            else {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member descriptor",
                );
            };
            let owner = native_descriptor_owner_bits(descriptor);
            let Some(getter) = obj_from_bits(native_descriptor_getter_bits(descriptor))
                .as_ptr()
                .filter(|&ptr| object_type_id(ptr) == TYPE_ID_FUNCTION)
            else {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member descriptor",
                );
            };
            if function_fn_ptr(getter) != fn_key!(molt_io_member_get) {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member descriptor",
                );
            }
            let actual = type_of_bits(py, instance);
            if !crate::object::class_layout::is_real_subtype(py, actual, owner) {
                return raise_exception::<_>(
                    py,
                    BuiltinExc::TypeError,
                    "invalid IO member receiver",
                );
            }
            if let Some(value) = io_member_value(py, object, owner, operation) {
                return value;
            }
            if exception_pending(py) {
                return MoltObject::none().bits();
            }
            let name = string_obj_to_owned(obj_from_bits(native_descriptor_name_bits(descriptor)))
                .unwrap_or_default();
            crate::builtins::attr::attr_error_with_obj(
                py,
                object_type_name(py, TypeNameForm::TpName100, instance),
                &name,
                instance,
            )
        }
    })
}

/// Write or, without a `value`, delete the member of a stream.
fn mutate_member(py: &PyToken<'_>, descriptor: u64, stream: u64, value: Option<u64>) -> u64 {
    let refuse = |kind, message: &str| raise_exception::<u64>(py, kind, message);
    let operation = obj_from_bits(descriptor)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) } == crate::TYPE_ID_NATIVE_DESCRIPTOR)
        .and_then(|ptr| {
            let owner = unsafe { native_descriptor_owner_bits(ptr) };
            let actual = type_of_bits(py, stream);
            unsafe { crate::object::class_layout::is_real_subtype(py, actual, owner) }
                .then(|| unsafe { native_descriptor_operation(ptr) })
                .flatten()
        });
    let Some(NativeDescriptorSelector::Io(operation)) = operation else {
        return refuse(BuiltinExc::TypeError, "invalid IO member descriptor");
    };
    let Some(pointer) = obj_from_bits(stream)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_FILE_HANDLE)
    else {
        return refuse(BuiltinExc::TypeError, "invalid IO member receiver");
    };
    let handle = || unsafe { &mut *file_handle_ptr(pointer) };
    match (operation, value) {
        (IoOperation::Finalizing, None) => {
            return refuse(BuiltinExc::TypeError, "can't delete numeric/char attribute");
        }
        (IoOperation::Finalizing, Some(value)) => match obj_from_bits(value).as_bool() {
            Some(value) => handle().finalizing = value,
            None => {
                return refuse(BuiltinExc::TypeError, "attribute value type must be bool");
            }
        },
        // From 3.13 a deletion does not look at the state of the stream.
        (IoOperation::ChunkSize, None)
            if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) =>
        {
            let class = object_type_name(py, TypeNameForm::TpName, stream);
            return refuse(
                BuiltinExc::AttributeError,
                &format!("attribute '_CHUNK_SIZE' of '{class}' objects cannot be deleted"),
            );
        }
        (IoOperation::ChunkSize, value) => {
            let class = Some(StreamClass::TextIOWrapper);
            if refuse_member(py, class, handle(), operation).is_some() {
                return MoltObject::none().bits();
            }
            let Some(value) = value else {
                return refuse(BuiltinExc::AttributeError, "cannot delete attribute");
            };
            // The conversion can run Python, so the stream is read after it.
            let Some(size) = raw_base::count(py, value) else {
                return MoltObject::none().bits();
            };
            if size <= 0 {
                return refuse(
                    BuiltinExc::ValueError,
                    "a strictly positive integer is required",
                );
            }
            if let Some(layer) = &mut handle().layer {
                layer.set_chunk_size(size as usize);
            }
        }
        _ => return refuse(BuiltinExc::AttributeError, "readonly attribute"),
    }
    MoltObject::none().bits()
}

pub(crate) extern "C" fn io_member_set(
    context: u64,
    descriptor: u64,
    stream: u64,
    value: u64,
) -> u64 {
    let attached = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        mutate_member(py, descriptor, stream, Some(value))
    })
}

pub(crate) extern "C" fn io_member_delete(context: u64, descriptor: u64, stream: u64) -> u64 {
    let attached = unsafe { crate::PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(attached, py, {
        mutate_member(py, descriptor, stream, None)
    })
}

include!("../../attached_exports_generated/builtins/io/attributes.rs");
