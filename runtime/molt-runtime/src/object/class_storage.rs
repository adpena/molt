//! Class-owned declarations and reference storage.
//!
//! Reference replacement publishes the new owner before releasing the old one.
//! Multi-field operations transfer displaced references to the caller so that
//! every field can be published before the first callback-capable release.

use super::ClassScalarStorage;
use crate::BuiltinExc;
use crate::RuntimeName;
use crate::TypeNameForm;
use crate::builtins::type_names::class_type_name;
use crate::{MoltObject, PyToken, dec_ref_bits, inc_ref_bits};
use molt_codegen_abi::{
    CLASS_STATE_ABSTRACT, CLASS_STATE_HAS_SUBCLASS, class_builtin_exception_code,
    class_builtin_exception_word, class_native_protocol_mask, class_native_protocol_word,
};
use molt_cpython_abi::hooks::NativeProtocolMask;

// Monotonic declarations describe the exact class. Inheritance reads the base
// graph instead of copying its declaration word to a child.
molt_codegen_abi::define_class_declarations!();

/// Type semantics are constructor facts, independent of native instance layout,
/// cache membership, and namespace spelling. Ordinary class allocation defaults
/// to a mutable heap basetype; native factories seal explicit facts before
/// publication. Static origin is deliberately NOT inherited through the MRO.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClassOrigin {
    Heap,
    Static,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClassSemanticPolicy {
    origin: ClassOrigin,
    immutable: bool,
    basetype: bool,
    abstract_type: bool,
    disallow_instantiation: bool,
}

impl ClassSemanticPolicy {
    pub(crate) const fn origin(self) -> ClassOrigin {
        self.origin
    }

    #[cfg(test)]
    pub(crate) const fn immutable(self) -> bool {
        self.immutable
    }

    pub(crate) const fn heap(immutable: bool, basetype: bool) -> Self {
        Self {
            origin: ClassOrigin::Heap,
            immutable,
            basetype,
            abstract_type: false,
            disallow_instantiation: false,
        }
    }

    /// `Py_TPFLAGS_DISALLOW_INSTANTIATION` in the spec of a heap type. The
    /// seal derives the same fact for a static type.
    pub(crate) const fn without_instances(mut self) -> Self {
        self.disallow_instantiation = true;
        self
    }

    pub(crate) const fn static_type(basetype: bool) -> Self {
        Self {
            origin: ClassOrigin::Static,
            immutable: true,
            basetype,
            abstract_type: false,
            disallow_instantiation: false,
        }
    }

    pub(crate) fn for_builtin_exception(
        spec: &'static molt_obj_model::BuiltinExceptionSpec,
    ) -> Self {
        if spec.is_heap_type() {
            Self::heap(false, true)
        } else {
            Self::static_type(true)
        }
    }

    /// Apply only to the unpublished constructor's class, never a subclass or
    /// a type selected from mutable metadata. Static module storage is sealed here.
    pub(crate) unsafe fn apply(self, py: &PyToken<'_>, class: *mut u8) -> bool {
        unsafe { self.apply_with_static_module(py, class, None) }
    }

    /// Seal a class of the builtin family or a builtin exception. Its namespace
    /// is published later, so the constructor declarations answer whether it
    /// has a `__new__`.
    pub(crate) unsafe fn apply_builtin(
        self,
        py: &PyToken<'_>,
        class: *mut u8,
        declares_new: bool,
    ) -> bool {
        let own = declares_new.then(|| MoltObject::from_ptr(class).bits());
        unsafe { self.seal(py, class, None, |_| Ok(own)) }
    }

    /// A static type's module can coexist with an instance __module__
    /// descriptor. In that case the class factory supplies the declaration
    /// directly, without ever replacing the descriptor in its namespace.
    pub(crate) unsafe fn apply_with_static_module(
        self,
        py: &PyToken<'_>,
        class: *mut u8,
        module: Option<&str>,
    ) -> bool {
        unsafe {
            self.seal(py, class, module, |namespace| {
                let name = crate::NameId::DunderNew.owned_bits(py).ok_or(())?;
                let found = crate::dict_get_in_place(py, namespace, name);
                dec_ref_bits(py, name);
                found
            })
        }
    }

    unsafe fn seal(
        self,
        py: &PyToken<'_>,
        class: *mut u8,
        module: Option<&str>,
        own_new: impl FnOnce(*mut u8) -> Result<Option<u64>, ()>,
    ) -> bool {
        unsafe {
            if class.is_null() || crate::object_type_id(class) != crate::TYPE_ID_TYPE {
                return false;
            }
            let bits = MoltObject::from_ptr(class).bits();
            assert!(
                !class_declares(class, ClassDeclaration::SemanticPolicySealed),
                "class semantics may only be sealed once"
            );
            // The constructor has not published this class, so C cannot have
            // seen it. The question reads every direct type binding.
            debug_assert!(
                !molt_cpython_abi::bridge::GLOBAL_BRIDGE.type_has_projection(bits),
                "class semantics must be sealed before C projection"
            );
            if self.origin == ClassOrigin::Static {
                for &base in crate::builtins::type_ops::class_mro_view(py, class).iter() {
                    if base != bits {
                        assert!(
                            crate::obj_from_bits(base).as_ptr().is_some_and(|base| {
                                class_declares(base, ClassDeclaration::StaticType)
                            }),
                            "static type cannot inherit a heap type"
                        );
                    }
                }
            }
            // CPython's `type_ready_set_new`: a static type whose base is
            // `object` does not inherit `tp_new`. A subtype of a type without
            // `tp_new` inherits its absence. `object` is the root of both facts.
            let namespace = crate::obj_from_bits(crate::class_dict_bits(class))
                .as_ptr()
                .unwrap();
            let Ok(own_new) = own_new(namespace) else {
                return false;
            };
            let (root, without_new) = {
                let mro = crate::builtins::type_ops::class_mro_view(py, class);
                let inherits_none = mro.get(1).is_some_and(|&base| {
                    self.origin == ClassOrigin::Static && mro.len() == 2
                        || class_declares(
                            crate::obj_from_bits(base).as_ptr().unwrap(),
                            ClassDeclaration::DisallowInstantiation,
                        )
                });
                (
                    mro.len() == 1,
                    self.disallow_instantiation || inherits_none && own_new.is_none(),
                )
            };
            let constructor = match own_new {
                _ if root => ClassConstructor::Object,
                Some(new) => ClassConstructor::Native(new),
                None => match ClassConstructor::inherited(py, class) {
                    Ok(constructor) => constructor,
                    Err(()) => return false,
                },
            };
            let retired_module = if let Some(module) = module {
                assert_eq!(self.origin, ClassOrigin::Static);
                let Some(bits) = crate::dynamic_attr_name_bits(py, module.as_bytes()) else {
                    return false;
                };
                ClassReferenceSlot::NativeModule.initialize_owned(class, bits);
                None
            } else if self.origin == ClassOrigin::Static {
                match class_capture_native_module(py, class, true) {
                    Ok(retired) => retired,
                    Err(()) => return false,
                }
            } else {
                None
            };
            // Every remaining publication is callback-free and infallible for
            // this admitted type. Retired namespace owners see the sealed class.
            if self.origin == ClassOrigin::Static {
                class_declare(class, ClassDeclaration::StaticType);
            }
            if without_new {
                class_declare(class, ClassDeclaration::DisallowInstantiation);
            }
            ClassReferenceSlot::Constructor.replace_borrowed(py, class, constructor.word());
            super::lifecycle_plan::refresh(class);
            if (!self.immutable || super::class_set_immutable(py, class))
                && (self.basetype || super::class_set_not_base(py, class))
            {
                class_declare(class, ClassDeclaration::SemanticPolicySealed);
                drop(retired_module);
                true
            } else {
                false
            }
        }
    }

    pub(crate) unsafe fn of(py: &PyToken<'_>, class: *mut u8) -> Self {
        unsafe {
            assert_eq!(crate::object_type_id(class), crate::TYPE_ID_TYPE);
            Self {
                origin: if class_declares(class, ClassDeclaration::StaticType) {
                    ClassOrigin::Static
                } else {
                    ClassOrigin::Heap
                },
                immutable: super::class_is_immutable(py, class),
                basetype: !super::class_is_not_base(py, class),
                abstract_type: class_is_abstract(class),
                // The flag is a type's own; a subtype inherits only the NULL.
                disallow_instantiation: class_declares(
                    class,
                    ClassDeclaration::DisallowInstantiation,
                ) && !crate::builtins::type_ops::class_mro_view(py, class)
                    .get(1)
                    .and_then(|&base| crate::obj_from_bits(base).as_ptr())
                    .is_some_and(|base| lacks_constructor(base)),
            }
        }
    }

    /// Only semantic flags: physical readiness, protocol, and GC flags remain
    /// owned by the C view. This never derives origin from immutability.
    pub(crate) fn cpython_flags(self) -> std::os::raw::c_ulong {
        use molt_cpython_abi::abi_types::{
            Py_TPFLAGS_BASETYPE, Py_TPFLAGS_DISALLOW_INSTANTIATION, Py_TPFLAGS_HEAPTYPE,
            Py_TPFLAGS_IMMUTABLETYPE, Py_TPFLAGS_IS_ABSTRACT,
        };
        (if self.origin == ClassOrigin::Heap {
            Py_TPFLAGS_HEAPTYPE
        } else {
            0
        }) | (if self.immutable {
            Py_TPFLAGS_IMMUTABLETYPE
        } else {
            0
        }) | (if self.basetype {
            Py_TPFLAGS_BASETYPE
        } else {
            0
        }) | (if self.disallow_instantiation {
            Py_TPFLAGS_DISALLOW_INSTANTIATION
        } else {
            0
        }) | (if self.abstract_type {
            Py_TPFLAGS_IS_ABSTRACT
        } else {
            0
        })
    }
}

/// CPython gives `Py_TPFLAGS_HAVE_GC` to each native type whose instances hold
/// references. A native class declares the shape of its state, and its family
/// declares the type whose state holds none.
pub(crate) unsafe fn class_instances_are_tracked(class: *mut u8) -> bool {
    unsafe {
        super::class_declares_instance_shape(class)
            && !class_declares(class, ClassDeclaration::UntrackedInstances)
    }
}

pub(crate) unsafe fn class_is_heap_type(class: *mut u8) -> bool {
    unsafe {
        crate::object_type_id(class) == crate::TYPE_ID_TYPE
            && !class_declares(class, ClassDeclaration::StaticType)
    }
}

molt_codegen_abi::define_class_slot_policy!();

impl ClassSlotPolicy {
    /// Generated heap policy supplies the baseline of an exact native kind.
    /// Class-specific native capabilities are explicit constructor facts; hot
    /// registration reads only the resulting sealed class admission record.
    pub(crate) fn native(type_id: u32) -> Self {
        Self {
            allows_weakref: matches!(
                super::heap_weakref_policy(type_id),
                Some(super::HeapWeakrefPolicy::Allow)
            ),
            ..Self::default()
        }
    }

