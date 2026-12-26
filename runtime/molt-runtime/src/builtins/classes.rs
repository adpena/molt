use crate::BuiltinExc;
use crate::RuntimeName;
use crate::{GilGuard, PyToken};
use std::sync::atomic::{AtomicU8, Ordering as AtomicOrdering};
use std::sync::{Mutex, TryLockError};

use molt_codegen_abi::{
    BuiltinClassAnchorPhase, BuiltinClassAnchorStep, BuiltinTypeTag, FrameObjectTail,
};
use molt_obj_model::MoltObject;

use crate::object::ops_sys::runtime_target_minor;
use crate::object::{
    ClassEdgeOwnership, object_clear_class_edge_unpublished, object_init_class_edge_unpublished,
};
use crate::{
    RuntimeState, TYPE_ID_BYTEARRAY, TYPE_ID_BYTES, TYPE_ID_CLASSMETHOD, TYPE_ID_COMPLEX,
    TYPE_ID_DICT, TYPE_ID_FILE_HANDLE, TYPE_ID_FROZENSET, TYPE_ID_LIST, TYPE_ID_MODULE,
    TYPE_ID_PROPERTY, TYPE_ID_SET, TYPE_ID_STATICMETHOD, TYPE_ID_STRING, TYPE_ID_TUPLE,
    TYPE_ID_TYPE, TYPE_ID_WEAKREF, alloc_class_obj, alloc_string, alloc_tuple,
    class_bump_layout_version, class_dict_bits, dec_ref_bits, dict_set_in_place, inc_ref_bits,
    molt_class_set_base_attached_body, obj_from_bits, object_type_id, raise_exception,
    runtime_state, runtime_state_for_gil, string_obj_to_owned,
};

static BUILTIN_CLASSES_INIT_LOCK: Mutex<()> = Mutex::new(());

pub(in crate::builtins) struct BuiltinClassAnchorLifecycle(AtomicU8);

impl BuiltinClassAnchorLifecycle {
    fn published() -> Self {
        Self(AtomicU8::new(BuiltinClassAnchorPhase::Published.code()))
    }

    fn transition(&self, step: BuiltinClassAnchorStep) {
        let (expected, next) = step.phases();
        let observed = self
            .0
            .compare_exchange(
                expected.code(),
                next.code(),
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            )
            .unwrap_or_else(|actual| {
                panic!(
                    "builtin class anchor {} requires phase {expected:?}; observed raw phase {actual}",
                    step.description(),
                )
            });
        debug_assert_eq!(observed, expected.code());
    }
}

pub(crate) struct BuiltinClasses {
    pub(in crate::builtins) anchor_lifecycle: BuiltinClassAnchorLifecycle,
    pub(crate) object: u64,
    pub(crate) type_obj: u64,
    pub(crate) none_type: u64,
    pub(crate) not_implemented_type: u64,
    pub(crate) ellipsis_type: u64,
    pub(crate) encoding_map: u64,
    pub(crate) base_exception: u64,
    pub(crate) exception: u64,
    pub(crate) base_exception_group: u64,
    pub(crate) exception_group: u64,
    pub(crate) int: u64,
    pub(crate) float: u64,
    pub(crate) complex: u64,
    pub(crate) bool: u64,
    pub(crate) str: u64,
    pub(crate) bytes: u64,
    pub(crate) bytearray: u64,
    pub(crate) list: u64,
    pub(crate) tuple: u64,
    pub(crate) dict: u64,
    pub(crate) dict_keys: u64,
    pub(crate) dict_items: u64,
    pub(crate) dict_values: u64,
    pub(crate) set: u64,
    pub(crate) frozenset: u64,
    pub(crate) frozendict: u64,
    pub(crate) range: u64,
    pub(crate) slice: u64,
    pub(crate) memoryview: u64,
    pub(crate) io_base: u64,
    pub(crate) raw_io_base: u64,
    pub(crate) buffered_io_base: u64,
    pub(crate) text_io_base: u64,
    pub(crate) file: u64,
    pub(crate) file_io: u64,
    pub(crate) buffered_reader: u64,
    pub(crate) buffered_writer: u64,
    pub(crate) buffered_random: u64,
    pub(crate) text_io_wrapper: u64,
    pub(crate) bytes_io: u64,
    pub(crate) string_io: u64,
    pub(crate) function: u64,
    pub(crate) coroutine: u64,
    pub(crate) coroutine_wrapper: u64,
    pub(crate) generator: u64,
    pub(crate) async_generator: u64,
    pub(crate) async_generator_asend: u64,
    pub(crate) async_generator_athrow: u64,
    pub(crate) iterator: u64,
    pub(crate) callable_iterator: u64,
    pub(crate) bytes_iterator: u64,
    pub(crate) bytearray_iterator: u64,
    pub(crate) dict_keyiterator: u64,
    pub(crate) dict_valueiterator: u64,
    pub(crate) dict_itemiterator: u64,
    pub(crate) dict_reversekeyiterator: u64,
    pub(crate) dict_reversevalueiterator: u64,
    pub(crate) dict_reverseitemiterator: u64,
    pub(crate) list_iterator: u64,
    pub(crate) list_reverseiterator: u64,
    pub(crate) generic_alias_iterator: u64,
    pub(crate) range_iterator: u64,
    pub(crate) longrange_iterator: u64,
    pub(crate) set_iterator: u64,
    pub(crate) str_iterator: u64,
    pub(crate) str_ascii_iterator: u64,
    pub(crate) tuple_iterator: u64,
    pub(crate) enumerate: u64,
    pub(crate) reversed: u64,
    pub(crate) zip: u64,
    pub(crate) map: u64,
    pub(crate) filter: u64,
    pub(crate) builtin_function_or_method: u64,
    pub(crate) builtin_method: u64,
    pub(crate) method_descriptor: u64,
    pub(crate) wrapper_descriptor: u64,
    pub(crate) classmethod_descriptor: u64,
    pub(crate) method_wrapper: u64,
    pub(crate) code: u64,
    pub(crate) frame: u64,
    pub(crate) traceback: u64,
    pub(crate) module: u64,
    pub(crate) super_type: u64,
    pub(crate) classmethod: u64,
    pub(crate) staticmethod: u64,
    pub(crate) property: u64,
    pub(crate) lazy_import: u64,
    pub(crate) generic_alias: u64,
    pub(crate) union_type: u64,
    pub(crate) reference_type: u64,
    pub(crate) proxy_type: u64,
    pub(crate) callable_proxy_type: u64,
}

impl BuiltinClasses {
    /// The closed native-function class family shares metadata and binding
    /// semantics; CMethod keeps its distinct concrete ABI/Python type.
    pub(crate) fn is_builtin_callable_class(&self, class_bits: u64) -> bool {
        class_bits == self.builtin_function_or_method || class_bits == self.builtin_method
    }

    pub(crate) fn is_native_callable_class(&self, class_bits: u64) -> bool {
        self.is_builtin_callable_class(class_bits)
            || class_bits == self.method_descriptor
            || class_bits == self.wrapper_descriptor
            || class_bits == self.classmethod_descriptor
            || class_bits == self.method_wrapper
    }

    /// Native awaitable adapters own a poll payload that no class allocation
    /// can supply, so their classes are not constructible from Python.
    pub(crate) fn is_poll_adapter_class(&self, class_bits: u64) -> bool {
        class_bits == self.coroutine_wrapper
            || class_bits == self.async_generator_asend
            || class_bits == self.async_generator_athrow
    }

    pub(crate) fn is_weak_proxy_class(&self, class: u64) -> bool {
        class == self.proxy_type || class == self.callable_proxy_type
    }

    pub(crate) fn anchors(&self) -> [u64; 92] {
        [
            self.object,
            self.type_obj,
            self.none_type,
            self.not_implemented_type,
            self.ellipsis_type,
            self.encoding_map,
            self.base_exception,
            self.exception,
            self.base_exception_group,
            self.exception_group,
            self.int,
            self.float,
            self.complex,
            self.bool,
            self.str,
            self.bytes,
            self.bytearray,
            self.list,
            self.tuple,
            self.dict,
            self.dict_keys,
            self.dict_items,
            self.dict_values,
            self.set,
            self.frozenset,
            self.frozendict,
            self.range,
            self.slice,
            self.memoryview,
            self.io_base,
            self.raw_io_base,
            self.buffered_io_base,
            self.text_io_base,
            self.file,
            self.file_io,
            self.buffered_reader,
            self.buffered_writer,
            self.buffered_random,
            self.text_io_wrapper,
            self.bytes_io,
            self.string_io,
            self.function,
            self.coroutine,
            self.coroutine_wrapper,
            self.generator,
            self.async_generator,
            self.async_generator_asend,
            self.async_generator_athrow,
            self.iterator,
            self.callable_iterator,
            self.bytes_iterator,
            self.bytearray_iterator,
            self.dict_keyiterator,
            self.dict_valueiterator,
            self.dict_itemiterator,
            self.dict_reversekeyiterator,
            self.dict_reversevalueiterator,
            self.dict_reverseitemiterator,
            self.list_iterator,
            self.list_reverseiterator,
            self.generic_alias_iterator,
            self.range_iterator,
            self.longrange_iterator,
            self.set_iterator,
            self.str_iterator,
            self.str_ascii_iterator,
            self.tuple_iterator,
            self.enumerate,
            self.reversed,
            self.zip,
            self.map,
            self.filter,
            self.builtin_function_or_method,
            self.builtin_method,
            self.method_descriptor,
            self.wrapper_descriptor,
            self.classmethod_descriptor,
            self.method_wrapper,
            self.code,
            self.frame,
            self.traceback,
            self.module,
            self.super_type,
            self.classmethod,
            self.staticmethod,
            self.property,
            self.lazy_import,
            self.generic_alias,
            self.union_type,
            self.reference_type,
            self.proxy_type,
            self.callable_proxy_type,
        ]
    }