    pub(crate) fn encode(self) -> u64 {
        MoltObject::from_int(self.code()).bits()
    }

    pub(crate) fn decode(bits: u64) -> Self {
        let flags = crate::obj_from_bits(bits)
            .as_int()
            .expect("sealed slot policy");
        Self::from_code(flags).expect("invalid sealed slot policy")
    }
}

/// Record baseline facts at the native factory, before admission is captured.
pub(crate) unsafe fn class_declare_native_slots(class: *mut u8, policy: ClassSlotPolicy) {
    unsafe {
        assert_eq!(
            super::layout::class_slot_declaration_bits(class),
            0,
            "native slot facts must precede admission"
        );
        class_declare(class, ClassDeclaration::NativeSlotLayout);
        if policy.allows_dict {
            class_declare(class, ClassDeclaration::InstanceDictionary);
        }
        if policy.allows_weakref {
            class_declare(class, ClassDeclaration::InstanceWeakrefs);
        }
        if policy.variable_sized {
            class_declare(class, ClassDeclaration::VariableSizedInstance);
        }
    }
}

/// These are introductions on the actual native constructor's class handle.
/// Inherited facts live only in the sealed admission record.
pub(crate) unsafe fn class_native_slot_policy(class: *mut u8) -> Option<ClassSlotPolicy> {
    unsafe {
        class_declares(class, ClassDeclaration::NativeSlotLayout).then(|| ClassSlotPolicy {
            allows_dict: class_declares(class, ClassDeclaration::InstanceDictionary),
            allows_weakref: class_declares(class, ClassDeclaration::InstanceWeakrefs),
            variable_sized: class_declares(class, ClassDeclaration::VariableSizedInstance),
        })
    }
}

// Native protocol presence shares the existing exact-class declaration owner.
// It is not inherited as a class fact and never inferred from a method name,
// instance shape, mutable Python metadata, or a second runtime registry.
pub(crate) unsafe fn class_declare_native_protocols(
    class: *mut u8,
    slots: &[molt_cpython_abi::hooks::NativeProtocolSlot],
) {
    unsafe {
        assert!(class_declares(class, ClassDeclaration::NativeSlotLayout));
        let mask = slots.iter().fold(0, |mask, slot| mask | slot.bit());
        (*ClassScalarStorage::declarations(class)).fetch_or(
            class_native_protocol_word(mask),
            super::AtomicOrdering::Release,
        );
    }
}

pub(crate) unsafe fn class_native_protocols(class: *mut u8) -> Option<NativeProtocolMask> {
    unsafe {
        if crate::object_type_id(class) != crate::TYPE_ID_TYPE {
            return None;
        }
        let word = (*ClassScalarStorage::declarations(class)).load(super::AtomicOrdering::Acquire);
        (word & ClassDeclaration::NativeSlotLayout as u64 != 0).then(|| {
            NativeProtocolMask::from_word(class_native_protocol_mask(word))
                .expect("class word holds only generated native protocol bits")
        })
    }
}

// CPython's pattern-matching type flags live in the class declaration word at
// the generated `CLASS_PATTERN_*` bits, apart from C's physical flag positions.
pub(crate) type PatternFlags = std::os::raw::c_ulong;
use molt_cpython_abi::abi_types::{
    _Py_TPFLAGS_MATCH_SELF, Py_TPFLAGS_IMMUTABLETYPE, Py_TPFLAGS_MAPPING, Py_TPFLAGS_SEQUENCE,
};
pub(crate) const COLLECTION_FLAGS: PatternFlags = Py_TPFLAGS_MAPPING | Py_TPFLAGS_SEQUENCE;

// c_ulong is 32 bits on WASI and Windows, independent of our storage word.
const PATTERN_BITS: [(PatternFlags, u64); 3] = [
    (
        Py_TPFLAGS_SEQUENCE,
        molt_codegen_abi::CLASS_PATTERN_SEQUENCE,
    ),
    (Py_TPFLAGS_MAPPING, molt_codegen_abi::CLASS_PATTERN_MAPPING),
    (
        _Py_TPFLAGS_MATCH_SELF,
        molt_codegen_abi::CLASS_PATTERN_MATCH_SELF,
    ),
];

#[inline]
fn encode_patterns(flags: PatternFlags) -> u64 {
    PATTERN_BITS.into_iter().fold(0, |bits, (flag, bit)| {
        bits | (u64::from(flags & flag != 0) * bit)
    })
}

/// The pattern flags of a class: the declaration word of a managed class, or
/// the live `tp_flags` of a C type.
#[inline]
pub(crate) unsafe fn class_pattern_flags(class: *mut u8) -> PatternFlags {
    if let Some(view) = unsafe { super::native_base::view(class) } {
        return unsafe { (*view).tp_flags } & (COLLECTION_FLAGS | _Py_TPFLAGS_MATCH_SELF);
    }
    let word =
        unsafe { &*ClassScalarStorage::declarations(class) }.load(super::AtomicOrdering::Acquire);
    PATTERN_BITS.into_iter().fold(0, |flags, (flag, bit)| {
        flags | (PatternFlags::from(word & bit != 0) * flag)
    })
}

/// CPython type_ready_inherit: the dominant direct base supplies
/// match-self. The first collection in C3 order supplies its category.
/// The new hierarchy retains all bases at this point.
pub(crate) unsafe fn class_inherit_pattern_flags(
    class: *mut u8,
    best: super::class_layout::BestBase,
    ancestors: &[u64],
) {
    let flags_of = |base| unsafe {
        class_pattern_flags(crate::obj_from_bits(base).as_ptr().expect("validated base"))
    };
    let mut flags = unsafe { class_pattern_flags(class) };
    flags |= flags_of(best.direct) & _Py_TPFLAGS_MATCH_SELF;
    if flags & COLLECTION_FLAGS == 0 {
        for &base in ancestors {
            let category = flags_of(base) & COLLECTION_FLAGS;
            if category != 0 {
                flags |= category;
                break;
            }
        }
    }
    unsafe { class_install_pattern_flags(class, flags) };
}

pub(crate) unsafe fn class_install_pattern_flags(class: *mut u8, flags: PatternFlags) {
    let bits = encode_patterns(flags);
    if bits == 0 {
        return;
    }
    let replace = encode_patterns(if flags & COLLECTION_FLAGS == 0 {
        0
    } else {
        COLLECTION_FLAGS
    });
    unsafe {
        let _ = (*ClassScalarStorage::declarations(class)).try_update(
            super::AtomicOrdering::AcqRel,
            super::AtomicOrdering::Acquire,
            |old| Some((old & !replace) | bits),
        );
    }
}
/// CPython's `set_flags_recursive` (Objects/typeobject.c): an immutable
/// type keeps its flags, and a class whose collection flags already match
/// stops the descent, so registering `str` as a Sequence changes nothing.
pub(crate) unsafe fn class_register_collection(
    class: *mut u8,
    flags: PatternFlags,
) -> Result<(), molt_cpython_abi::ErrorIndicatorSet> {
    let flags = flags & COLLECTION_FLAGS;
    if flags == 0 {
        return Ok(());
    }
    let settled = |ptr| unsafe {
        let immutable = match super::native_base::view(ptr) {
            Some(view) => (*view).tp_flags & Py_TPFLAGS_IMMUTABLETYPE != 0,
            None => super::class_has_policy(ptr, super::ClassLayoutPolicyFlag::Immutable),
        };
        immutable || class_pattern_flags(ptr) & COLLECTION_FLAGS == flags
    };
    let publish = |ptr| unsafe {
        if let Some(view) = super::native_base::view(ptr) {
            (*view).tp_flags = ((*view).tp_flags & !COLLECTION_FLAGS) | flags;
            return Ok(());
        }
        class_install_pattern_flags(ptr, flags);
        molt_cpython_abi::bridge::GLOBAL_BRIDGE.publish_existing_type_flags(
            MoltObject::from_ptr(ptr).bits(),
            COLLECTION_FLAGS,
            flags,
        )
    };
    if settled(class) {
        return Ok(());
    }
    publish(class)?;
    let mut result = Ok(());
    super::class_subclasses::walk_descendants(class, |child| {
        if result.is_err() || settled(child) {
            return false;
        }
        result = publish(child);
        true
    });
    result
}
// Once a class has been a heap base, mutations inspect its subclass edges.
pub(crate) unsafe fn class_mark_has_subclass(class: *mut u8) {
    unsafe {
        (*ClassScalarStorage::declarations(class))
            .fetch_or(CLASS_STATE_HAS_SUBCLASS, super::AtomicOrdering::AcqRel);
    }
}

pub(crate) unsafe fn class_has_subclass(class: *mut u8) -> bool {
    unsafe {
        (*ClassScalarStorage::declarations(class)).load(super::AtomicOrdering::Acquire)
            & CLASS_STATE_HAS_SUBCLASS
            != 0
    }
}

pub(crate) unsafe fn class_is_abstract(class: *mut u8) -> bool {
    unsafe {
        (*ClassScalarStorage::declarations(class)).load(super::AtomicOrdering::Acquire)
            & CLASS_STATE_ABSTRACT
            != 0
    }
}

pub(crate) unsafe fn class_set_abstract(
    class: *mut u8,
    abstract_type: bool,
) -> Result<(), molt_cpython_abi::ErrorIndicatorSet> {
    unsafe {
        let word = &*ClassScalarStorage::declarations(class);
        if abstract_type {
            word.fetch_or(CLASS_STATE_ABSTRACT, super::AtomicOrdering::AcqRel);
        } else {
            let _ = word.try_update(
                super::AtomicOrdering::AcqRel,
                super::AtomicOrdering::Acquire,
                |old| Some(old & !CLASS_STATE_ABSTRACT),
            );
        }
        // A C projection is an observer of this state, never a reason to create
        // a new projection during managed metadata assignment.
        let flag = molt_cpython_abi::abi_types::Py_TPFLAGS_IS_ABSTRACT;
        let published = molt_cpython_abi::bridge::GLOBAL_BRIDGE.publish_existing_type_flags(
            MoltObject::from_ptr(class).bits(),
            flag,
            if abstract_type { flag } else { 0 },
        );
        // CPython latches after invalidation callbacks. Such a callback may
        // warm an object-constructor shortcut under the old abstract flag.
        super::layout::class_bump_layout_version(class);
        published
    }
}

pub(crate) unsafe fn class_declare(ptr: *mut u8, declaration: ClassDeclaration) {
    unsafe {
        assert_eq!(crate::object_type_id(ptr), crate::TYPE_ID_TYPE);
        (*ClassScalarStorage::declarations(ptr))
            .fetch_or(declaration as u64, super::AtomicOrdering::Release);
    }
}

/// Publish the declaration and the exact built-in exception identity together.
pub(crate) unsafe fn class_declare_builtin_exception(ptr: *mut u8, kind: crate::BuiltinExc) {
    unsafe {
        assert_eq!(crate::object_type_id(ptr), crate::TYPE_ID_TYPE);
        (*ClassScalarStorage::declarations(ptr)).fetch_or(
            class_builtin_exception_word(kind),
            super::AtomicOrdering::Release,
        );
    }
}