    fn dec_ref_all(&self, _py: &PyToken<'_>) {
        crate::gil_assert();
        self.assert_anchor_family_live("terminal release");
        self.anchor_lifecycle
            .transition(BuiltinClassAnchorStep::BeginRelease);
        for bits in self.anchors() {
            dec_ref_bits(_py, bits);
        }
        self.anchor_lifecycle
            .transition(BuiltinClassAnchorStep::CompleteRelease);
    }

    fn assert_anchor_family_live(&self, operation: &str) {
        for (index, bits) in self.anchors().into_iter().enumerate() {
            assert_builtin_class_anchor_live(index, bits, operation);
        }
    }
}

fn assert_builtin_class_anchor_live(index: usize, bits: u64, operation: &str) {
    let ptr = obj_from_bits(bits).as_ptr().unwrap_or_else(|| {
        panic!("builtin class anchor {index} is not a heap pointer during {operation}")
    });
    // The provenance registry behind `resolve_ptr` deliberately does not exist
    // in release builds. TYPE_ID_TYPE is cycle-capable, however, so every live
    // builtin class is present in the shipped GC registry until deallocation.
    // Query that opaque-key authority before dereferencing the header: a stale
    // pointer becomes a deterministic registry miss instead of a release-only
    // use-after-free in this diagnostic.
    assert!(
        unsafe { crate::object::gc::gc_is_tracked(ptr) },
        "builtin class anchor {index} was released before {operation}"
    );
    assert_eq!(
        unsafe { object_type_id(ptr) },
        TYPE_ID_TYPE,
        "builtin class anchor {index} changed heap type before {operation}"
    );
    assert_ne!(
        unsafe { (*crate::header_from_obj_ptr(ptr)).ref_count_snapshot() },
        0,
        "builtin class anchor {index} lost every owner before {operation}"
    );
}

fn make_builtin_class(_py: &PyToken<'_>, name: &str) -> u64 {
    let name_ptr = alloc_string(_py, name.as_bytes());
    if name_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let name_bits = MoltObject::from_ptr(name_ptr).bits();
    let class_ptr = alloc_class_obj(_py, name_bits);
    dec_ref_bits(_py, name_bits);
    if class_ptr.is_null() {
        return MoltObject::none().bits();
    }
    MoltObject::from_ptr(class_ptr).bits()
}

fn set_class_attr_text(
    py: &PyToken<'_>,
    class_bits: u64,
    name: crate::NameId,
    value: Option<&str>,
) -> Option<()> {
    let class_ptr = obj_from_bits(class_bits).as_ptr()?;
    if unsafe { object_type_id(class_ptr) } != TYPE_ID_TYPE {
        return None;
    }
    let dict_ptr = obj_from_bits(unsafe { class_dict_bits(class_ptr) }).as_ptr()?;
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        return None;
    }
    let name_bits = name.owned_bits(py)?;
    let value_bits = if let Some(value) = value {
        let ptr = alloc_string(py, value.as_bytes());
        if ptr.is_null() {
            dec_ref_bits(py, name_bits);
            return None;
        }
        MoltObject::from_ptr(ptr).bits()
    } else {
        MoltObject::none().bits()
    };
    let stored = unsafe { dict_set_in_place(py, dict_ptr, name_bits, value_bits) };
    dec_ref_bits(py, name_bits);
    if value.is_some() {
        dec_ref_bits(py, value_bits);
    }
    stored.then_some(())
}

fn init_scalar_subclass_layout(
    class_bits: u64,
    declaration: crate::object::class_storage::ClassDeclaration,
) {
    let class = obj_from_bits(class_bits)
        .as_ptr()
        .expect("validated scalar class");
    unsafe {
        use crate::object::class_storage::{ClassDeclaration, class_declare};
        class_declare(class, declaration);
        class_declare(class, ClassDeclaration::NativeState);
    }
}

/// A frame object keeps its binding source in a typed payload word ahead of
/// its managed `__dict__` (`builtins/frames/locals_proxy.rs`).
fn init_frame_layout(_py: &PyToken<'_>, frame_bits: u64) -> Option<()> {
    let frame_ptr = obj_from_bits(frame_bits).as_ptr()?;
    if unsafe { object_type_id(frame_ptr) } != TYPE_ID_TYPE {
        return None;
    }
    let dict_ptr = obj_from_bits(unsafe { class_dict_bits(frame_ptr) }).as_ptr()?;
    if unsafe { object_type_id(dict_ptr) } != TYPE_ID_DICT {
        return None;
    }
    let layout_name_bits = crate::NameId::DunderMoltLayoutSize.bits(_py);
    if layout_name_bits == 0 {
        return None;
    }
    unsafe {
        if !dict_set_in_place(
            _py,
            dict_ptr,
            layout_name_bits,
            MoltObject::from_int(FrameObjectTail::INSTANCE_BYTES as i64).bits(),
        ) {
            return None;
        }
        class_bump_layout_version(frame_ptr);
        let shaped = crate::object::class_set_instance_shape_id(
            frame_ptr,
            crate::object::ObjectShapeId::TypesFrame,
        );
        assert!(shaped, "frame class shape selected twice");
    }
    Some(())
}

/// The name and the module of the class of `int | str` on target `3.minor`.
pub(crate) fn union_type_names(minor: i64) -> (crate::NameId, crate::NameId) {
    if minor >= 14 {
        (crate::NameId::Union, crate::NameId::Typing)
    } else {
        (crate::NameId::UnionType, crate::NameId::PublicTypes)
    }
}

fn release_failed_builtin_classes(_py: &PyToken<'_>, classes: &[u64]) {
    unsafe {
        // Break every unpublished class edge first, including type's self
        // edge, so the subsequent external-reference release can terminate.
        for &bits in classes {
            if let Some(ptr) = obj_from_bits(bits).as_ptr()
                && !object_clear_class_edge_unpublished(_py, ptr)
            {
                panic!("failed to clear an unpublished builtin class edge during rollback");
            }
        }
    }
    for &bits in classes {
        if obj_from_bits(bits).as_ptr().is_some() {
            dec_ref_bits(_py, bits);
        }
    }
}