/// The builtin exception kind of an exact builtin exception class: one load.
pub(crate) unsafe fn class_builtin_exception_kind(ptr: *mut u8) -> Option<crate::BuiltinExc> {
    unsafe {
        if crate::object_type_id(ptr) != crate::TYPE_ID_TYPE {
            return None;
        }
        let word = (*ClassScalarStorage::declarations(ptr)).load(super::AtomicOrdering::Acquire);
        match crate::ExcKind::from_code(class_builtin_exception_code(word)) {
            Some(crate::ExcKind::Builtin(kind)) => Some(kind),
            _ => None,
        }
    }
}

pub(crate) unsafe fn class_declares(ptr: *mut u8, declaration: ClassDeclaration) -> bool {
    unsafe {
        crate::object_type_id(ptr) == crate::TYPE_ID_TYPE
            && (*ClassScalarStorage::declarations(ptr)).load(super::AtomicOrdering::Acquire)
                & declaration as u64
                != 0
    }
}

/// Raise the TypeError of a call to a type that has no `__new__`.
pub(crate) unsafe fn refuse_instantiation(py: &PyToken<'_>, class: *mut u8) -> bool {
    unsafe {
        if !class_declares(class, ClassDeclaration::DisallowInstantiation) {
            return false;
        }
        let name = uninstantiable_name(py, class);
        crate::raise_exception::<u64>(
            py,
            crate::BuiltinExc::TypeError,
            &format!("cannot create '{name}' instances"),
        );
        true
    }
}

unsafe fn uninstantiable_name(py: &PyToken<'_>, class: *mut u8) -> String {
    unsafe {
        let bits = MoltObject::from_ptr(class).bits();
        if class_declares(class, ClassDeclaration::StructSequence) {
            crate::builtins::structseq::native_name(py, bits)
        } else {
            String::from_utf8_lossy(&crate::builtins::classes::class_fully_qualified_name(
                py, bits,
            ))
            .into_owned()
        }
    }
}

/// CPython's `tp_new`: what makes the instances of a class. The creation of the
/// class and each write or delete of `__new__` set it, so it can differ from the
/// `__new__` that an attribute read finds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClassConstructor {
    /// `object`'s own.
    Object,
    /// Another native constructor: its callable, or the class of the builtin
    /// family that publishes the callable on demand.
    Native(u64),
    /// CPython's `slot_tp_new`: a call reads `__new__`.
    Python,
}

impl ClassConstructor {
    #[inline]
    pub(crate) unsafe fn of(class: *mut u8) -> Self {
        unsafe {
            if crate::object_type_id(class) != crate::TYPE_ID_TYPE {
                return super::native_base::constructor(class).unwrap_or(Self::Python);
            }
            match ClassReferenceSlot::Constructor.load(class) {
                0 => Self::Object,
                bits if crate::obj_from_bits(bits).is_none() => Self::Python,
                bits => Self::Native(bits),
            }
        }
    }

    /// The constructor of a class that may still have to seal.
    #[inline]
    pub(crate) unsafe fn sealed(py: &PyToken<'_>, class: *mut u8) -> Result<Self, ()> {
        unsafe {
            super::class_finish_definition(py, class)?;
            Ok(Self::of(class))
        }
    }

    fn word(self) -> u64 {
        match self {
            Self::Object => 0,
            Self::Native(bits) => bits,
            Self::Python => MoltObject::none().bits(),
        }
    }

    /// The borrowed callable that `type.__call__` runs for `class`. None is the
    /// allocator of `object`.
    pub(crate) unsafe fn callable(
        self,
        py: &PyToken<'_>,
        class: *mut u8,
    ) -> Result<Option<u64>, ()> {
        unsafe {
            let owner = match self {
                Self::Object => return Ok(None),
                Self::Python => class,
                Self::Native(new) => {
                    let native = crate::obj_from_bits(new).as_ptr().expect("a constructor");
                    if crate::object_type_id(native) == crate::TYPE_ID_FOREIGN {
                        // A C type: its `__new__`, or the one of its bases.
                        for &base in crate::builtins::type_ops::class_mro_vec(new).iter() {
                            let base = crate::ptr_from_bits(base);
                            let name = crate::NameId::DunderNew.bits(py);
                            let found =
                                crate::builtins::attr::class_namespace_lookup_raw(py, base, name)?;
                            if found.is_some() {
                                return Ok(found);
                            }
                        }
                        return Ok(None);
                    }
                    if crate::object_type_id(native) != crate::TYPE_ID_TYPE {
                        return Ok(Some(new));
                    }
                    native
                }
            };
            crate::class_attr_lookup_raw_mro(py, owner, crate::NameId::DunderNew.bits(py))
        }
    }

    /// CPython's `type_ready_set_new`: a class starts with the constructor of
    /// its best base.
    unsafe fn inherited(py: &PyToken<'_>, class: *mut u8) -> Result<Self, ()> {
        unsafe {
            let best = super::class_layout::class_layout_base(py, class)?;
            if best.is_some_and(|base| lacks_constructor(base)) {
                class_declare(class, ClassDeclaration::DisallowInstantiation);
            }
            Ok(best.map_or(Self::Object, |base| Self::of(base)))
        }
    }

    /// Set the constructor of a class that a program or a native factory just
    /// defined. `ClassSemanticPolicy::seal` sets that of a declared native type.
    pub(crate) unsafe fn capture(py: &PyToken<'_>, class: *mut u8) -> Result<(), ()> {
        unsafe {
            let bits = MoltObject::from_ptr(class).bits();
            let constructor = match own_new(py, class) {
                Some(new) if native_new_declarer(py, new) == Some(bits) => Self::Native(new),
                _ => Self::inherited(py, class)?,
            };
            ClassReferenceSlot::Constructor.replace_borrowed(py, class, constructor.word());
            for displaced in Self::refresh(py, class) {
                dec_ref_bits(py, displaced);
            }
            Ok(())
        }
    }

    /// CPython's `update_slot` for `__new__`: the class and each descendant
    /// that inherits its `__new__` move to the Python constructor when lookup
    /// finds one. A native `__new__` changes nothing, so the move is final. The
    /// caller releases the displaced owners after it publishes the mutation.
    pub(crate) unsafe fn refresh(py: &PyToken<'_>, class: *mut u8) -> Vec<u64> {
        let mut displaced = Vec::new();
        let mut update = |class| unsafe {
            if Self::of(class) != Self::Python && finds_python_new(py, class) {
                displaced.push(ClassReferenceSlot::Constructor.take(class));
            }
        };
        update(class);
        super::class_subclasses::walk_descendants(class, |subclass| {
            let inherits = unsafe { own_new(py, subclass) }.is_none();
            if inherits {
                update(subclass);
            }
            inherits
        });
        displaced
    }
}

/// The `__new__` in the namespace of `class`, without a callback.
unsafe fn own_new(py: &PyToken<'_>, class: *mut u8) -> Option<u64> {
    let name = crate::NameId::DunderNew.as_c_str().to_bytes();
    unsafe {
        let namespace = super::native_base::namespace(class)?;
        crate::object::ops::dict_get_str_bytes_borrowed(py, namespace, name)
    }
}

/// The class that a native `__new__` belongs to. None for any other value.
pub(crate) unsafe fn native_new_declarer(py: &PyToken<'_>, new: u64) -> Option<u64> {
    unsafe { crate::cpython_abi_hooks::builtin_slot_owner(py, new, crate::NameId::DunderNew) }
}

/// Whether the MRO lookup of `__new__` finds anything but a native one. A
/// static type ends the walk: it and its bases have only native constructors.
unsafe fn finds_python_new(py: &PyToken<'_>, class: *mut u8) -> bool {
    unsafe {
        for &base in crate::builtins::type_ops::class_mro_view(py, class).iter() {
            let base = crate::obj_from_bits(base).as_ptr().expect("an MRO class");
            if let Some(new) = own_new(py, base) {
                // A C type declares `__new__` for its own `tp_new`.
                return crate::object_type_id(base) == crate::TYPE_ID_TYPE
                    && native_new_declarer(py, new).is_none();
            }
            if class_declares(base, ClassDeclaration::StaticType) {
                return false;
            }
        }
        false
    }
}

/// The builtin `__new__` body of an exception class: that of the nearest
/// builtin exception along the best bases, as CPython's `tp_new_wrapper` walks
/// `tp_base`.
pub(crate) unsafe fn exception_new_slot(
    py: &PyToken<'_>,
    class: *mut u8,
) -> Result<Option<molt_obj_model::ExceptionNewSlot>, ()> {
    let mut current = class;
    unsafe {
        loop {
            if let Some(kind) = class_builtin_exception_kind(current) {
                return Ok(Some(kind.spec().effective_new_slot()));
            }
            let Some(base) = super::class_layout::class_layout_base(py, current)? else {
                return Ok(None);
            };
            current = base;
        }
    }
}

/// The first class of the MRO whose constructor is native, when that is not
/// `object`'s. CPython finds it along `tp_base`. The MRO gives the same one: a
/// type with its own `tp_new` has its own storage, so it is on that chain.
pub(crate) unsafe fn native_constructor_class(class: *mut u8) -> Option<*mut u8> {
    unsafe {
        match ClassConstructor::of(class) {
            ClassConstructor::Object => None,
            ClassConstructor::Native(_) => Some(class),
            ClassConstructor::Python if crate::object_type_id(class) != crate::TYPE_ID_TYPE => None,
            ClassConstructor::Python => {
                let mro = crate::obj_from_bits(crate::class_mro_bits(class)).as_ptr()?;
                super::seq_access::with_immutable_tuple_slice(mro, |mro| {
                    mro.iter()
                        .filter_map(|&base| crate::obj_from_bits(base).as_ptr())
                        .find(|&base| {
                            matches!(ClassConstructor::of(base), ClassConstructor::Native(_))
                        })
                })
                .flatten()
            }
        }
    }
}

/// Whether two classes have one native `tp_new`. The builtin exceptions share a
/// few constructor bodies.
unsafe fn same_native_new(class: *mut u8, declaring: *mut u8) -> bool {
    unsafe {
        let (own, declared) = (ClassConstructor::of(class), ClassConstructor::of(declaring));
        let shared = |constructor| match constructor {
            ClassConstructor::Native(new) => crate::obj_from_bits(new)
                .as_ptr()
                .filter(|&native| crate::object_type_id(native) == crate::TYPE_ID_TYPE)
                .and_then(|native| class_builtin_exception_kind(native))
                .map(|kind| kind.spec().effective_new_slot()),
            _ => None,
        };
        declared != ClassConstructor::Python
            && (own == declared || shared(own).is_some_and(|new| shared(declared) == Some(new)))
    }
}