fn build_builtin_classes(_py: &PyToken<'_>) -> Option<BuiltinClasses> {
    let object = make_builtin_class(_py, "object");
    let type_obj = make_builtin_class(_py, "type");
    let none_type = make_builtin_class(_py, "NoneType");
    let not_implemented_type = make_builtin_class(_py, "NotImplementedType");
    let ellipsis_type = make_builtin_class(_py, "ellipsis");
    let encoding_map = make_builtin_class(_py, "EncodingMap");
    let base_exception = make_builtin_class(_py, "BaseException");
    let exception = make_builtin_class(_py, "Exception");
    let base_exception_group = make_builtin_class(_py, "BaseExceptionGroup");
    let exception_group = make_builtin_class(_py, "ExceptionGroup");
    let int = make_builtin_class(_py, "int");
    let float = make_builtin_class(_py, "float");
    let complex = make_builtin_class(_py, "complex");
    let bool = make_builtin_class(_py, "bool");
    let str = make_builtin_class(_py, "str");
    let bytes = make_builtin_class(_py, "bytes");
    let bytearray = make_builtin_class(_py, "bytearray");
    let list = make_builtin_class(_py, "list");
    let tuple = make_builtin_class(_py, "tuple");
    let dict = make_builtin_class(_py, "dict");
    let dict_keys = make_builtin_class(_py, "dict_keys");
    let dict_items = make_builtin_class(_py, "dict_items");
    let dict_values = make_builtin_class(_py, "dict_values");
    let set = make_builtin_class(_py, "set");
    let frozenset = make_builtin_class(_py, "frozenset");
    let frozendict = make_builtin_class(_py, FROZENDICT_NAME);
    let range = make_builtin_class(_py, "range");
    let slice = make_builtin_class(_py, "slice");
    let memoryview = make_builtin_class(_py, "memoryview");
    let io_base = make_builtin_class(_py, "_IOBase");
    let raw_io_base = make_builtin_class(_py, "_RawIOBase");
    let buffered_io_base = make_builtin_class(_py, "_BufferedIOBase");
    let text_io_base = make_builtin_class(_py, "_TextIOBase");
    let file = make_builtin_class(_py, "file");
    let file_io = make_builtin_class(_py, "FileIO");
    let buffered_reader = make_builtin_class(_py, "BufferedReader");
    let buffered_writer = make_builtin_class(_py, "BufferedWriter");
    let buffered_random = make_builtin_class(_py, "BufferedRandom");
    let text_io_wrapper = make_builtin_class(_py, "TextIOWrapper");
    let bytes_io = make_builtin_class(_py, "BytesIO");
    let string_io = make_builtin_class(_py, "StringIO");
    let function = make_builtin_class(_py, "function");
    let coroutine = make_builtin_class(_py, "coroutine");
    let coroutine_wrapper = make_builtin_class(_py, "coroutine_wrapper");
    let generator = make_builtin_class(_py, "generator");
    let async_generator = make_builtin_class(_py, "async_generator");
    let async_generator_asend = make_builtin_class(_py, "async_generator_asend");
    let async_generator_athrow = make_builtin_class(_py, "async_generator_athrow");
    let iterator = make_builtin_class(_py, "iterator");
    let callable_iterator = make_builtin_class(_py, "callable_iterator");
    let bytes_iterator = make_builtin_class(_py, "bytes_iterator");
    let bytearray_iterator = make_builtin_class(_py, "bytearray_iterator");
    let dict_keyiterator = make_builtin_class(_py, "dict_keyiterator");
    let dict_valueiterator = make_builtin_class(_py, "dict_valueiterator");
    let dict_itemiterator = make_builtin_class(_py, "dict_itemiterator");
    let dict_reversekeyiterator = make_builtin_class(_py, "dict_reversekeyiterator");
    let dict_reversevalueiterator = make_builtin_class(_py, "dict_reversevalueiterator");
    let dict_reverseitemiterator = make_builtin_class(_py, "dict_reverseitemiterator");
    let list_iterator = make_builtin_class(_py, "list_iterator");
    let list_reverseiterator = make_builtin_class(_py, "list_reverseiterator");
    let generic_alias_iterator = make_builtin_class(_py, "generic_alias_iterator");
    let range_iterator = make_builtin_class(_py, "range_iterator");
    let longrange_iterator = make_builtin_class(_py, "longrange_iterator");
    let set_iterator = make_builtin_class(_py, "set_iterator");
    let str_iterator = make_builtin_class(_py, "str_iterator");
    let str_ascii_iterator = make_builtin_class(_py, "str_ascii_iterator");
    let tuple_iterator = make_builtin_class(_py, "tuple_iterator");
    let enumerate = make_builtin_class(_py, "enumerate");
    let reversed = make_builtin_class(_py, "reversed");
    let zip = make_builtin_class(_py, "zip");
    let map = make_builtin_class(_py, "map");
    let filter = make_builtin_class(_py, "filter");
    let builtin_function_or_method = make_builtin_class(_py, "builtin_function_or_method");
    let builtin_method = make_builtin_class(_py, "builtin_method");
    let method_descriptor = make_builtin_class(_py, "method_descriptor");
    let wrapper_descriptor = make_builtin_class(_py, "wrapper_descriptor");
    let classmethod_descriptor = make_builtin_class(_py, "classmethod_descriptor");
    let method_wrapper = make_builtin_class(_py, "method-wrapper");
    let code = make_builtin_class(_py, "code");
    let frame = make_builtin_class(_py, "frame");
    let traceback = make_builtin_class(_py, "traceback");
    let module = make_builtin_class(_py, "module");
    let super_type = make_builtin_class(_py, "super");
    let classmethod = make_builtin_class(_py, "classmethod");
    let staticmethod = make_builtin_class(_py, "staticmethod");
    let property = make_builtin_class(_py, "property");
    let lazy_import = make_builtin_class(_py, "lazy_import");
    let generic_alias = make_builtin_class(_py, "GenericAlias");
    let (union_name, union_module) = union_type_names(runtime_target_minor(_py));
    let union_type = make_builtin_class(_py, union_name.as_str());
    let reference_type = make_builtin_class(_py, "ReferenceType");

    let proxy_type = make_builtin_class(_py, "ProxyType");
    let callable_proxy_type = make_builtin_class(_py, "CallableProxyType");
    let all_classes = [
        object,
        type_obj,
        none_type,
        not_implemented_type,
        ellipsis_type,
        encoding_map,
        base_exception,
        exception,
        base_exception_group,
        exception_group,
        int,
        float,
        complex,
        bool,
        str,
        bytes,
        bytearray,
        list,
        tuple,
        dict,
        dict_keys,
        dict_items,
        dict_values,
        set,
        frozenset,
        frozendict,
        range,
        slice,
        memoryview,
        io_base,
        raw_io_base,
        buffered_io_base,
        text_io_base,
        file,
        file_io,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
        function,
        coroutine,
        coroutine_wrapper,
        generator,
        async_generator,
        async_generator_asend,
        async_generator_athrow,
        iterator,
        callable_iterator,
        bytes_iterator,
        bytearray_iterator,
        dict_keyiterator,
        dict_valueiterator,
        dict_itemiterator,
        dict_reversekeyiterator,
        dict_reversevalueiterator,
        dict_reverseitemiterator,
        list_iterator,
        list_reverseiterator,
        generic_alias_iterator,
        range_iterator,
        longrange_iterator,
        set_iterator,
        str_iterator,
        str_ascii_iterator,
        tuple_iterator,
        enumerate,
        reversed,
        zip,
        map,
        filter,
        builtin_function_or_method,
        builtin_method,
        method_descriptor,
        wrapper_descriptor,
        classmethod_descriptor,
        method_wrapper,
        code,
        frame,
        traceback,
        module,
        super_type,
        classmethod,
        staticmethod,
        property,
        lazy_import,
        generic_alias,
        union_type,
        reference_type,
        proxy_type,
        callable_proxy_type,
    ];
    let valid = all_classes.iter().all(|&bits| {
        obj_from_bits(bits)
            .as_ptr()
            .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_TYPE })
    });
    if !valid {
        release_failed_builtin_classes(_py, &all_classes);
        return None;
    }
    unsafe {
        for &bits in &all_classes {
            let ptr = obj_from_bits(bits)
                .as_ptr()
                .expect("validated builtin class pointer");
            if !object_init_class_edge_unpublished(_py, ptr, type_obj, ClassEdgeOwnership::Owned) {
                release_failed_builtin_classes(_py, &all_classes);
                return None;
            }
        }
        let group_ptr = obj_from_bits(base_exception_group)
            .as_ptr()
            .expect("validated BaseExceptionGroup class pointer");
        let rooted = crate::object::class_set_exception_layout_root(
            group_ptr,
            molt_obj_model::ExceptionLayoutRoot::BaseExceptionGroup,
        );
        assert!(rooted, "exception group class layout selected twice");
    }

    // CPython native baseline facts are attached to these construction handles.
    // They never come from __name__, mutable namespaces, or a hot-path registry.
    // Sources: v3.12.13 PyType_Type, BaseException, native type initializers and
    // the datamodel variable-size rule (int, bytes, tuple).
    unsafe {
        use crate::object::class_storage::{ClassDeclaration, class_declare};
        for &bits in &all_classes {
            class_declare(
                obj_from_bits(bits).as_ptr().unwrap(),
                ClassDeclaration::NativeSlotLayout,
            );
        }
        // CPython's native type initializers distinguish all sequence and
        // mapping slots even when they publish the same Python method name.
        // Declare on construction handles, never names or payload shapes.
        use molt_cpython_abi::hooks::NativeProtocolSlot as P;
        for (kinds, protocols) in [
            (
                &[str, bytes, tuple][..],
                &[
                    P::SequenceLength,
                    P::SequenceConcat,
                    P::SequenceRepeat,
                    P::SequenceItem,
                    P::SequenceContains,
                    P::MappingLength,
                    P::MappingSubscript,
                ][..],
            ),
            (
                &[bytearray, list][..],
                &[
                    P::SequenceLength,
                    P::SequenceConcat,
                    P::SequenceRepeat,
                    P::SequenceItem,
                    P::SequenceAssignItem,
                    P::SequenceContains,
                    P::SequenceInPlaceConcat,
                    P::SequenceInPlaceRepeat,
                    P::MappingLength,
                    P::MappingSubscript,
                    P::MappingAssignSubscript,
                ][..],
            ),
            (
                &[proxy_type, callable_proxy_type][..],
                &[
                    P::SequenceLength,
                    P::SequenceContains,
                    P::MappingLength,
                    P::MappingSubscript,
                    P::MappingAssignSubscript,
                ][..],
            ),
            (
                &[range][..],
                &[
                    P::SequenceLength,
                    P::SequenceItem,
                    P::SequenceContains,
                    P::MappingLength,
                    P::MappingSubscript,
                ][..],
            ),
            (
                &[memoryview][..],
                &[
                    P::SequenceLength,
                    P::SequenceItem,
                    P::MappingLength,
                    P::MappingSubscript,
                    P::MappingAssignSubscript,
                ][..],
            ),
            (
                &[dict][..],
                &[
                    P::SequenceContains,
                    P::MappingLength,
                    P::MappingSubscript,
                    P::MappingAssignSubscript,
                ][..],
            ),
            (
                &[frozendict][..],
                &[P::SequenceContains, P::MappingLength, P::MappingSubscript][..],
            ),
            (
                &[set, frozenset, dict_keys, dict_items][..],
                &[P::SequenceLength, P::SequenceContains][..],
            ),
            (&[dict_values][..], &[P::SequenceLength][..]),
            (&[generic_alias, union_type][..], &[P::MappingSubscript][..]),
        ] {
            for &bits in kinds {
                crate::object::class_storage::class_declare_native_protocols(
                    obj_from_bits(bits).as_ptr().unwrap(),
                    protocols,
                );
            }
        }
        for bits in [
            type_obj,
            int,
            bytes,
            tuple,
            code,
            memoryview,
            generator,
            coroutine,
            async_generator,
        ] {
            class_declare(
                obj_from_bits(bits).as_ptr().unwrap(),
                ClassDeclaration::VariableSizedInstance,
            );
        }
        for bits in [
            type_obj,
            base_exception,
            module,
            function,
            classmethod,
            staticmethod,
            io_base,
        ] {
            class_declare(
                obj_from_bits(bits).as_ptr().unwrap(),
                ClassDeclaration::InstanceDictionary,
            );
        }
        // Each exact native kind consumes the generated heap weakref baseline
        // once, at construction. Registration never reclassifies by heap kind.
        for (bits, kind) in [
            (type_obj, crate::TYPE_ID_TYPE),
            (module, crate::TYPE_ID_MODULE),
            (function, crate::TYPE_ID_FUNCTION),
            (builtin_function_or_method, crate::TYPE_ID_FUNCTION),
            (generator, crate::TYPE_ID_GENERATOR),
            (coroutine, crate::TYPE_ID_GENERATOR),
            (async_generator, crate::TYPE_ID_ASYNC_GENERATOR),
            (code, crate::TYPE_ID_CODE),
            (set, crate::TYPE_ID_SET),
            (frozenset, crate::TYPE_ID_FROZENSET),
            (frozendict, crate::TYPE_ID_FROZENDICT),
            (memoryview, crate::TYPE_ID_MEMORYVIEW),
            (lazy_import, crate::TYPE_ID_LAZY_IMPORT),
            (generic_alias, crate::TYPE_ID_GENERIC_ALIAS),
        ] {
            crate::object::class_storage::class_declare_native_slots(
                obj_from_bits(bits).as_ptr().unwrap(),
                crate::object::class_storage::ClassSlotPolicy::native(kind),
            );
        }
        // IOBase has a native weak-list member; its portable generic object
        // shape does not itself introduce weakref support.
        class_declare(
            obj_from_bits(io_base).as_ptr().unwrap(),
            ClassDeclaration::InstanceWeakrefs,
        );
    }

    // These constructors own payload not represented by the native-kind,
    // object-shape or exception-root discriminator. Neutral hierarchy nodes
    // (notably Exception and IO protocol bases) inherit their owner's layout.
    for bits in [
        type_obj,
        base_exception,
        complex,
        str,
        bytes,
        bytearray,
        tuple,
        set,
        frozenset,
        frozendict,
        range,
        slice,
        memoryview,
        file,
        file_io,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
        function,
        coroutine,
        generator,
        async_generator,
        iterator,
        callable_iterator,
        bytes_iterator,
        bytearray_iterator,
        dict_keyiterator,
        dict_valueiterator,
        dict_itemiterator,
        dict_reversekeyiterator,
        dict_reversevalueiterator,
        dict_reverseitemiterator,
        list_iterator,
        list_reverseiterator,
        generic_alias_iterator,
        range_iterator,
        longrange_iterator,
        set_iterator,
        str_iterator,
        str_ascii_iterator,
        tuple_iterator,
        enumerate,
        reversed,
        zip,
        map,
        filter,
        builtin_function_or_method,
        method_descriptor,
        wrapper_descriptor,
        classmethod_descriptor,
        method_wrapper,
        code,
        traceback,
        super_type,
        lazy_import,
        generic_alias,
        union_type,
        dict_keys,
        dict_items,
        dict_values,
    ] {
        let class = obj_from_bits(bits)
            .as_ptr()
            .expect("validated intrinsic class");
        unsafe {
            use crate::object::class_storage::{ClassDeclaration, class_declare};
            class_declare(class, ClassDeclaration::IntrinsicLayout);
            class_declare(class, ClassDeclaration::NativeState);
        }
    }
    // Native state that the storage of a plain object holds.
    for bits in [
        io_base,
        encoding_map,
        coroutine_wrapper,
        async_generator_asend,
        async_generator_athrow,
        builtin_method,
    ] {
        use crate::object::class_storage::{ClassDeclaration, class_declare};
        let class = obj_from_bits(bits).as_ptr().expect("validated class");
        unsafe { class_declare(class, ClassDeclaration::NativeState) };
    }

    let _ = molt_class_set_base_attached_body(_py, object, MoltObject::none().bits());
    let _ = molt_class_set_base_attached_body(_py, type_obj, object);
    let _ = molt_class_set_base_attached_body(_py, none_type, object);
    let _ = molt_class_set_base_attached_body(_py, not_implemented_type, object);
    let _ = molt_class_set_base_attached_body(_py, ellipsis_type, object);
    let _ = molt_class_set_base_attached_body(_py, encoding_map, object);
    let _ = molt_class_set_base_attached_body(_py, base_exception, object);
    let _ = molt_class_set_base_attached_body(_py, exception, base_exception);
    let _ = molt_class_set_base_attached_body(_py, base_exception_group, base_exception);
    let exception_group_bases = alloc_tuple(_py, &[base_exception_group, exception]);
    if !exception_group_bases.is_null() {
        let bases_bits = MoltObject::from_ptr(exception_group_bases).bits();
        let _ = molt_class_set_base_attached_body(_py, exception_group, bases_bits);
        dec_ref_bits(_py, bases_bits);
    }
    let _ = molt_class_set_base_attached_body(_py, int, object);
    let _ = molt_class_set_base_attached_body(_py, float, object);
    let _ = molt_class_set_base_attached_body(_py, complex, object);
    let _ = molt_class_set_base_attached_body(_py, bool, int);
    init_scalar_subclass_layout(
        int,
        crate::object::class_storage::ClassDeclaration::IntValue,
    );
    init_scalar_subclass_layout(
        float,
        crate::object::class_storage::ClassDeclaration::FloatValue,
    );
    let _ = molt_class_set_base_attached_body(_py, str, object);
    let _ = molt_class_set_base_attached_body(_py, bytes, object);
    let _ = molt_class_set_base_attached_body(_py, bytearray, object);
    let _ = molt_class_set_base_attached_body(_py, list, object);
    let _ = molt_class_set_base_attached_body(_py, tuple, object);
    let _ = molt_class_set_base_attached_body(_py, dict, object);
    if let Some(dict_class_ptr) = obj_from_bits(dict).as_ptr() {
        let shaped = unsafe {
            crate::object::class_set_instance_shape_id(
                dict_class_ptr,
                crate::object::ObjectShapeId::DictSubclass,
            )
        };
        assert!(shaped, "dict class shape selected twice");
    }
    let _ = molt_class_set_base_attached_body(_py, dict_keys, object);
    let _ = molt_class_set_base_attached_body(_py, dict_items, object);
    let _ = molt_class_set_base_attached_body(_py, dict_values, object);
    let _ = molt_class_set_base_attached_body(_py, set, object);
    let _ = molt_class_set_base_attached_body(_py, frozenset, object);
    let _ = molt_class_set_base_attached_body(_py, frozendict, object);
    let _ = molt_class_set_base_attached_body(_py, range, object);
    let _ = molt_class_set_base_attached_body(_py, slice, object);
    let _ = molt_class_set_base_attached_body(_py, memoryview, object);
    let _ = molt_class_set_base_attached_body(_py, io_base, object);
    let _ = molt_class_set_base_attached_body(_py, raw_io_base, io_base);
    let _ = molt_class_set_base_attached_body(_py, buffered_io_base, io_base);
    let _ = molt_class_set_base_attached_body(_py, text_io_base, io_base);
    let _ = molt_class_set_base_attached_body(_py, file, io_base);
    let _ = molt_class_set_base_attached_body(_py, file_io, raw_io_base);
    let _ = molt_class_set_base_attached_body(_py, buffered_reader, buffered_io_base);
    let _ = molt_class_set_base_attached_body(_py, buffered_writer, buffered_io_base);
    let _ = molt_class_set_base_attached_body(_py, buffered_random, buffered_io_base);
    let _ = molt_class_set_base_attached_body(_py, text_io_wrapper, text_io_base);
    let _ = molt_class_set_base_attached_body(_py, bytes_io, buffered_io_base);
    let _ = molt_class_set_base_attached_body(_py, string_io, text_io_base);
    let _ = molt_class_set_base_attached_body(_py, function, object);
    let _ = molt_class_set_base_attached_body(_py, coroutine, object);
    let _ = molt_class_set_base_attached_body(_py, coroutine_wrapper, object);
    let _ = molt_class_set_base_attached_body(_py, generator, object);
    let _ = molt_class_set_base_attached_body(_py, async_generator, object);
    let _ = molt_class_set_base_attached_body(_py, async_generator_asend, object);
    let _ = molt_class_set_base_attached_body(_py, async_generator_athrow, object);
    let _ = molt_class_set_base_attached_body(_py, iterator, object);
    let _ = molt_class_set_base_attached_body(_py, callable_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, bytes_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, bytearray_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_keyiterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_valueiterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_itemiterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_reversekeyiterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_reversevalueiterator, object);
    let _ = molt_class_set_base_attached_body(_py, dict_reverseitemiterator, object);
    let _ = molt_class_set_base_attached_body(_py, list_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, list_reverseiterator, object);
    let _ = molt_class_set_base_attached_body(_py, generic_alias_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, range_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, longrange_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, set_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, str_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, str_ascii_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, tuple_iterator, object);
    let _ = molt_class_set_base_attached_body(_py, enumerate, object);
    let _ = molt_class_set_base_attached_body(_py, reversed, object);
    let _ = molt_class_set_base_attached_body(_py, zip, object);
    let _ = molt_class_set_base_attached_body(_py, map, object);
    let _ = molt_class_set_base_attached_body(_py, filter, object);
    let _ = molt_class_set_base_attached_body(_py, builtin_function_or_method, object);
    let _ = molt_class_set_base_attached_body(_py, builtin_method, builtin_function_or_method);
    let _ = molt_class_set_base_attached_body(_py, method_descriptor, object);
    let _ = molt_class_set_base_attached_body(_py, wrapper_descriptor, object);
    let _ = molt_class_set_base_attached_body(_py, classmethod_descriptor, object);
    let _ = molt_class_set_base_attached_body(_py, method_wrapper, object);
    let _ = molt_class_set_base_attached_body(_py, code, object);
    let _ = molt_class_set_base_attached_body(_py, frame, object);
    if init_frame_layout(_py, frame).is_none() {
        release_failed_builtin_classes(_py, &all_classes);
        return None;
    }
    let _ = molt_class_set_base_attached_body(_py, traceback, object);
    let _ = molt_class_set_base_attached_body(_py, module, object);
    let _ = molt_class_set_base_attached_body(_py, super_type, object);
    let _ = molt_class_set_base_attached_body(_py, classmethod, object);
    let _ = molt_class_set_base_attached_body(_py, staticmethod, object);
    let _ = molt_class_set_base_attached_body(_py, property, object);
    let _ = molt_class_set_base_attached_body(_py, lazy_import, object);
    let _ = molt_class_set_base_attached_body(_py, generic_alias, object);
    let _ = molt_class_set_base_attached_body(_py, union_type, object);
    for class in [reference_type, proxy_type, callable_proxy_type] {
        let _ = molt_class_set_base_attached_body(_py, class, object);
    }
    for (class_bits, type_id) in [
        (reference_type, TYPE_ID_WEAKREF),
        (proxy_type, TYPE_ID_WEAKREF),
        (callable_proxy_type, TYPE_ID_WEAKREF),
        (list, TYPE_ID_LIST),
        (tuple, TYPE_ID_TUPLE),
        (str, TYPE_ID_STRING),
        (bytes, TYPE_ID_BYTES),
        (bytearray, TYPE_ID_BYTEARRAY),
        (set, TYPE_ID_SET),
        (frozenset, TYPE_ID_FROZENSET),
        (frozendict, crate::TYPE_ID_FROZENDICT),
        (complex, TYPE_ID_COMPLEX),
        (module, TYPE_ID_MODULE),
        (classmethod, TYPE_ID_CLASSMETHOD),
        (staticmethod, TYPE_ID_STATICMETHOD),
        (property, TYPE_ID_PROPERTY),
        (file, TYPE_ID_FILE_HANDLE),
        (file_io, TYPE_ID_FILE_HANDLE),
        (buffered_reader, TYPE_ID_FILE_HANDLE),
        (buffered_writer, TYPE_ID_FILE_HANDLE),
        (buffered_random, TYPE_ID_FILE_HANDLE),
        (text_io_wrapper, TYPE_ID_FILE_HANDLE),
        (bytes_io, TYPE_ID_FILE_HANDLE),
        (string_io, TYPE_ID_FILE_HANDLE),
    ] {
        let class_ptr = obj_from_bits(class_bits)
            .as_ptr()
            .expect("validated wrapper class pointer");
        assert!(unsafe { crate::object::class_set_instance_type_id(class_ptr, type_id) });
    }
    // CPython v3.12.0/v3.13.0/v3.14.0 native initializers and heap specs.
    // Cache/bank membership is custody, never semantic static/immutable policy.
    // Public io ABCs live in the lowered io module. The physical _io bases
    // and concrete classes are immutable heap classes with native storage.
    let immutable_heap = [
        io_base,
        raw_io_base,
        buffered_io_base,
        text_io_base,
        file,
        file_io,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
    ];
    let metadata_initialized = (|| {
        for bits in [
            object,
            type_obj,
            none_type,
            not_implemented_type,
            ellipsis_type,
            encoding_map,
            base_exception,
            exception,
            base_exception_group,
            exception_group,
            int,
            float,
            complex,
            bool,
            str,
            bytes,
            bytearray,
            list,
            tuple,
            dict,
            dict_keys,
            dict_items,
            dict_values,
            set,
            frozenset,
            frozendict,
            range,
            slice,
            memoryview,
            io_base,
            raw_io_base,
            buffered_io_base,
            text_io_base,
            file,
            file_io,
            buffered_reader,
            buffered_writer,
            buffered_random,
            text_io_wrapper,
            bytes_io,
            string_io,
            function,
            coroutine,
            coroutine_wrapper,
            generator,
            async_generator,
            async_generator_asend,
            async_generator_athrow,
            iterator,
            callable_iterator,
            enumerate,
            reversed,
            zip,
            map,
            filter,
            builtin_function_or_method,
            builtin_method,
            method_descriptor,
            wrapper_descriptor,
            classmethod_descriptor,
            method_wrapper,
            code,
            frame,
            traceback,
            module,
            super_type,
            classmethod,
            staticmethod,
            property,
            lazy_import,
            generic_alias,
            union_type,
            reference_type,
        ] {
            set_class_attr_text(_py, bits, crate::NameId::DunderModule, Some("builtins"))?;
        }
        // `__text_signature__` is never namespace content: `type`'s descriptor
        // derives it (attributes::type_metadata::static_text_signature).
        let overrides: &[(u64, crate::NameId, Option<&str>)] = &[
            (list, crate::NameId::DunderHash, None),
            (reference_type, crate::NameId::DunderModule, Some("weakref")),
            (proxy_type, crate::NameId::DunderModule, Some("weakref")),
            (
                callable_proxy_type,
                crate::NameId::DunderModule,
                Some("weakref"),
            ),
            (proxy_type, crate::NameId::DunderHash, None),
            (callable_proxy_type, crate::NameId::DunderHash, None),
            (generic_alias, crate::NameId::DunderModule, Some("types")),
            (
                union_type,
                crate::NameId::DunderModule,
                Some(union_module.as_str()),
            ),
        ];
        for &(bits, name, value) in overrides {
            set_class_attr_text(_py, bits, name, value)?;
        }
        for bits in immutable_heap {
            set_class_attr_text(_py, bits, crate::NameId::DunderModule, Some("_io"))?;
        }
        Some(())
    })();
    if metadata_initialized.is_none() {
        release_failed_builtin_classes(_py, &all_classes);
        return None;
    }
    let exception_policies = [
        (base_exception, crate::BuiltinExc::BaseException),
        (exception, crate::BuiltinExc::Exception),
        (base_exception_group, crate::BuiltinExc::BaseExceptionGroup),
        (exception_group, crate::BuiltinExc::ExceptionGroup),
    ]
    .map(|(bits, kind)| {
        unsafe {
            crate::object::class_storage::class_declare_builtin_exception(
                obj_from_bits(bits).as_ptr().unwrap(),
                kind,
            );
        }
        let spec = kind.spec();
        (
            bits,
            crate::object::class_storage::ClassSemanticPolicy::for_builtin_exception(spec),
        )
    });
    let basetypes = [
        object,
        type_obj,
        base_exception,
        exception,
        base_exception_group,
        exception_group,
        int,
        float,
        complex,
        str,
        bytes,
        bytearray,
        list,
        tuple,
        dict,
        set,
        frozenset,
        frozendict,
        io_base,
        raw_io_base,
        buffered_io_base,
        text_io_base,
        file,
        file_io,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
        enumerate,
        reversed,
        zip,
        map,
        filter,
        module,
        super_type,
        classmethod,
        staticmethod,
        property,
        generic_alias,
        reference_type,
    ];
    let builtins = BuiltinClasses {
        anchor_lifecycle: BuiltinClassAnchorLifecycle::published(),
        object,
        type_obj,
        none_type,
        not_implemented_type,
        ellipsis_type,
        encoding_map,
        base_exception,
        exception,
        base_exception_group,
        exception_group,
        int,
        float,
        complex,
        bool,
        str,
        bytes,
        bytearray,
        list,
        tuple,
        dict,
        dict_keys,
        dict_items,
        dict_values,
        set,
        frozenset,
        frozendict,
        range,
        slice,
        memoryview,
        io_base,
        raw_io_base,
        buffered_io_base,
        text_io_base,
        file,
        file_io,
        buffered_reader,
        buffered_writer,
        buffered_random,
        text_io_wrapper,
        bytes_io,
        string_io,
        function,
        coroutine,
        coroutine_wrapper,
        generator,
        async_generator,
        async_generator_asend,
        async_generator_athrow,
        iterator,
        callable_iterator,
        bytes_iterator,
        bytearray_iterator,
        dict_keyiterator,
        dict_valueiterator,
        dict_itemiterator,
        dict_reversekeyiterator,
        dict_reversevalueiterator,
        dict_reverseitemiterator,
        list_iterator,
        list_reverseiterator,
        generic_alias_iterator,
        range_iterator,
        longrange_iterator,
        set_iterator,
        str_iterator,
        str_ascii_iterator,
        tuple_iterator,
        enumerate,
        reversed,
        zip,
        map,
        filter,
        builtin_function_or_method,
        builtin_method,
        method_descriptor,
        wrapper_descriptor,
        classmethod_descriptor,
        method_wrapper,
        code,
        frame,
        traceback,
        module,
        super_type,
        classmethod,
        staticmethod,
        property,
        lazy_import,
        generic_alias,
        union_type,
        reference_type,
        proxy_type,
        callable_proxy_type,
    };
    for &bits in &all_classes {
        use crate::object::class_storage::ClassSemanticPolicy;
        let basetype = basetypes.contains(&bits);
        let semantics = if let Some((_, policy)) =
            exception_policies.iter().find(|(class, _)| *class == bits)
        {
            *policy
        } else if immutable_heap.contains(&bits) {
            if unsafe {
                crate::object::class_storage::class_capture_native_module(
                    _py,
                    obj_from_bits(bits).as_ptr().unwrap(),
                    false,
                )
            }
            .is_err()
            {
                release_failed_builtin_classes(_py, &all_classes);
                return None;
            }
            ClassSemanticPolicy::heap(true, basetype)
        } else {
            ClassSemanticPolicy::static_type(basetype)
        };
        let declares_new =
            crate::builtins::types::native_constructors::declares_constructor(&builtins, bits);
        if !unsafe {
            semantics.apply_builtin(_py, obj_from_bits(bits).as_ptr().unwrap(), declares_new)
        } {
            release_failed_builtin_classes(_py, &all_classes);
            return None;
        }
    }
    builtins.assert_anchor_family_live("publication");
    Some(builtins)
}