/// A proof without a walk of the layout bases, which several bases make slow. An
/// immutable `declaring` keeps its constructor and is on that walk. When no class
/// of the MRO has another native constructor, the walk can find only this one.
unsafe fn sole_native_new(py: &PyToken<'_>, class: *mut u8, declaring: *mut u8) -> bool {
    unsafe {
        super::class_is_immutable(py, declaring)
            && crate::builtins::type_ops::class_mro_view(py, class)
                .iter()
                .all(|&base| {
                    let constructor = ClassConstructor::of(crate::ptr_from_bits(base));
                    !matches!(constructor, ClassConstructor::Native(_))
                        || constructor == ClassConstructor::of(declaring)
                })
    }
}

/// The nearest class, from `class` along its layout bases, whose constructor is
/// native, as CPython's `tp_new_wrapper` finds its `staticbase`.
unsafe fn native_new_base(py: &PyToken<'_>, class: *mut u8) -> Result<*mut u8, ()> {
    unsafe {
        let mut current = class;
        while ClassConstructor::of(current) == ClassConstructor::Python {
            match super::class_layout::class_layout_base(py, current)? {
                Some(base) => current = base,
                None => break,
            }
        }
        Ok(current)
    }
}

/// Whether `object`'s `tp_new` makes the instances of `class`, a Python
/// `__new__` between them or not.
pub(crate) unsafe fn object_new_makes(py: &PyToken<'_>, class: *mut u8) -> Result<bool, ()> {
    unsafe { Ok(ClassConstructor::of(native_new_base(py, class)?) == ClassConstructor::Object) }
}

/// Whether a class has no `tp_new`, its own or inherited.
unsafe fn lacks_constructor(class: *mut u8) -> bool {
    unsafe {
        class_declares(class, ClassDeclaration::DisallowInstantiation)
            || super::native_base::lacks_constructor(class)
    }
}

/// Refuse `declaring.__new__(class)` for a class that `declaring` cannot make:
/// a type that has no `__new__`, or one whose instances another body makes. The
/// text for the first is the text of a call since 3.13 (gh-78465).
pub(crate) unsafe fn refuse_inherited_new(
    py: &PyToken<'_>,
    declaring: u64,
    class: *mut u8,
) -> bool {
    unsafe {
        if super::class_finish_definition(py, class).is_err() {
            return true;
        }
        if class_declares(class, ClassDeclaration::DisallowInstantiation) {
            if crate::object::ops_sys::runtime_target_at_least(py, 3, 13) {
                return refuse_instantiation(py, class);
            }
        } else {
            let declaring = crate::obj_from_bits(declaring).as_ptr().expect("a class");
            if ClassConstructor::of(declaring) != ClassConstructor::Object
                && sole_native_new(py, class, declaring)
            {
                return false;
            }
            match native_new_base(py, class) {
                Ok(base) if same_native_new(base, declaring) => return false,
                Ok(_) => {}
                Err(()) => return true,
            }
        }
        refuse_unsafe_new(py, declaring, class)
    }
}

/// CPython's `tp_new_wrapper` text.
pub(crate) unsafe fn refuse_unsafe_new(py: &PyToken<'_>, declaring: u64, class: *mut u8) -> bool {
    unsafe {
        let Ok(maker) = native_new_base(py, class) else {
            return true;
        };
        let base = class_type_name(py, TypeNameForm::TpName, declaring);
        let name = unsafe_new_name(py, class);
        let maker = unsafe_new_name(py, maker);
        crate::raise_exception::<u64>(
            py,
            crate::BuiltinExc::TypeError,
            &format!("{base}.__new__({name}) is not safe, use {maker}.__new__()"),
        );
        true
    }
}

unsafe fn unsafe_new_name(py: &PyToken<'_>, class: *mut u8) -> String {
    let bits = MoltObject::from_ptr(class).bits();
    if unsafe { class_declares(class, ClassDeclaration::StructSequence) } {
        crate::builtins::structseq::native_name(py, bits)
    } else {
        class_type_name(py, TypeNameForm::TpName, bits)
    }
}

molt_codegen_abi::define_class_reference_slots!();

/// Capture the native constructor module before publication. Static types retire
/// the declaration so an instance descriptor can occupy its namespace key; native
/// heap types retain their public module value independently of this identity.
pub(crate) unsafe fn class_capture_native_module<'a, 'py>(
    py: &'a PyToken<'py>,
    class: *mut u8,
    remove_declaration: bool,
) -> Result<Option<crate::object::ops::DetachedDictReferences<'a, 'py>>, ()> {
    unsafe {
        use crate::object::ops;
        let dictionary_bits = crate::class_dict_bits(class);
        let dictionary = crate::obj_from_bits(dictionary_bits).as_ptr().unwrap();
        inc_ref_bits(py, dictionary_bits);
        let _dictionary = crate::PtrDropGuard::preserving(py, dictionary);
        let name = crate::NameId::DunderModule.owned_bits(py).ok_or(())?;
        let _name =
            crate::PtrDropGuard::preserving(py, crate::obj_from_bits(name).as_ptr().unwrap());
        let hash = ops::dict_key_hash(py, name).ok_or(())?;
        let entry = ops::dict_find_entry_kv_with_hash(py, dictionary, name, hash)?;
        // Native factories supply an unpublished namespace. A callback during
        // lookup cannot substitute its owner or seal it behind this constructor.
        if crate::class_dict_bits(class) != dictionary_bits
            || class_declares(class, ClassDeclaration::SemanticPolicySealed)
        {
            crate::raise_exception::<()>(
                py,
                BuiltinExc::SystemError,
                "native class changed during module capture",
            );
            return Err(());
        }
        let text = entry
            .and_then(|(_, value)| crate::obj_from_bits(value).as_ptr())
            .filter(|ptr| crate::object_type_id(*ptr) == crate::TYPE_ID_STRING);
        if remove_declaration && text.is_some() && !ops::dict_require_writable(py, dictionary) {
            return Err(());
        }
        let captured = if let Some(text) = text
            && (crate::object_class_bits(text) == 0
                || crate::object_class_bits(text) == crate::builtin_classes(py).str)
        {
            let bits = MoltObject::from_ptr(text).bits();
            inc_ref_bits(py, bits);
            bits
        } else {
            let bytes = if let Some(text) = text {
                std::slice::from_raw_parts(crate::string_bytes(text), crate::string_len(text))
            } else {
                let name = crate::obj_from_bits(crate::class_name_bits(class))
                    .as_ptr()
                    .unwrap();
                let name =
                    std::slice::from_raw_parts(crate::string_bytes(name), crate::string_len(name));
                match name.iter().rposition(|byte| *byte == b'.') {
                    Some(end) => &name[..end],
                    None => b"builtins",
                }
            };
            let captured = crate::alloc_string(py, bytes);
            if captured.is_null() {
                return Err(());
            }
            MoltObject::from_ptr(captured).bits()
        };
        // No fallible work or callbacks after this point. Only a declaration
        // string is retired; actual instance descriptors keep their namespace edge.
        let retired = text.filter(|_| remove_declaration).map(|_| {
            ops::dict_remove_identity_with_hash_deferred(py, dictionary, entry.unwrap().0, hash)
                .expect("prepared live module declaration")
        });
        ClassReferenceSlot::NativeModule.initialize_owned(class, captured);
        Ok(retired)
    }
}

/// CPython's physical tp_name, distinct from public __name__/__qualname__.
/// Native constructors capture their module once; ordinary Python heap types
/// and renamed heap types use their current name without module qualification.
pub(crate) unsafe fn class_c_name_bits(py: &PyToken<'_>, class: *mut u8) -> Result<u64, ()> {
    unsafe {
        if class_declares(class, ClassDeclaration::StructSequence) {
            let name = super::layout::class_native_name_bits(class);
            inc_ref_bits(py, name);
            return Ok(name);
        }
        let name = crate::class_name_bits(class);
        let module = ClassReferenceSlot::NativeModule.load(class);
        if module == 0
            || (!class_is_heap_type(class)
                && crate::object::ops_format::string_obj_matches_bytes(
                    crate::obj_from_bits(module),
                    b"builtins",
                ))
        {
            inc_ref_bits(py, name);
            return Ok(name);
        }
        let mut bytes =
            crate::object::ops_format::string_obj_bytes(crate::obj_from_bits(module)).ok_or(())?;
        let name =
            crate::object::ops_format::string_obj_bytes(crate::obj_from_bits(name)).ok_or(())?;
        // Static C declarations may retain a qualified creation spelling.
        // Their public short component is the part after the final dot.
        let short = if class_is_heap_type(class) {
            name.as_slice()
        } else {
            name.rsplit(|byte| *byte == b'.').next().unwrap_or(&name)
        };
        bytes.push(b'.');
        bytes.extend_from_slice(short);
        let result = crate::alloc_string(py, &bytes);
        if result.is_null() {
            Err(())
        } else {
            Ok(MoltObject::from_ptr(result).bits())
        }
    }
}

/// Borrow the exact class's module: immutable static declaration or own heap
/// namespace. Module values never inherit or invoke their descriptor protocol.
pub(crate) unsafe fn class_module_bits(
    py: &PyToken<'_>,
    class: *mut u8,
) -> Result<Option<u64>, ()> {
    unsafe {
        if !class_is_heap_type(class) {
            let module = ClassReferenceSlot::NativeModule.load(class);
            assert_ne!(module, 0, "static class module declaration is not sealed");
            return Ok(Some(module));
        }
        let dictionary = crate::obj_from_bits(crate::class_dict_bits(class))
            .as_ptr()
            .unwrap();
        let key = crate::NameId::DunderModule.owned_bits(py).ok_or(())?;
        let _key = crate::PtrDropGuard::preserving(py, crate::obj_from_bits(key).as_ptr().unwrap());
        crate::dict_get_in_place(py, dictionary, key)
    }
}

/// Capture the internal doc once at class birth. Store an exact string, not
/// the possibly callback-bearing str subclass from the public namespace. A NUL
/// terminates CPython's copied tp_doc; absence is a captured None, never a later
/// invitation to read mutable __doc__ again. Like PyType_Ready's
/// type_dict_set_doc, a namespace without `__doc__` gains `__doc__ = None` here,
/// once, on every class-birth path; the class body never sees a default.
pub(crate) unsafe fn class_capture_creation_doc(py: &PyToken<'_>, class: *mut u8) -> bool {
    unsafe {
        if ClassReferenceSlot::CreationDoc.load(class) != 0 {
            return true;
        }
        let Some(dictionary) = crate::obj_from_bits(crate::class_dict_bits(class)).as_ptr() else {
            return false;
        };
        let doc = crate::object::ops::dict_get_str_bytes_borrowed(
            py,
            dictionary,
            crate::NameId::DunderDoc.as_c_str().to_bytes(),
        );
        if crate::exception_pending(py) {
            return false;
        }
        if doc.is_none() {
            let Some(key) = crate::NameId::DunderDoc.owned_bits(py) else {
                return false;
            };
            let _key = crate::PtrDropGuard::new(py, crate::obj_from_bits(key).as_ptr().unwrap());
            if !crate::dict_set_in_place(py, dictionary, key, MoltObject::none().bits()) {
                return false;
            }
        }
        let captured = if let Some(doc) = doc
            .and_then(|bits| crate::obj_from_bits(bits).as_ptr())
            .filter(|ptr| crate::object_type_id(*ptr) == crate::TYPE_ID_STRING)
        {
            if !crate::object::ops_string::require_strict_utf8(py, MoltObject::from_ptr(doc).bits())
            {
                return false;
            }
            let bytes =
                std::slice::from_raw_parts(crate::string_bytes(doc), crate::string_len(doc));
            let end = bytes
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(bytes.len());
            let copy = crate::alloc_string(py, &bytes[..end]);
            if copy.is_null() {
                return false;
            }
            MoltObject::from_ptr(copy).bits()
        } else {
            MoltObject::none().bits()
        };
        ClassReferenceSlot::CreationDoc.initialize_owned(class, captured);
        true
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum ClassReferenceRelease {
    Cycle,
    Terminal,
}

impl ClassReferenceSlot {
    const DICTIONARIES: [Self; 2] = [Self::Dictionary, Self::InstanceDictionary];

    /// A class may be cleared before an instance in the same cyclic isolate.
    /// Keep physical storage and non-cyclic identity alive until the last
    /// instance releases its class edge. MRO owns the class itself; mutable
    /// namespaces and annotation callbacks can close arbitrary cycles.
    const fn released_by(self, phase: ClassReferenceRelease) -> bool {
        match self {
            Self::Mro
            | Self::Dictionary
            | Self::InstanceDictionary
            | Self::DataclassInitTemplate
            | Self::Constructor => true,
            Self::Name
            | Self::Qualname
            | Self::Bases
            | Self::SlotDeclaration
            | Self::FieldLayout
            | Self::CreationDoc
            | Self::NativeModule
            | Self::StructSequence => {
                matches!(phase, ClassReferenceRelease::Terminal)
            }
        }
    }

    #[inline]
    unsafe fn present(self, ptr: *mut u8) -> bool {
        self != Self::StructSequence
            || unsafe { class_declares(ptr, ClassDeclaration::StructSequence) }
    }

    #[inline]
    unsafe fn pointer(self, ptr: *mut u8) -> *mut u64 {
        unsafe { ptr.cast::<u64>().add(self as usize) }
    }

    /// `ptr` must address a live class payload and its caller must have read
    /// custody. No Rust borrow is held across reference release or callbacks.
    #[inline]
    pub(crate) unsafe fn load(self, ptr: *mut u8) -> u64 {
        unsafe {
            if self.present(ptr) {
                *self.pointer(ptr)
            } else {
                0
            }
        }
    }

    /// Initialize an unpublished field, consuming one owned reference. Its
    /// storage must not already contain an owned value.
    #[inline]
    pub(crate) unsafe fn initialize_owned(self, ptr: *mut u8, bits: u64) {
        unsafe {
            if self.present(ptr) {
                self.pointer(ptr).write(bits);
            } else {
                assert_eq!(bits, 0, "absent class tail cannot own a reference");
            }
        };
    }

    /// Transfer `bits` into the field and return its displaced owned reference.
    /// The caller must hold the GIL and release the returned edge, including
    /// when old and new identities are equal (they are two ownership claims).
    #[inline]
    pub(crate) unsafe fn exchange_owned(self, ptr: *mut u8, bits: u64) -> u64 {
        crate::gil_assert();
        unsafe {
            if self.present(ptr) {
                self.pointer(ptr).replace(bits)
            } else {
                assert!(bits == 0 || crate::obj_from_bits(bits).is_none());
                0
            }
        }
    }

    #[inline]
    pub(crate) unsafe fn replace_borrowed(self, py: &PyToken<'_>, ptr: *mut u8, bits: u64) {
        crate::gil_assert();
        assert!(unsafe { self.present(ptr) } || bits == 0);
        if unsafe { self.load(ptr) } == bits {
            return;
        }
        inc_ref_bits(py, bits);
        let old = unsafe { self.exchange_owned(ptr, bits) };
        dec_ref_bits(py, old);
    }

    #[inline]
    pub(crate) unsafe fn take(self, ptr: *mut u8) -> u64 {
        unsafe { self.exchange_owned(ptr, MoltObject::none().bits()) }
    }
}

/// Physical dictionary for the generic object attribute primitive. Type lookup
/// and tp_dict continue to use Dictionary regardless of semantic origin. No
/// allocation, namespace publication, or cache invalidation occurs here.
pub(crate) unsafe fn class_generic_dict_bits_ptr(class: *mut u8) -> *mut u64 {
    unsafe {
        assert_eq!(crate::object_type_id(class), crate::TYPE_ID_TYPE);
        let slot = if class_is_heap_type(class) {
            ClassReferenceSlot::Dictionary
        } else {
            ClassReferenceSlot::InstanceDictionary
        };
        slot.pointer(class)
    }
}

/// Publish the phase's complete empty state before returning any owned edge.
/// Traversal, GC clear and terminal destruction share the same slot authority;
/// cycle collection must not retire metadata needed to destroy live instances.
pub(crate) unsafe fn detach_class_references(
    ptr: *mut u8,
    phase: ClassReferenceRelease,
) -> [u64; ClassReferenceSlot::ALL.len()] {
    let detached = ClassReferenceSlot::ALL.map(|slot| {
        if slot.released_by(phase) {
            unsafe { slot.take(ptr) }
        } else {
            MoltObject::none().bits()
        }
    });
    if ClassReferenceSlot::Bases.released_by(phase) {
        // The detached tuple stays owned until the caller releases it.
        let bases = ClassReferenceSlot::ALL
            .iter()
            .position(|&slot| slot == ClassReferenceSlot::Bases)
            .map_or(0, |index| detached[index]);
        unsafe { super::class_subclasses::forget(ptr, bases) };
    }
    // Retired methods must not remain callable through class/attribute caches.
    // No callbacks can run until the caller releases the detached references.
    if detached
        .iter()
        .any(|&bits| bits != 0 && !crate::obj_from_bits(bits).is_none())
    {
        unsafe { super::layout::class_bump_layout_version(ptr) };
    }
    detached
}

/// Clear callback-bearing class contents while preserving its name, metaclass,
/// hierarchy and physical layout. Declaration/cache facts commit before any
/// displaced value can reenter Python. A callback may repopulate the class;
/// the owning retirement transaction must reach quiescence before identity
/// detachment, not assume a single pass is terminal.
pub(crate) unsafe fn clear_class_runtime_contents(py: &PyToken<'_>, ptr: *mut u8) {
    unsafe {
        // Empty every physical dictionary before releasing any displaced
        // entry: namespace and generic-dictionary callbacks may observe or
        // repopulate either owner during the same retirement transaction.
        let dictionaries = ClassReferenceSlot::DICTIONARIES.map(|slot| {
            crate::obj_from_bits(slot.load(ptr)).as_ptr().map(|dict| {
                assert_eq!(crate::object_type_id(dict), crate::TYPE_ID_DICT);
                crate::object::ops::dict_clear_deferred(py, dict)
                    .expect("runtime class dictionary must be mutable storage")
            })
        });
        let constructor = ClassReferenceSlot::Constructor.take(ptr);
        super::class_refresh_declared_finalizer_flag(py, ptr);
        super::layout::class_bump_layout_version(ptr);
        drop(dictionaries);
        dec_ref_bits(py, constructor);
    }
}

pub(crate) unsafe fn class_runtime_contents_empty(ptr: *mut u8) -> bool {
    unsafe {
        ClassReferenceSlot::DICTIONARIES.into_iter().all(|slot| {
            crate::obj_from_bits(slot.load(ptr))
                .as_ptr()
                .is_none_or(|dict| crate::dict_len(dict) == 0)
        }) && crate::obj_from_bits(ClassReferenceSlot::Constructor.load(ptr))
            .as_ptr()
            .is_none_or(|new| crate::object_type_id(new) == crate::TYPE_ID_TYPE)
    }
}

/// Eligibility is used only on declared runtime-owned class anchor surfaces,
/// never as a reason to retire arbitrary immutable classes found in the heap.
pub(crate) fn is_canonical_runtime_class(py: &PyToken<'_>, bits: u64) -> bool {
    crate::obj_from_bits(bits)
        .as_ptr()
        .is_some_and(|ptr| unsafe {
            crate::object_type_id(ptr) == crate::TYPE_ID_TYPE
                && crate::object_class_bits(ptr) == crate::builtin_classes(py).type_obj
                && (crate::is_builtin_class_bits(py, bits)
                    || class_declares(ptr, ClassDeclaration::BuiltinException)
                    // stat_result is a mutable heap type, but its private
                    // runtime cache remains the canonical native provider owner.
                    // This exact owner stays published until retirement ends.
                    || bits
                        == crate::runtime_state(py)
                            .types
                            .stat_result_class
                            .load(std::sync::atomic::Ordering::Acquire)
                    || super::class_is_immutable(py, ptr))
        })
}

struct RetiringClass<'guard> {
    bits: u64,
    owner: crate::PtrDropGuard<'guard>,
}

/// Pins the complete canonical class cohort across callback-capable teardown.
/// The ordinary RC/GC lifecycle of user classes is deliberately not intercepted.
pub(crate) struct RuntimeClassRetirement<'guard> {
    classes: Vec<RetiringClass<'guard>>,
}

impl<'guard> RuntimeClassRetirement<'guard> {
    pub(crate) fn new() -> Self {
        Self {
            classes: Vec::new(),
        }
    }

    pub(crate) fn include(
        &mut self,
        py: &'guard PyToken<'guard>,
        roots: impl IntoIterator<Item = u64>,
    ) -> bool {
        let mut added = Vec::new();
        for bits in roots {
            if bits == 0
                || crate::obj_from_bits(bits).is_none()
                || self.classes.iter().any(|class| class.bits == bits)
            {
                continue;
            }
            assert!(
                is_canonical_runtime_class(py, bits),
                "noncanonical class entered runtime retirement: bits={bits:#x}, \
                 builtin={}, object_header(type_id, metaclass, immutable)={:?}",
                crate::is_builtin_class_bits(py, bits),
                crate::obj_from_bits(bits).as_ptr().map(|ptr| unsafe {
                    (
                        crate::object_type_id(ptr),
                        crate::object_class_bits(ptr),
                        super::class_is_immutable(py, ptr),
                    )
                })
            );
            let ptr = crate::obj_from_bits(bits)
                .as_ptr()
                .expect("canonical class pointer");
            assert!(
                !unsafe { super::object_has_finalizer(py, ptr) },
                "canonical runtime class acquired a metaclass finalizer"
            );
            // Allocate before claiming the new owner. Existing pins are RAII
            // roots even if a later validation or callback fails.
            self.classes.reserve(1);
            added.reserve(1);
            inc_ref_bits(py, bits);
            self.classes.push(RetiringClass {
                bits,
                owner: crate::PtrDropGuard::new(py, ptr),
            });
            unsafe { super::class_begin_runtime_retirement(ptr) };
            added.push(super::gc::GcNode::Runtime(crate::PtrSlot(ptr)));
        }
        // Admission is closed for the whole added cohort before any callback.
        // The canonical weakref primitive nulls all target links before invoking
        // surviving callbacks, without holding registry locks across Python.
        let changed = !added.is_empty();
        if changed {
            super::weakref::weakref_end_links(
                py,
                added.iter().copied(),
                super::weakref::WeakClear::All,
                |_| false,
            )
            .run(py);
            // Factories and schema/cache enumeration need not share an order.
            // The sealed MRO orders descendants before bases without another
            // declaration table, matching CPython's static-type retirement.
            self.classes.sort_by_key(|class| {
                let ptr = crate::obj_from_bits(class.bits).as_ptr().unwrap();
                let depth = crate::obj_from_bits(unsafe { ClassReferenceSlot::Mro.load(ptr) })
                    .as_ptr()
                    .map_or(0, |mro| unsafe { super::seq_access::len(mro) });
                std::cmp::Reverse(depth)
            });
        }
        changed
    }