pub(crate) fn builtin_classes(_py: &PyToken<'_>) -> &'static BuiltinClasses {
    let state = runtime_state(_py);
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if !ptr.is_null() {
        return unsafe { &*ptr };
    }
    init_builtin_classes()
}

pub(crate) fn builtin_classes_if_initialized(_py: &PyToken<'_>) -> Option<&'static BuiltinClasses> {
    let state = runtime_state_for_gil()?;
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if ptr.is_null() {
        None
    } else {
        Some(unsafe { &*ptr })
    }
}

/// Resolve the builtin wrapper classes without recursing through their own
/// bootstrap. Ordinary first-use allocation initializes the anchor; allocation
/// attempted by bootstrap itself fails closed instead of re-locking the
/// non-reentrant initialization mutex.
pub(crate) fn builtin_classes_for_wrapper_allocation(
    _py: &PyToken<'_>,
) -> Option<&'static BuiltinClasses> {
    if let Some(classes) = builtin_classes_if_initialized(_py) {
        return Some(classes);
    }
    match BUILTIN_CLASSES_INIT_LOCK.try_lock() {
        Ok(guard) => {
            drop(guard);
            Some(builtin_classes(_py))
        }
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Poisoned(error)) => {
            panic!("builtin class bootstrap lock poisoned: {error}")
        }
    }
}

fn init_builtin_classes() -> &'static BuiltinClasses {
    let gil = GilGuard::new();
    let py = gil.token();
    let _guard = BUILTIN_CLASSES_INIT_LOCK.lock().unwrap();
    let state = runtime_state(py);
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if !ptr.is_null() {
        return unsafe { &*ptr };
    }
    let builtins = build_builtin_classes(py)
        .expect("builtin class bootstrap failed after rolling back fresh class objects");
    let boxed = Box::new(builtins);
    let ptr = Box::into_raw(boxed);
    state.builtin_classes.store(ptr, AtomicOrdering::Release);
    // A thread bound before the family existed publishes `object` now;
    // later bindings read it from the state.
    if std::ptr::eq(py.execution_tls().bound_state.get(), state) {
        py.execution_tls()
            .object_class
            .set(unsafe { (*ptr).object });
    }
    // Sizing and slot-layout code needs the complete builtin family, so the
    // anchor is published first under the GIL + bootstrap lock. Seal every
    // builtin in base-before-derived anchor order before any caller can receive
    // the family; inherited physical fields (notably int/float) must never see
    // an unfinished private-map word during instance traversal.
    let published = unsafe { &*ptr };
    // Declare the whole family before sealing: sealing one anchor may ask
    // whether another is builtin, and that answer is this one class bit.
    for bits in published.anchors() {
        let class_ptr = obj_from_bits(bits)
            .as_ptr()
            .expect("published builtin class anchor is not a pointer");
        unsafe {
            crate::object::class_storage::class_declare(
                class_ptr,
                crate::object::class_storage::ClassDeclaration::BuiltinClass,
            );
        }
    }
    for bits in published.anchors() {
        let class_ptr = obj_from_bits(bits)
            .as_ptr()
            .expect("published builtin class anchor is not a pointer");
        unsafe { crate::object::class_finish_definition(py, class_ptr) }
            .unwrap_or_else(|()| panic!("builtin class layout sealing failed"));
        assert_ne!(
            unsafe { crate::object::layout::class_field_offsets_bits(class_ptr) },
            0,
            "published builtin class lacks private field-offset authority",
        );
    }
    assert!(
        crate::builtins::io::io_publish_members(py),
        "builtin IO member descriptor publication failed"
    );
    assert!(
        crate::builtins::attributes::wrapper_publish_members(py),
        "builtin wrapper member descriptor publication failed"
    );
    assert!(
        crate::builtins::attributes::numeric_publish_members(py),
        "builtin numeric descriptor publication failed"
    );
    assert!(
        crate::builtins::attr::install_weakref_callback_descriptor(py),
        "builtin ReferenceType.__callback__ descriptor publication failed"
    );
    assert!(
        unsafe { crate::builtins::attributes::type_metadata::publish(py) },
        "builtin object/type metadata publication failed"
    );
    assert!(
        unsafe { crate::builtins::attributes::callable_metadata::publish(py) },
        "builtin callable metadata publication failed"
    );
    // Finalizer discovery consults declarations without materializing methods.
    // Publish the one IOBase declaration before any stream can be retired.
    assert!(
        crate::builtins::methods::publish_builtin_class_methods(py, published.io_base),
        "builtin IOBase namespace publication failed"
    );
    // Every class's MRO ends at `object`. While its namespace is unpublished, a
    // name absent from user classes stays "unknown" there, so no attribute
    // lookup through a plain class could ever be cached.
    assert!(
        crate::builtins::methods::publish_builtin_class_methods(py, published.object),
        "builtin object namespace publication failed"
    );
    unsafe {
        crate::object::class_refresh_declared_finalizer_flag(
            py,
            obj_from_bits(published.io_base).as_ptr().unwrap(),
        );
    }
    for class in [
        published.base_exception,
        published.exception,
        published.base_exception_group,
        published.exception_group,
    ] {
        assert!(
            crate::builtins::methods::publish_builtin_class_methods(py, class),
            "builtin exception namespace publication failed"
        );
    }
    unsafe { &*ptr }
}