    pub(crate) fn clear_contents(&self, py: &'guard PyToken<'guard>, through: ClassOrigin) -> bool {
        let mut changed = false;
        // Heap namespaces may contain ordinary Python callback owners (for
        // example ExceptionGroup attributes). Drain them while static builtin
        // method namespaces remain available. Later static passes still revisit
        // heap namespaces to retire any republished owners.
        for origin in [ClassOrigin::Heap, ClassOrigin::Static] {
            if origin == ClassOrigin::Static && through == ClassOrigin::Heap {
                break;
            }
            for class in &self.classes {
                let ptr = crate::obj_from_bits(class.bits).as_ptr().unwrap();
                if unsafe { class_is_heap_type(ptr) } != (origin == ClassOrigin::Heap) {
                    continue;
                }
                if !unsafe { class_runtime_contents_empty(ptr) } {
                    changed = true;
                    unsafe { clear_class_runtime_contents(py, ptr) };
                }
            }
        }
        changed
    }

    /// Retire C aliases only after both thread-state owner domains have drained.
    /// Native owners and saved C errors cannot be indexed through ManagedView;
    /// their ordinary release must finish before any C identity is invalidated.
    pub(crate) fn retire_projections(
        &self,
        py: &'guard PyToken<'guard>,
        drained: &molt_cpython_abi::api::object::DrainedRuntimeShutdownThreadState<'_>,
    ) -> bool {
        let state = crate::runtime_state(py);
        if self.has_native_owners(py)
            || !drained.permits_projection_retirement(
                state.identity(),
                crate::state::runtime_state::owns_process_cpython_state(state),
            )
            || self.has_isolate_owners(py)
        {
            return false;
        }
        let roots: Vec<_> = self.classes.iter().map(|class| class.bits).collect();
        molt_cpython_abi::bridge::GLOBAL_BRIDGE.retire_runtime_type_views(&roots)
    }

    fn has_isolate_owners(&self, py: &'guard PyToken<'guard>) -> bool {
        crate::state::runtime_state::owns_process_cpython_state(crate::runtime_state(py))
            && crate::object::gc::gc_has_live_isolate_owners()
    }

    fn has_native_owners(&self, py: &'guard PyToken<'guard>) -> bool {
        let state = crate::runtime_state(py);
        if crate::state::runtime_state::owns_process_cpython_state(state) {
            crate::object::gc::gc_has_live_native_nodes()
        } else {
            crate::object::gc::gc_has_live_native_nodes_for(state)
        }
    }

    fn retained_thread_states(&self, py: &'guard PyToken<'guard>) -> usize {
        let state = crate::runtime_state(py);
        if crate::state::runtime_state::owns_process_cpython_state(state) {
            molt_cpython_abi::api::object::runtime_retained_thread_state_count()
        } else {
            molt_cpython_abi::api::object::runtime_retained_thread_state_count_for(state.identity())
        }
    }

    pub(crate) fn contents_empty(&self) -> bool {
        self.classes.iter().all(|class| unsafe {
            class_runtime_contents_empty(crate::obj_from_bits(class.bits).as_ptr().unwrap())
        })
    }

    pub(crate) fn detach_identities(&self, py: &'guard PyToken<'guard>) {
        assert!(
            self.contents_empty(),
            "class contents survived final callback drain"
        );
        // Validate the whole remaining graph before removing even one identity.
        // Only exact non-callback metadata and pinned cohort edges may reach
        // this tail; immutability by itself says nothing about owned referents.
        for class in &self.classes {
            let ptr = crate::obj_from_bits(class.bits).as_ptr().unwrap();
            let metaclass = unsafe { crate::object_class_bits(ptr) };
            assert!(
                self.contains(metaclass),
                "retiring metaclass is outside the pinned cohort"
            );
            for slot in ClassReferenceSlot::ALL {
                let bits = unsafe { slot.load(ptr) };
                if bits == 0 || crate::obj_from_bits(bits).is_none() {
                    continue;
                }
                unsafe {
                    match slot {
                        ClassReferenceSlot::Name
                        | ClassReferenceSlot::Qualname
                        | ClassReferenceSlot::CreationDoc
                        | ClassReferenceSlot::NativeModule => {
                            self.assert_exact_metadata(py, bits, crate::TYPE_ID_STRING);
                        }
                        ClassReferenceSlot::Dictionary | ClassReferenceSlot::InstanceDictionary => {
                            let dict = self.assert_exact_metadata(py, bits, crate::TYPE_ID_DICT);
                            assert!(crate::dict_len(dict) == 0);
                        }
                        ClassReferenceSlot::Constructor => {
                            assert!(
                                self.contains(bits),
                                "retiring constructor escapes pinned cohort"
                            );
                        }
                        ClassReferenceSlot::Bases | ClassReferenceSlot::Mro => {
                            let tuple = self.assert_exact_metadata(py, bits, crate::TYPE_ID_TUPLE);
                            super::seq_access::with_borrowed(tuple, |bases| {
                                for &base in bases {
                                    assert!(
                                        self.contains(base),
                                        "retiring hierarchy escapes pinned cohort"
                                    );
                                }
                            });
                        }
                        ClassReferenceSlot::SlotDeclaration => {
                            self.assert_exact_metadata(py, bits, crate::TYPE_ID_TUPLE);
                            let (names, _) = super::layout::slot_record_parts(bits);
                            if !crate::obj_from_bits(names).is_none() {
                                let names =
                                    self.assert_exact_metadata(py, names, crate::TYPE_ID_TUPLE);
                                super::seq_access::with_immutable_tuple_slice(names, |names| {
                                    for &name in names {
                                        self.assert_exact_metadata(py, name, crate::TYPE_ID_STRING);
                                    }
                                })
                                .expect("retiring slot names must be an exact tuple");
                            }
                        }
                        ClassReferenceSlot::StructSequence => {
                            crate::builtins::structseq::assert_spec_shape(bits);
                        }
                        ClassReferenceSlot::DataclassInitTemplate => {
                            panic!("native retirement cohort contains a Python dataclass template");
                        }
                        ClassReferenceSlot::FieldLayout => {
                            self.assert_exact_metadata(py, bits, crate::TYPE_ID_TUPLE);
                            let (map, rows) = super::class_layout::projection_parts(bits);
                            if !crate::obj_from_bits(map).is_none() {
                                let dict = self.assert_exact_metadata(py, map, crate::TYPE_ID_DICT);
                                for row in crate::dict_live_entries(dict) {
                                    let pair = [row.key, row.value];
                                    self.assert_exact_metadata(py, pair[0], crate::TYPE_ID_STRING);
                                    assert!(crate::obj_from_bits(pair[1]).as_int().is_some());
                                }
                            }
                            let rows = self.assert_exact_metadata(py, rows, crate::TYPE_ID_TUPLE);
                            super::seq_access::with_immutable_tuple_slice(rows, |rows| {
                                for row in super::class_layout::field_rows(rows) {
                                    let field = super::class_layout::decode_row(row);
                                    if field.kind.is_intrinsic() {
                                        assert!(crate::obj_from_bits(field.name).is_none());
                                    } else {
                                        self.assert_exact_metadata(
                                            py,
                                            field.name,
                                            crate::TYPE_ID_STRING,
                                        );
                                    }
                                }
                            })
                            .expect("retiring physical rows must be a tuple");
                        }
                    }
                }
            }
        }
        assert!(
            !self.has_isolate_owners(py),
            "isolate owners survived the last callback drain before class retirement"
        );
        // Managed views and all incoming projection aliases were retired in
        // the callback-capable fixed point, before reaching this sealed tail.
        if self.has_native_owners(py) {
            let state = crate::runtime_state(py);
            let scope =
                (!crate::state::runtime_state::owns_process_cpython_state(state)).then_some(state);
            // The survivors go on their own line: the lifecycle failure line
            // below is a stable contract (runtime descendant receipts).
            eprintln!(
                "molt runtime retirement survivors: {}",
                crate::object::gc::gc_live_native_node_summary(scope, 16)
            );
            panic!("native owners survived the last callback drain before class retirement");
        }
        assert_eq!(
            self.retained_thread_states(py),
            0,
            "C thread-state owners survived the last callback drain before class retirement"
        );
        for class in &self.classes {
            assert!(
                !molt_cpython_abi::bridge::GLOBAL_BRIDGE.has_managed_type_view(class.bits),
                "managed class projection survived the shutdown callback drain"
            );
        }
        for class in &self.classes {
            crate::class_break_cycles(py, class.bits);
        }
    }

    fn contains(&self, bits: u64) -> bool {
        self.classes.iter().any(|class| class.bits == bits)
    }

    unsafe fn assert_exact_metadata(
        &self,
        py: &'guard PyToken<'guard>,
        bits: u64,
        type_id: u32,
    ) -> *mut u8 {
        let ptr = crate::obj_from_bits(bits)
            .as_ptr()
            .expect("runtime class metadata must be heap-backed");
        unsafe {
            assert_eq!(
                crate::object_type_id(ptr),
                type_id,
                "unexpected runtime class metadata representation"
            );
            let class = crate::object_class_bits(ptr);
            let builtins = crate::builtin_classes(py);
            let expected = match type_id {
                crate::TYPE_ID_STRING => builtins.str,
                crate::TYPE_ID_TUPLE => builtins.tuple,
                crate::TYPE_ID_DICT => builtins.dict,
                _ => unreachable!("unknown class metadata representation"),
            };
            // Bootstrap-owned exact primitives can have no explicit class edge.
            assert!(
                class == 0 || class == expected,
                "runtime class metadata acquired a callback-capable subclass"
            );
            assert!(
                !super::object_has_finalizer(py, ptr),
                "runtime class metadata acquired a finalizer"
            );
        }
        ptr
    }