pub(crate) fn builtin_classes_retire_identities(
    py: &PyToken<'_>,
    state: &RuntimeState,
    retirement: &crate::object::class_storage::RuntimeClassRetirement,
) {
    let ptr = state.builtin_classes.load(AtomicOrdering::Acquire);
    if ptr.is_null() {
        retirement.detach_identities(py);
        return;
    }
    unsafe {
        let builtins = &*ptr;
        builtins
            .anchor_lifecycle
            .transition(BuiltinClassAnchorStep::BeginCycleBreak);
        builtins.assert_anchor_family_live("cycle breaking");
        // The shared transaction owns detachment for the entire canonical
        // cohort, including exception and descriptor classes outside this bank.
        retirement.detach_identities(py);
        for (index, bits) in builtins.anchors().into_iter().enumerate() {
            assert_builtin_class_anchor_live(index, bits, "cycle break completion");
        }
        builtins
            .anchor_lifecycle
            .transition(BuiltinClassAnchorStep::CompleteCycleBreak);
    }
}

pub(crate) fn builtin_classes_shutdown(py: &PyToken<'_>, state: &RuntimeState) {
    let ptr = state
        .builtin_classes
        .swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    if ptr.is_null() {
        return;
    }
    unsafe {
        let builtins = &*ptr;
        builtins.dec_ref_all(py);
    }
    unsafe {
        drop(Box::from_raw(ptr));
    }
}

/// Whether `bits` is one of the builtin class anchors: one class-declaration
/// read, never a scan of the anchor family.
pub(crate) fn is_builtin_class_bits(_py: &PyToken<'_>, bits: u64) -> bool {
    obj_from_bits(bits).as_ptr().is_some_and(|ptr| unsafe {
        crate::object::class_storage::class_declares(
            ptr,
            crate::object::class_storage::ClassDeclaration::BuiltinClass,
        )
    })
}

pub(crate) const FROZENDICT_NAME: &str = BuiltinTypeTag::FrozenDict.public_name().unwrap();

pub(crate) fn builtin_type_bits(_py: &PyToken<'_>, tag: BuiltinTypeTag) -> Option<u64> {
    let builtins = builtin_classes(_py);
    match tag {
        BuiltinTypeTag::Int => Some(builtins.int),
        BuiltinTypeTag::Float => Some(builtins.float),
        BuiltinTypeTag::Complex => Some(builtins.complex),
        BuiltinTypeTag::Bool => Some(builtins.bool),
        BuiltinTypeTag::None => Some(builtins.none_type),
        BuiltinTypeTag::Str => Some(builtins.str),
        BuiltinTypeTag::Bytes => Some(builtins.bytes),
        BuiltinTypeTag::ByteArray => Some(builtins.bytearray),
        BuiltinTypeTag::List => Some(builtins.list),
        BuiltinTypeTag::Tuple => Some(builtins.tuple),
        BuiltinTypeTag::Dict => Some(builtins.dict),
        BuiltinTypeTag::Set => Some(builtins.set),
        BuiltinTypeTag::FrozenSet => Some(builtins.frozenset),
        BuiltinTypeTag::FrozenDict => {
            (crate::object::ops_sys::runtime_target_minor(_py) >= 15).then_some(builtins.frozendict)
        }
        BuiltinTypeTag::Range => Some(builtins.range),
        BuiltinTypeTag::Slice => Some(builtins.slice),
        BuiltinTypeTag::MemoryView => Some(builtins.memoryview),
        BuiltinTypeTag::Object => Some(builtins.object),
        BuiltinTypeTag::Type => Some(builtins.type_obj),
        BuiltinTypeTag::BaseException => Some(builtins.base_exception),
        BuiltinTypeTag::Exception => Some(builtins.exception),
        BuiltinTypeTag::ClassMethod => Some(builtins.classmethod),
        BuiltinTypeTag::StaticMethod => Some(builtins.staticmethod),
        BuiltinTypeTag::Property => Some(builtins.property),
        BuiltinTypeTag::Super => Some(builtins.super_type),
        BuiltinTypeTag::Any | BuiltinTypeTag::Buffer2D => None,
    }
}

pub(crate) fn class_name_for_error(class_bits: u64) -> String {
    let obj = obj_from_bits(class_bits);
    let Some(ptr) = obj.as_ptr() else {
        return "<class>".to_string();
    };
    unsafe {
        if object_type_id(ptr) != TYPE_ID_TYPE {
            return "<class>".to_string();
        }
        string_obj_to_owned(obj_from_bits(
            crate::object::layout::class_native_name_bits(ptr),
        ))
        .unwrap_or_else(|| "<class>".to_string())
    }
}

/// `_PyType_Name`: the text after the last dot of the class's name.
pub(crate) fn class_short_name(class_bits: u64) -> Vec<u8> {
    let mut name = crate::object::ops_format::format_class_name_bytes(class_bits);
    if let Some(dot) = name.iter().rposition(|&byte| byte == b'.') {
        name.drain(..=dot);
    }
    name
}

/// The class's `tp_name`, which names a native class with its module. Bytes, so
/// a lone surrogate stays.
pub(crate) fn class_tp_name(py: &PyToken<'_>, class_bits: u64) -> Vec<u8> {
    use crate::object::ops_format::{format_class_name_bytes, string_obj_bytes};
    obj_from_bits(class_bits)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_TYPE)
        .and_then(|ptr| {
            let name = unsafe { crate::object::class_storage::class_c_name_bits(py, ptr) }.ok()?;
            let bytes = string_obj_bytes(obj_from_bits(name));
            dec_ref_bits(py, name);
            bytes
        })
        .unwrap_or_else(|| format_class_name_bytes(class_bits))
}

/// [`class_tp_name`] as text for a message.
pub(crate) fn class_tp_name_text(py: &PyToken<'_>, class_bits: u64) -> String {
    String::from_utf8_lossy(&class_tp_name(py, class_bits)).into_owned()
}

/// A name in a message that CPython formats with `%.200s`.
pub(crate) fn c_message_name(name: impl AsRef<[u8]>) -> String {
    molt_cpython_abi::api::typeobj::native_name_bytes_with_precision(name.as_ref(), 200)
}

/// [`class_tp_name`] in a message that CPython formats with `%.200s`.
pub(crate) fn class_c_message_name(py: &PyToken<'_>, class_bits: u64) -> String {
    c_message_name(class_tp_name(py, class_bits))
}

/// CPython's `%T` (`_PyType_GetFullyQualifiedName`): a static type shows its
/// `tp_name`; a heap type shows `module.qualname`, without the module when it
/// is `builtins`, `__main__` or not a str. Bytes, so a lone surrogate stays.
/// The lookup of `__module__` can run the `__eq__` of a key, which can free the
/// class, so this holds it.
pub(crate) fn class_fully_qualified_name(py: &PyToken<'_>, class_bits: u64) -> Vec<u8> {
    use crate::object::ops_format::{format_class_name_bytes, string_obj_bytes};
    let Some(ptr) = obj_from_bits(class_bits).as_ptr() else {
        return format_class_name_bytes(class_bits);
    };
    let _class = molt_runtime_core::ProtectedRuntimeValue::retain(py.core_token(), class_bits);
    unsafe {
        if object_type_id(ptr) != TYPE_ID_TYPE
            || !crate::object::class_storage::class_is_heap_type(ptr)
        {
            return class_tp_name(py, class_bits);
        }
        let qualname_bits = crate::object::layout::class_qualname_bits(ptr);
        let qualname = (qualname_bits != 0)
            .then(|| string_obj_bytes(obj_from_bits(qualname_bits)))
            .flatten()
            .unwrap_or_else(|| format_class_name_bytes(class_bits));
        let module = crate::object::class_storage::class_module_bits(py, ptr)
            .ok()
            .flatten()
            .and_then(|bits| string_obj_bytes(obj_from_bits(bits)));
        match module {
            Some(module) if crate::NameId::qualifies_type_name(&module) => {
                [module.as_slice(), b".", qualname.as_slice()].concat()
            }
            _ => qualname,
        }
    }
}

/// The name of `object`'s type in a "special method returned the wrong type"
/// message, in full: its `tp_name` before 3.15 (a foreign object's native
/// type names itself), its fully qualified name from 3.15.
pub(crate) fn slot_owner_name(py: &PyToken<'_>, object: u64, modern: bool) -> Vec<u8> {
    if let Some(ptr) = obj_from_bits(object)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == crate::TYPE_ID_FOREIGN })
    {
        let native: *mut molt_cpython_abi::abi_types::PyObject =
            std::ptr::with_exposed_provenance_mut(unsafe {
                crate::object::foreign::foreign_ptr_from_obj(ptr)
            });
        let name = if modern {
            unsafe { molt_cpython_abi::api::typeobj::type_fully_qualified_name((*native).ob_type) }
        } else {
            unsafe {
                molt_cpython_abi::api::typeobj::object_type_name_with_precision(native, usize::MAX)
            }
        };
        return name.into_bytes();
    }
    let class = crate::type_of_bits(py, object);
    if modern {
        class_fully_qualified_name(py, class)
    } else {
        crate::object::ops_format::format_class_name_bytes(class)
    }
}

/// Whether the target uses the 3.15 texts, and the two type names.
fn slot_result_names(py: &PyToken<'_>, owner: u64, result: u64) -> (bool, Vec<u8>, Vec<u8>) {
    let modern =
        molt_cpython_abi::slot_result::modern_slot_result_texts(3, runtime_target_minor(py));
    (
        modern,
        slot_owner_name(py, owner, modern),
        slot_owner_name(py, result, modern),
    )
}

/// The `TypeError` text for `owner`'s special method returning `result`.
/// `owner` and `result` are the objects, not their types. Raise it with
/// `raise_exception_bytes`.
pub(crate) fn slot_result_type_error(
    py: &PyToken<'_>,
    slot: molt_cpython_abi::slot_result::SlotResult,
    owner: u64,
    result: u64,
) -> Vec<u8> {
    let (modern, owner, actual) = slot_result_names(py, owner, result);
    slot.type_error(
        modern,
        molt_cpython_abi::slot_result::SlotTypeNames {
            owner: &owner,
            actual: &actual,
        },
    )
}

/// The `ValueError` text for `owner`'s negative `__length_hint__()`.
pub(crate) fn negative_length_hint_error(py: &PyToken<'_>, owner: u64) -> Vec<u8> {
    let modern =
        molt_cpython_abi::slot_result::modern_slot_result_texts(3, runtime_target_minor(py));
    molt_cpython_abi::slot_result::negative_length_hint(modern, &slot_owner_name(py, owner, modern))
}

/// Raise the `TypeError` for `owner`'s special method returning `result`.
pub(crate) fn raise_slot_result_type_error<T: crate::builtins::exceptions::ExceptionSentinel>(
    py: &PyToken<'_>,
    slot: molt_cpython_abi::slot_result::SlotResult,
    owner: u64,
    result: u64,
) -> T {
    let message = slot_result_type_error(py, slot, owner, result);
    crate::builtins::exceptions::raise_exception_bytes::<T>(py, BuiltinExc::TypeError, &message)
}

/// The `DeprecationWarning` text for a strict-subclass result.
pub(crate) fn slot_result_subclass_warning(
    py: &PyToken<'_>,
    slot: molt_cpython_abi::slot_result::SlotResult,
    owner: u64,
    result: u64,
) -> String {
    let (modern, owner, actual) = slot_result_names(py, owner, result);
    slot.subclass_warning(
        modern,
        molt_cpython_abi::slot_result::SlotTypeNames {
            owner: &owner,
            actual: &actual,
        },
    )
}