    pub(crate) fn release_pins(mut self, py: &'guard PyToken<'guard>) {
        for class in &mut self.classes {
            // The callback-free tail already owns the GIL; do not reenter a
            // public ABI decref wrapper and acquire a fresh thread-state record.
            class.owner.release();
            dec_ref_bits(py, class.bits);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtins::functions::alloc_runtime_function_obj;
    use molt_codegen_abi::ClassScalarSlot;
    use std::sync::atomic::{AtomicU64, Ordering};

    static OBSERVED_CLASS: AtomicU64 = AtomicU64::new(0);
    static EXPECTED_ANNOTATIONS: AtomicU64 = AtomicU64::new(0);
    static CALLBACK_OBSERVATIONS: AtomicU64 = AtomicU64::new(0);

    // Observe storage without materializing missing annotations during retirement.
    fn namespace_annotations(py: &PyToken<'_>, class: *mut u8) -> u64 {
        unsafe {
            let dict = crate::obj_from_bits(crate::class_dict_bits(class))
                .as_ptr()
                .unwrap();
            crate::object::ops::dict_get_str_bytes_borrowed(py, dict, b"__annotations__")
                .or_else(|| {
                    crate::object::ops::dict_get_str_bytes_borrowed(
                        py,
                        dict,
                        b"__annotations_cache__",
                    )
                })
                .unwrap_or(0)
        }
    }

    fn set_annotations(py: &PyToken<'_>, class: u64, value: Option<u64>) {
        let name = crate::dynamic_attr_name_bits(py, b"__annotations__").unwrap();
        match value {
            Some(value) => {
                crate::molt_set_attr_name_attached_body(py, class, name, value);
            }
            None => {
                crate::molt_del_attr_name_attached_body(py, class, name);
            }
        }
        dec_ref_bits(py, name);
        assert!(!crate::exception_pending(py));
    }

    extern "C" fn inspect_replacement(__context: u64, _self_bits: u64) -> u64 {
        assert_eq!(
            __context,
            crate::state::molt_attached_context(),
            "Python callback context identity"
        );
        let __py = unsafe { crate::PyToken::from_attached_context(__context) };

        {
            let py = __py;
            let owner = crate::obj_from_bits(OBSERVED_CLASS.load(Ordering::SeqCst))
                .as_ptr()
                .expect("test class remains pinned");
            let expected = EXPECTED_ANNOTATIONS.load(Ordering::SeqCst);
            let published = namespace_annotations(py, owner);
            let name = unsafe { ClassReferenceSlot::Name.load(owner) };
            let metaclass = unsafe { crate::object_class_bits(owner) };
            if published == expected
                && (expected != 0 || unsafe { class_runtime_contents_empty(owner) })
                && name != 0
                && !crate::obj_from_bits(name).is_none()
                && metaclass == crate::builtin_classes(py).type_obj
                && unsafe { ClassReferenceSlot::Mro.load(owner) } != MoltObject::none().bits()
            {
                CALLBACK_OBSERVATIONS.fetch_add(1, Ordering::SeqCst);
            }
            MoltObject::none().bits()
        }
    }

    fn user_class(py: &PyToken<'_>, name: &[u8]) -> u64 {
        let name = crate::dynamic_attr_name_bits(py, name).unwrap();
        let class = crate::molt_class_new_attached_body(py, name);
        crate::molt_class_set_base_attached_body(py, class, crate::builtin_classes(py).object);
        let ptr = crate::obj_from_bits(class).as_ptr().unwrap();
        unsafe { crate::object::class_finish_definition(py, ptr) }.expect("seal test class");
        dec_ref_bits(py, name);
        assert!(!crate::exception_pending(py));
        class
    }

    fn callback_class(py: &PyToken<'_>) -> u64 {
        let class = user_class(py, b"ClassReferenceReleaseObserver");
        let key = crate::dynamic_attr_name_bits(py, b"__del__").unwrap();
        let function = alloc_runtime_function_obj(py, test_fn_ref!(inspect_replacement), 1);
        assert!(!function.is_null());
        let function = MoltObject::from_ptr(function).bits();
        crate::molt_set_attr_name_attached_body(py, class, key, function);
        dec_ref_bits(py, function);
        dec_ref_bits(py, key);
        assert!(!crate::exception_pending(py));
        class
    }

    fn callback_instance(py: &PyToken<'_>, class: u64) -> u64 {
        let class_ptr = crate::obj_from_bits(class)
            .as_ptr()
            .expect("callback class");
        let instance = unsafe { crate::alloc_instance_for_class(py, class_ptr) };
        assert!(crate::obj_from_bits(instance).as_ptr().is_some());
        instance
    }

    #[test]
    fn class_replacement_retains_incoming_alias_before_displaced_dictionary_finalizes() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let owner = user_class(py, b"ClassReferenceReplacementOwner");
            let owner_ptr = crate::obj_from_bits(owner).as_ptr().unwrap();
            let observer_class = callback_class(py);
            let observer = callback_instance(py, observer_class);
            let incoming_ptr = crate::alloc_dict_with_pairs(py, &[]);
            assert!(!incoming_ptr.is_null());
            let incoming = MoltObject::from_ptr(incoming_ptr).bits();
            let key = MoltObject::from_int(1).bits();
            let old_ptr = crate::alloc_dict_with_pairs(
                py,
                &[key, incoming, MoltObject::from_int(2).bits(), observer],
            );
            assert!(!old_ptr.is_null());
            let old = MoltObject::from_ptr(old_ptr).bits();
            set_annotations(py, owner, Some(old));
            dec_ref_bits(py, old);
            dec_ref_bits(py, observer);
            dec_ref_bits(py, incoming); // now borrowed only through the outgoing dictionary
            OBSERVED_CLASS.store(owner, Ordering::SeqCst);
            EXPECTED_ANNOTATIONS.store(incoming, Ordering::SeqCst);
            CALLBACK_OBSERVATIONS.store(0, Ordering::SeqCst);
            set_annotations(py, owner, Some(incoming));
            assert_eq!(CALLBACK_OBSERVATIONS.load(Ordering::SeqCst), 1);
            assert_eq!(namespace_annotations(py, owner_ptr), incoming);
            assert_eq!(
                unsafe { (*crate::header_from_obj_ptr(incoming_ptr)).ref_count_snapshot() },
                1
            );
            set_annotations(py, owner, None);
            dec_ref_bits(py, owner);
            dec_ref_bits(py, observer_class);
            OBSERVED_CLASS.store(0, Ordering::SeqCst);
        });
    }

    #[test]
    fn class_content_retirement_keeps_identity_live_for_namespace_and_annotation_callbacks() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            let owner = user_class(py, b"ClassContentRetirementOwner");
            let owner_ptr = crate::obj_from_bits(owner).as_ptr().unwrap();
            let observer_class = callback_class(py);
            let annotation = callback_instance(py, observer_class);
            let namespace = callback_instance(py, observer_class);
            let key = crate::dynamic_attr_name_bits(py, b"payload").unwrap();
            crate::molt_set_attr_name_attached_body(py, owner, key, namespace);
            set_annotations(py, owner, Some(annotation));
            dec_ref_bits(py, annotation);
            dec_ref_bits(py, namespace);
            // Static generic storage must empty with the namespace before
            // either dictionary releases its callback-bearing entries.
            assert!(unsafe { ClassSemanticPolicy::static_type(true).apply(py, owner_ptr) });
            let generic = callback_instance(py, observer_class);
            let retired = unsafe {
                crate::object::field_storage::set_item_deferred(py, owner_ptr, key, generic)
            }
            .expect("static generic dictionary insertion");
            drop(retired);
            dec_ref_bits(py, generic);
            dec_ref_bits(py, key);
            OBSERVED_CLASS.store(owner, Ordering::SeqCst);
            EXPECTED_ANNOTATIONS.store(0, Ordering::SeqCst);
            CALLBACK_OBSERVATIONS.store(0, Ordering::SeqCst);
            unsafe { clear_class_runtime_contents(py, owner_ptr) };
            assert_eq!(CALLBACK_OBSERVATIONS.load(Ordering::SeqCst), 3);
            assert!(unsafe { class_runtime_contents_empty(owner_ptr) });
            assert!(!crate::exception_pending(py));
            dec_ref_bits(py, owner);
            dec_ref_bits(py, observer_class);
            OBSERVED_CLASS.store(0, Ordering::SeqCst);
        });
    }

    #[test]
    fn class_generic_dictionary_aliases_only_heap_namespace_and_owns_each_edge_once() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let key = crate::dynamic_attr_name_bits(py, b"generic_payload").unwrap();
                for is_static in [false, true] {
                    let owner = user_class(py, b"GenericDictionaryOwner");
                    let ptr = crate::obj_from_bits(owner).as_ptr().unwrap();
                    if is_static {
                        assert!(ClassSemanticPolicy::static_type(true).apply(py, ptr));
                    }
                    let namespace = ClassReferenceSlot::Dictionary.load(ptr);
                    assert_eq!(ClassReferenceSlot::InstanceDictionary.load(ptr), 0);
                    assert_eq!(
                        class_generic_dict_bits_ptr(ptr),
                        if is_static {
                            ClassReferenceSlot::InstanceDictionary.pointer(ptr)
                        } else {
                            ClassReferenceSlot::Dictionary.pointer(ptr)
                        }
                    );
                    assert_eq!(
                        crate::object::instance_dict_bits_ptr(ptr),
                        class_generic_dict_bits_ptr(ptr)
                    );
                    let version = crate::class_layout_version_bits(ptr);
                    let value = MoltObject::from_int(71).bits();
                    let retired =
                        crate::object::field_storage::set_item_deferred(py, ptr, key, value)
                            .expect("generic class storage insertion");
                    drop(retired);
                    assert_eq!(crate::class_layout_version_bits(ptr), version);
                    let dictionary = crate::object::instance_dict_bits(ptr);
                    assert_eq!(dictionary == namespace, !is_static);
                    let namespace_ptr = crate::obj_from_bits(namespace).as_ptr().unwrap();
                    assert_eq!(
                        crate::dict_get_in_place(py, namespace_ptr, key).unwrap(),
                        (!is_static).then_some(value)
                    );
                    let result = crate::molt_object_getattribute_attached_body(py, owner, key);
                    assert_eq!(result, value);
                    dec_ref_bits(py, result);
                    assert!(!crate::exception_pending(py));

                    let dictionary_ptr = crate::obj_from_bits(dictionary).as_ptr().unwrap();
                    let mut edges: Vec<*mut u8> = Vec::new();
                    crate::object::heap_lifecycle::visit_owned_edges(py, ptr, &mut |child| {
                        edges.push(child)
                    });
                    assert_eq!(
                        edges
                            .iter()
                            .filter(|&&child| child == namespace_ptr)
                            .count(),
                        1
                    );
                    assert_eq!(
                        edges
                            .iter()
                            .filter(|&&child| child == dictionary_ptr)
                            .count(),
                        1
                    );
                    inc_ref_bits(py, dictionary);
                    let count = (*crate::header_from_obj_ptr(dictionary_ptr)).ref_count_snapshot();
                    assert_eq!(
                        crate::object::heap_lifecycle::try_clear_cycle_edges(py, ptr),
                        0
                    );
                    assert_eq!(
                        (*crate::header_from_obj_ptr(dictionary_ptr)).ref_count_snapshot(),
                        count - 1
                    );
                    assert_eq!(crate::object::instance_dict_bits(ptr), 0);
                    assert_eq!(
                        crate::object::heap_lifecycle::try_clear_cycle_edges(py, ptr),
                        0
                    );
                    assert_eq!(
                        (*crate::header_from_obj_ptr(dictionary_ptr)).ref_count_snapshot(),
                        count - 1
                    );
                    dec_ref_bits(py, owner);
                    assert_eq!(
                        (*crate::header_from_obj_ptr(dictionary_ptr)).ref_count_snapshot(),
                        count - 1
                    );
                    dec_ref_bits(py, dictionary);
                }
                dec_ref_bits(py, key);
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn static_module_capture_is_owned_traced_and_failure_atomic() {
        use crate::resource::{LimitedTracker, ResourceLimits, set_tracker};
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let key = crate::dynamic_attr_name_bits(py, b"__module__").unwrap();
                let declaration =
                    MoltObject::from_ptr(crate::alloc_string(py, b"declared.owner")).bits();
                let owner = user_class(py, b"UnqualifiedStatic");
                let class = crate::obj_from_bits(owner).as_ptr().unwrap();
                let dictionary = crate::obj_from_bits(crate::class_dict_bits(class))
                    .as_ptr()
                    .unwrap();
                assert!(crate::dict_set_in_place(py, dictionary, key, declaration));
                // Static bootstrap can run with an unrelated exception already
                // selected. Successful Result-based capture must preserve it.
                crate::raise_exception::<()>(
                    py,
                    BuiltinExc::ValueError,
                    "pending before static capture",
                );
                let pending = crate::exception_last_bits_noinc(py).unwrap();
                assert!(ClassSemanticPolicy::static_type(true).apply(py, class));
                assert_eq!(crate::exception_last_bits_noinc(py), Some(pending));
                crate::molt_exception_clear_attached_body(py);
                assert_eq!(class_module_bits(py, class), Ok(Some(declaration)));
                assert_eq!(crate::dict_get_in_place(py, dictionary, key), Ok(None));
                // The original namespace owner moved into the typed identity
                // slot. Traversal sees it, and dropping the class releases it.
                let mut edges = Vec::new();
                crate::object::heap_lifecycle::visit_owned_values(py, class, &mut |value| {
                    edges.push(value)
                });
                assert_eq!(
                    edges.iter().filter(|&&value| value == declaration).count(),
                    1
                );
                assert_eq!(
                    (*crate::header_from_obj_ptr(
                        crate::obj_from_bits(declaration).as_ptr().unwrap()
                    ))
                    .ref_count_snapshot(),
                    2
                );
                // Later instance descriptor publication must not replace the
                // captured class module; neither does repeated descriptor read.
                let roots = crate::builtin_classes(py);
                let root_dict = crate::obj_from_bits(crate::class_dict_bits(
                    crate::obj_from_bits(roots.type_obj).as_ptr().unwrap(),
                ))
                .as_ptr()
                .unwrap();
                let descriptor = crate::dict_get_in_place(py, root_dict, key)
                    .unwrap()
                    .unwrap();
                assert!(crate::dict_set_in_place(py, dictionary, key, descriptor));
                assert_eq!(class_module_bits(py, class), Ok(Some(declaration)));
                assert_eq!(
                    crate::dict_get_in_place(py, dictionary, key),
                    Ok(Some(descriptor))
                );
                clear_class_runtime_contents(py, class);
                crate::class_break_cycles(py, owner);
                dec_ref_bits(py, owner);
                assert_eq!(
                    (*crate::header_from_obj_ptr(
                        crate::obj_from_bits(declaration).as_ptr().unwrap()
                    ))
                    .ref_count_snapshot(),
                    1
                );

                let owner = user_class(py, b"native.pkg.FailedCapture");
                let class = crate::obj_from_bits(owner).as_ptr().unwrap();
                let dictionary = crate::obj_from_bits(crate::class_dict_bits(class))
                    .as_ptr()
                    .unwrap();
                assert!(crate::dict_set_in_place(py, dictionary, key, descriptor));
                set_tracker(Box::new(LimitedTracker::new(&ResourceLimits {
                    max_memory: Some(0),
                    ..Default::default()
                })));
                let reset = crate::test_support::restore_unlimited_tracker_on_drop();
                assert!(!ClassSemanticPolicy::static_type(true).apply(py, class));
                drop(reset);
                assert!(crate::exception_pending(py));
                crate::molt_exception_clear_attached_body(py);
                assert!(class_is_heap_type(class));
                assert!(!class_declares(
                    class,
                    ClassDeclaration::SemanticPolicySealed
                ));
                assert_eq!(ClassReferenceSlot::NativeModule.load(class), 0);
                assert_eq!(
                    crate::dict_get_in_place(py, dictionary, key),
                    Ok(Some(descriptor))
                );
                assert!(ClassSemanticPolicy::static_type(true).apply(py, class));
                let module = class_module_bits(py, class).unwrap().unwrap();
                assert_eq!(
                    crate::string_obj_to_owned(crate::obj_from_bits(module)).as_deref(),
                    Some("native.pkg")
                );
                assert_eq!(
                    crate::dict_get_in_place(py, dictionary, key),
                    Ok(Some(descriptor))
                );
                clear_class_runtime_contents(py, class);
                crate::class_break_cycles(py, owner);
                for bits in [owner, declaration, key] {
                    dec_ref_bits(py, bits);
                }
                assert!(!crate::exception_pending(py));
            }
        });
    }

    // Reference-slot laws use an actual typed header and owned payload extent,
    // without constructing a semantic class or registering these synthetic
    // references with GC. The last word is an ordinary-class neighbor or the
    // explicitly declared struct-sequence tail.
    #[repr(C)]
    struct ClassReferenceFixture {
        header: std::mem::MaybeUninit<crate::MoltHeader>,
        words: [u64; molt_codegen_abi::CLASS_PAYLOAD_WORDS + 1],
    }

    impl ClassReferenceFixture {
        fn new(fill: u64, has_tail: bool) -> Self {
            let mut fixture = Self {
                header: std::mem::MaybeUninit::zeroed(),
                words: [fill; molt_codegen_abi::CLASS_PAYLOAD_WORDS + 1],
            };
            unsafe {
                let header = fixture.header.as_mut_ptr();
                std::ptr::addr_of_mut!((*header).type_id).write(crate::TYPE_ID_TYPE);
                crate::MoltHeader::initialize_refcount_before_publication(header);
                crate::MoltHeader::initialize_flags_before_publication(header, 0);
                std::ptr::addr_of_mut!((*header).size_class).write(0);
                std::ptr::addr_of_mut!((*header).aux_kind).write(super::super::HeaderAuxKind::None);
                let ptr = fixture.words.as_mut_ptr().cast::<u8>();
                ClassScalarStorage::declarations(ptr).write(super::super::MoltAuxWord::new(0));
                if has_tail {
                    class_declare(ptr, ClassDeclaration::StructSequence);
                }
            }
            fixture
        }
    }

    #[test]
    fn ordinary_class_has_no_optional_reference_tail() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            // The extra sentinel is a neighbor, not padding owned by this class.
            let mut fixture = ClassReferenceFixture::new(0, false);
            let last = fixture.words.len() - 1;
            fixture.words[last] = 0x9ab1_3476;
            let ptr = fixture.words.as_mut_ptr().cast::<u8>();
            unsafe {
                assert_eq!(ClassReferenceSlot::StructSequence.load(ptr), 0);
                ClassReferenceSlot::StructSequence.initialize_owned(ptr, 0);
                assert_eq!(ClassReferenceSlot::StructSequence.take(ptr), 0);
            }
            assert_eq!(fixture.words[last], 0x9ab1_3476);
            assert_eq!(ClassScalarSlot::Definition as usize, 14);
            assert_eq!(ClassScalarSlot::NativeNext as usize, 15);
            assert_eq!(ClassScalarSlot::LifecyclePlan as usize, 16);
            assert_eq!(molt_codegen_abi::CLASS_PAYLOAD_WORDS, 19);
            assert_eq!(
                ClassReferenceSlot::StructSequence as usize,
                molt_codegen_abi::CLASS_PAYLOAD_WORDS
            );
        });
    }

    #[test]
    fn class_reference_family_detaches_every_owned_slot_without_touching_policy() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let mut fixture = ClassReferenceFixture::new(0xA54A, true);
            let words = &mut fixture.words;
            for (index, slot) in ClassReferenceSlot::ALL.into_iter().enumerate() {
                words[slot as usize] = MoltObject::from_int(index as i64).bits();
            }
            let ptr = words.as_mut_ptr().cast::<u8>();
            let old = unsafe { detach_class_references(ptr, ClassReferenceRelease::Terminal) };
            for (index, slot) in ClassReferenceSlot::ALL.into_iter().enumerate() {
                assert_eq!(old[index], MoltObject::from_int(index as i64).bits());
                assert_eq!(unsafe { slot.load(ptr) }, MoltObject::none().bits());
            }
            assert_eq!(words[4], 0xA54A + 1);
            assert_eq!(
                words[ClassScalarSlot::Declarations as usize],
                ClassDeclaration::StructSequence as u64,
            );
            for index in [
                8,
                9,
                ClassScalarSlot::Definition as usize,
                ClassScalarSlot::NativeNext as usize,
            ] {
                assert_eq!(words[index], 0xA54A);
            }
            // The fill's policy is unsealed, so the bump leaves no plan.
            assert_eq!(words[ClassScalarSlot::LifecyclePlan as usize], 0);
        });
    }

    #[test]
    fn class_reference_replacement_preserves_self_alias_and_transfers_distinct_owners() {
        let _transaction = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            // Exact class payload storage isolates edge ownership from the
            // semantic validation performed by each public class attribute.
            let mut fixture = ClassReferenceFixture::new(0, true);
            let ptr = fixture.words.as_mut_ptr().cast::<u8>();
            let value_ptr = crate::alloc_dict_with_pairs(py, &[]);
            assert!(!value_ptr.is_null());
            let value = MoltObject::from_ptr(value_ptr).bits();
            let count = || unsafe { (*crate::header_from_obj_ptr(value_ptr)).ref_count_snapshot() };
            let initial = count();
            for slot in ClassReferenceSlot::ALL {
                unsafe { slot.replace_borrowed(py, ptr, value) };
                assert_eq!(count(), initial + 1);
                unsafe { slot.replace_borrowed(py, ptr, value) };
                assert_eq!(count(), initial + 1, "same-identity replacement is neutral");
                inc_ref_bits(py, value);
                let displaced = unsafe { slot.exchange_owned(ptr, value) };
                dec_ref_bits(py, displaced);
                assert_eq!(
                    count(),
                    initial + 1,
                    "owned exchange consumes its input owner"
                );
                unsafe { slot.replace_borrowed(py, ptr, 0) };
                assert_eq!(count(), initial);
            }
            dec_ref_bits(py, value);
        });
    }
}