// One name-to-anchor authority supplies both intrinsic lookup and the public
// namespace projection. Internal runtime types must never leak into builtins.
macro_rules! builtin_class_names {
    (public { $( $public:literal => $public_field:ident ),* $(,)? }
     tagged { $( $name:ident => $tag:ident ),* $(,)? }
     versioned { $( $versioned:literal => ($minor:literal, $factory:path) ),* $(,)? }
     internal { $( $internal:literal => $internal_field:ident ),* $(,)? }) => {
        pub(crate) fn builtin_class_bits_from_name(py: &PyToken<'_>, name: &str) -> Option<u64> {
            let builtins = builtin_classes(py);
            let bits = match name {
                $( $public => builtins.$public_field, )*
                $( $name => builtin_type_bits(py, BuiltinTypeTag::$tag)?, )*
                $( $versioned if crate::object::ops_sys::runtime_target_minor(py) >= $minor => $factory(py), )*
                $( $internal => builtins.$internal_field, )*
                _ => return None,
            };
            if bits == 0 || crate::exception_pending(py) {
                return None;
            }
            inc_ref_bits(py, bits);
            Some(bits)
        }

        pub(crate) fn is_public_builtin_class_name(name: &str) -> bool {
            matches!(name, $( $public )|* $( | $name )* $( | $versioned )*)
        }

        /// Borrowed anchors: the destination dictionary acquires its own refs.
        pub(crate) fn public_builtin_classes(py: &PyToken<'_>)
            -> impl Iterator<Item = (&'static str, u64)>
        {
            let builtins = builtin_classes(py);
            let minor = crate::object::ops_sys::runtime_target_minor(py);
            [$( ($public, builtins.$public_field), )*].into_iter()
                .chain([$( ($name, BuiltinTypeTag::$tag), )*].into_iter()
                    .filter_map(move |(name, tag)| builtin_type_bits(py, tag).map(|bits| (name, bits))))
                .chain(
                [$( ($versioned, $minor, $factory as fn(&PyToken<'_>) -> u64), )*]
                    .into_iter()
                    .filter(move |&(_, minimum, _)| minor >= minimum)
                    .map(move |(name, _, factory)| (name, factory(py))),
            )
        }
    };
}

builtin_class_names! {
    public {
        "object" => object,
        "type" => type_obj,
        "BaseException" => base_exception,
        "Exception" => exception,
        "BaseExceptionGroup" => base_exception_group,
        "ExceptionGroup" => exception_group,
        "int" => int,
        "float" => float,
        "complex" => complex,
        "bool" => bool,
        "str" => str,
        "bytes" => bytes,
        "bytearray" => bytearray,
        "list" => list,
        "tuple" => tuple,
        "dict" => dict,
        "set" => set,
        "frozenset" => frozenset,
        "range" => range,
        "slice" => slice,
        "memoryview" => memoryview,
        "enumerate" => enumerate,
        "reversed" => reversed,
        "zip" => zip,
        "map" => map,
        "filter" => filter,
        "super" => super_type,
        "classmethod" => classmethod,
        "staticmethod" => staticmethod,
        "property" => property,
    }
    tagged { FROZENDICT_NAME => FrozenDict }
    versioned {
        "sentinel" => (15, crate::builtins::types::sentinel::sentinel_class),
    }
    internal {
        "NoneType" => none_type,
        "ellipsis" => ellipsis_type,
        "NotImplementedType" => not_implemented_type,
        "bytes_iterator" => bytes_iterator,
        "bytearray_iterator" => bytearray_iterator,
        "dict_keyiterator" => dict_keyiterator,
        "dict_valueiterator" => dict_valueiterator,
        "dict_itemiterator" => dict_itemiterator,
        "dict_reversekeyiterator" => dict_reversekeyiterator,
        "dict_reversevalueiterator" => dict_reversevalueiterator,
        "dict_reverseitemiterator" => dict_reverseitemiterator,
        "list_iterator" => list_iterator,
        "list_reverseiterator" => list_reverseiterator,
        "generic_alias_iterator" => generic_alias_iterator,
        "range_iterator" => range_iterator,
        "longrange_iterator" => longrange_iterator,
        "set_iterator" => set_iterator,
        "str_iterator" => str_iterator,
        "str_ascii_iterator" => str_ascii_iterator,
        "tuple_iterator" => tuple_iterator,
        "GenericAlias" => generic_alias,
    }
}

pub(crate) fn molt_builtin_class_lookup_attached_body(
    _py: &crate::PyToken<'_>,
    name_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(name) = string_obj_to_owned(obj_from_bits(name_bits)) else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "builtin class name must be str",
            );
        };
        if let Some(bits) = builtin_class_bits_from_name(_py, &name) {
            return bits;
        }
        if let Some(bits) =
            crate::builtins::exceptions::builtin_exception_class_owned_by_name(_py, &name)
        {
            return bits;
        }
        let msg = format!("builtin class unavailable: {name}");
        raise_exception::<_>(_py, BuiltinExc::RuntimeError, &msg)
    })
}

include!("../attached_exports_generated/builtins/classes.rs");

#[cfg(test)]
mod tests {
    use super::{
        BuiltinClassAnchorLifecycle, BuiltinClassAnchorStep, assert_builtin_class_anchor_live,
        release_failed_builtin_classes,
    };
    use crate::object::{ClassEdgeOwnership, object_init_class_edge_unpublished};
    use crate::*;

    #[test]
    fn builtin_layout_metadata_survives_repeated_runtime_shutdown() {
        // Private sealed layouts retain canonical names and empty tuples even
        // after public class cycles are broken. Exercise the real owner-order
        // boundary, including a subsequent bootstrap with fresh pool identity.
        for _ in 0..2 {
            crate::test_support::RuntimeTestTransaction::with_trusted_fresh_runtime(|| {
                crate::with_gil_entry_nopanic!(py, {
                    let classes = builtin_classes(py);
                    classes.assert_anchor_family_live("embedded shutdown fixture");
                    for bits in classes.anchors() {
                        let ptr = obj_from_bits(bits).as_ptr().unwrap();
                        assert!(
                            unsafe { crate::object::layout::class_cached_layout_size(ptr) }
                                .is_some()
                        );
                    }
                });
            });
        }
    }

    #[test]
    fn builtin_metadata_failure_preserves_namespace_and_owned_references() {
        use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};

        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let refs = |ptr| unsafe { (*header_from_obj_ptr(ptr)).ref_count_snapshot() };
            // The canonical known-name owner is warm; temporary borrowed-name
            // ownership must still balance across failed publication.
            let name = crate::NameId::DunderTextSignature;
            let key = name.owned_bits(py).unwrap();
            let key_ptr = obj_from_bits(key).as_ptr().unwrap();
            let _key_owner = PtrDropGuard::new(py, key_ptr);
            for value in [Some("(runtime metadata)"), None] {
                let class = super::make_builtin_class(py, "MetadataFailureProbe");
                let class_ptr = obj_from_bits(class).as_ptr().unwrap();
                let class_owner = PtrDropGuard::new(py, class_ptr);
                let dict = obj_from_bits(unsafe { class_dict_bits(class_ptr) })
                    .as_ptr()
                    .unwrap();
                let baseline = (refs(class_ptr), refs(dict), refs(key_ptr));
                assert_eq!(unsafe { dict_len(dict) }, 0);
                {
                    let _restore = crate::test_support::restore_unlimited_tracker_on_drop();
                    set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                        max_memory: Some(0),
                        max_allocations: Some(0),
                        ..Default::default()
                    })));
                    // Text needs its own allocation; None reaches the empty
                    // dictionary's real backing reservation. No allocation count
                    // or synthetic failure hook chooses either failure point.
                    assert!(super::set_class_attr_text(py, class, name, value).is_none());
                }
                let error = exception_last_bits_noinc(py).expect("allocation failure");
                assert!(crate::builtins::exceptions::exception_matches_kind(
                    py,
                    error,
                    crate::BuiltinExc::MemoryError,
                ));
                clear_exception(py);
                assert_eq!(unsafe { dict_len(dict) }, 0);
                assert_eq!(unsafe { dict_get_in_place(py, dict, key) }, Ok(None));
                assert_eq!((refs(class_ptr), refs(dict), refs(key_ptr)), baseline);

                // A prior error is not the status of this publication. The same
                // operation succeeds after admission is restored and keeps it.
                raise_exception::<()>(py, BuiltinExc::ValueError, "preexisting metadata error");
                let prior = exception_last_bits_noinc(py).unwrap();
                assert!(super::set_class_attr_text(py, class, name, value).is_some());
                assert_eq!(exception_last_bits_noinc(py), Some(prior));
                clear_exception(py);
                let stored = unsafe { dict_get_in_place(py, dict, key) }
                    .unwrap()
                    .unwrap();
                if let Some(expected) = value {
                    assert_eq!(
                        string_obj_to_owned(obj_from_bits(stored)).as_deref(),
                        Some(expected)
                    );
                } else {
                    assert_eq!(stored, MoltObject::none().bits());
                }
                assert_eq!(refs(class_ptr), baseline.0);
                assert_eq!(refs(dict), baseline.1);
                // Canonical identifier strings are immortal; their ownership
                // is observed by identity, not an ordinary refcount increment.
                assert_eq!(baseline.2, molt_codegen_abi::IMMORTAL_REFCOUNT);
                assert_eq!(unsafe { dict_entries(dict)[0].key }, key);
                assert_eq!(refs(key_ptr), baseline.2);
                let value_owner = value.is_some().then(|| {
                    let pointer = obj_from_bits(stored).as_ptr().unwrap();
                    assert_eq!(refs(pointer), 1, "the namespace owns the prepared text");
                    inc_ref_bits(py, stored);
                    (pointer, PtrDropGuard::new(py, pointer))
                });
                drop(class_owner);
                assert_eq!(refs(key_ptr), baseline.2);
                if let Some((pointer, _owner)) = value_owner {
                    assert_eq!(refs(pointer), 1, "retiring the class releases its value");
                }
            }
        });
    }

    #[test]
    fn builtin_bootstrap_rollback_clears_self_edge_and_releases_each_owner_once() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let name_ptr = alloc_string(_py, b"RollbackSelfType");
            assert!(!name_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let class_ptr = alloc_class_obj(_py, name_bits);
            dec_ref_bits(_py, name_bits);
            assert!(!class_ptr.is_null());
            let class_bits = MoltObject::from_ptr(class_ptr).bits();

            // Retain one probe reference that is not part of rollback. The
            // rollback owns the creator reference plus the class's self edge.
            inc_ref_bits(_py, class_bits);
            assert!(unsafe {
                object_init_class_edge_unpublished(
                    _py,
                    class_ptr,
                    class_bits,
                    ClassEdgeOwnership::Owned,
                )
            });
            assert_eq!(
                unsafe { (*header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                3
            );

            release_failed_builtin_classes(_py, &[class_bits]);
            assert_eq!(unsafe { object_class_bits(class_ptr) }, 0);
            assert_eq!(
                unsafe { (*header_from_obj_ptr(class_ptr)).ref_count_snapshot() },
                1,
                "rollback must release the self edge and its external owner only",
            );
            dec_ref_bits(_py, class_bits);
        });
    }

    #[test]
    fn builtin_anchor_lifecycle_rejects_early_and_double_release() {
        let lifecycle = BuiltinClassAnchorLifecycle::published();
        assert!(
            crate::test_support::catch_expected_unwind(
                || lifecycle.transition(BuiltinClassAnchorStep::BeginRelease)
            )
            .is_err()
        );
        lifecycle.transition(BuiltinClassAnchorStep::BeginCycleBreak);
        lifecycle.transition(BuiltinClassAnchorStep::CompleteCycleBreak);
        lifecycle.transition(BuiltinClassAnchorStep::BeginRelease);
        lifecycle.transition(BuiltinClassAnchorStep::CompleteRelease);
        assert!(
            crate::test_support::catch_expected_unwind(
                || lifecycle.transition(BuiltinClassAnchorStep::BeginRelease)
            )
            .is_err()
        );
    }

    #[test]
    fn builtin_anchor_liveness_uses_release_valid_gc_membership() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let name_ptr = alloc_string(_py, b"EarlyReleasedBuiltinAnchorProbe");
            assert!(!name_ptr.is_null());
            let name_bits = MoltObject::from_ptr(name_ptr).bits();
            let class_ptr = alloc_class_obj(_py, name_bits);
            dec_ref_bits(_py, name_bits);
            assert!(!class_ptr.is_null());
            let class_bits = MoltObject::from_ptr(class_ptr).bits();

            assert_builtin_class_anchor_live(0, class_bits, "probe publication");
            dec_ref_bits(_py, class_bits);
            assert!(
                crate::test_support::catch_expected_unwind(|| {
                    assert_builtin_class_anchor_live(0, class_bits, "probe teardown")
                })
                .is_err(),
                "an anchor released before teardown must fail the shipped-profile membership tooth"
            );
        });
    }

    #[test]
    fn published_builtin_family_has_private_layout_authority() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let builtins = crate::builtin_classes(_py);
            for bits in builtins.anchors() {
                let ptr = obj_from_bits(bits).as_ptr().unwrap();
                assert!(unsafe { crate::object::class_definition_is_finished(ptr) });
                assert_ne!(
                    unsafe { crate::object::layout::class_field_offsets_bits(ptr) },
                    0,
                );
                assert!(unsafe { crate::object::layout::class_cached_layout_size(ptr) }.is_some());
            }
        });
    }
}
