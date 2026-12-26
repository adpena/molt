//! Native _typing provider. The interpreter owns classes and NoDefault. Values,
//! including deferred functions and their successful results, are ordinary GC
//! edges of the parameter or alias. No Python module is imported at publication.
//! Semantics: CPython v3.15.2 Objects/{typevarobject,unionobject}.c.
use super::native_descriptors::{
    NativeDescriptorFlavor, NativeDescriptorSpec, alloc_native_descriptor,
};
use super::{
    ClassSemanticPolicy, NativeDescriptorSelector, RuntimeClassLayout,
    RuntimeClassMethodSpec as Method, call_with_kwargs, configure_runtime_class_methods,
    init_cached_runtime_class_configured, set_class_method, types_state,
};
use crate::builtins::functions::RuntimeCallableRef;
use crate::builtins::functions::native_callable::{NativeCallableKind as Kind, NativeCallableSpec};
use crate::builtins::methods::{alloc_builtin_function, builtin_variadic_func_bits};
use crate::builtins::native_arguments::{NamedBinding, NativeArguments, bind_named_slots};
use crate::builtins::type_ops::type_of_bits;
use crate::object::ops_sys::runtime_target_minor;
use crate::object::{
    ObjectShapeId as Shape,
    class_storage::ClassSlotPolicy,
    layout::native_descriptor_operation,
    ops_format::{format_obj, format_obj_str, format_typing_constant},
    seq_access::pin_tuple,
};
use crate::*;
use molt_codegen_abi::{
    TypeParameterKind, TypingAliasPayload as Alias, TypingMember as Member,
    TypingParameterPayload as Parameter, TypingSinglePayload as Single,
};
use molt_runtime_core::ProtectedRuntimeValue as Owned;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn none() -> u64 {
    MoltObject::none().bits()
}
pub(super) fn retain(py: &PyToken<'_>, bits: u64) -> u64 {
    inc_ref_bits(py, bits);
    bits
}
pub(super) fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> Option<Owned<'a>> {
    let value = unsafe { Owned::from_owned_bits(py.core_token(), bits) };
    (!exception_pending(py)).then_some(value)
}
pub(super) fn allocated(ptr: *mut u8) -> u64 {
    if ptr.is_null() {
        none()
    } else {
        MoltObject::from_ptr(ptr).bits()
    }
}
pub(super) fn text(py: &PyToken<'_>, value: &str) -> u64 {
    if exception_pending(py) {
        return none();
    }
    allocated(alloc_string(py, value.as_bytes()))
}
pub(super) fn tuple(py: &PyToken<'_>, values: &[u64]) -> u64 {
    if exception_pending(py) {
        return none();
    }
    allocated(alloc_tuple(py, values))
}
pub(super) fn type_error<T: crate::builtins::exceptions::ExceptionSentinel>(
    py: &PyToken<'_>,
    message: &str,
) -> T {
    raise_exception(py, BuiltinExc::TypeError, message)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    TypeVar,
    ParamSpec,
    TypeVarTuple,
    Args,
    Kwargs,
    Alias,
    Generic,
    NoDefault,
    Constant,
}
use Class::{ParamSpec, TypeVar, TypeVarTuple};

impl Class {
    fn slot(self, py: &PyToken<'_>) -> &'static AtomicU64 {
        let s = types_state(py);
        match self {
            TypeVar => &s.typing_typevar,
            ParamSpec => &s.typing_paramspec,
            TypeVarTuple => &s.typing_typevartuple,
            Self::Args => &s.typing_args,
            Self::Kwargs => &s.typing_kwargs,
            Self::Alias => &s.typing_alias,
            Self::Generic => &s.typing_generic,
            Self::NoDefault => &s.typing_no_default_type,
            Self::Constant => &s.typing_constevaluator,
        }
    }
    fn name(self) -> NameId {
        match self {
            TypeVar => NameId::TypeVar,
            ParamSpec => NameId::ParamSpec,
            TypeVarTuple => NameId::TypeVarTuple,
            Self::Args => NameId::ParamSpecArgs,
            Self::Kwargs => NameId::ParamSpecKwargs,
            Self::Alias => NameId::TypeAliasType,
            Self::Generic => NameId::Generic,
            Self::NoDefault => NameId::NoDefaultType,
            Self::Constant => NameId::ConstEvaluator,
        }
    }
    fn matches(self, py: &PyToken<'_>, class: u64) -> bool {
        class != 0 && self.slot(py).load(Ordering::Acquire) == class
    }
    fn of(py: &PyToken<'_>, class: u64) -> Option<Self> {
        [
            TypeVar,
            ParamSpec,
            TypeVarTuple,
            Self::Args,
            Self::Kwargs,
            Self::Alias,
            Self::NoDefault,
            Self::Constant,
        ]
        .into_iter()
        .find(|kind| kind.matches(py, class))
    }
    fn class(self, py: &PyToken<'_>) -> u64 {
        let (bytes, shape) = match self {
            TypeVar | ParamSpec | TypeVarTuple => {
                (Parameter::INSTANCE_BYTES, Some(Shape::TypesTypingParameter))
            }
            Self::Alias => (Alias::INSTANCE_BYTES, Some(Shape::TypesTypingAlias)),
            Self::Generic => (
                std::mem::size_of::<molt_codegen_abi::InstanceDictTail>(),
                None,
            ),
            _ => (Single::INSTANCE_BYTES, Some(Shape::TypesTypingSingle)),
        };
        let layout = RuntimeClassLayout {
            semantics: match self {
                Self::Generic => ClassSemanticPolicy::heap(false, true),
                Self::Alias | Self::NoDefault => ClassSemanticPolicy::static_type(false),
                Self::Constant => ClassSemanticPolicy::heap(true, false).without_instances(),
                _ => ClassSemanticPolicy::heap(true, false),
            },
            native_module: match self {
                Self::NoDefault => None,
                Self::Constant => Some(NameId::PrivateTyping.as_str()),
                _ => Some(NameId::Typing.as_str()),
            },
            layout_size: bytes as i64,
            native_state: shape,
            native_slots: Some(ClassSlotPolicy {
                allows_dict: matches!(self, TypeVar | ParamSpec | TypeVarTuple),
                allows_weakref: matches!(
                    self,
                    TypeVar | ParamSpec | TypeVarTuple | Self::Args | Self::Kwargs
                ),
                variable_sized: false,
            }),
        };
        init_cached_runtime_class_configured(
            py,
            self.slot(py),
            self.name().as_str(),
            layout,
            |owner, dict| self.configure(py, owner, dict),
        )
    }
    fn configure(self, py: &PyToken<'_>, owner: u64, dict: *mut u8) -> bool {
        let minor = runtime_target_minor(py);
        SURFACE
            .iter()
            .filter(|row| row.since <= minor && row.classes.contains(&self))
            .all(|row| row.entry.install(py, owner, dict))
    }
}

/// One entry of a class namespace.
#[derive(Clone, Copy)]
enum Entry {
    /// A `PyMemberDef`.
    Slot(Member),
    /// A `PyGetSetDef` with no setter.
    Computed(Member),
    /// A `PyGetSetDef` with a setter.
    Writable(Member),
    Method(NameId, Kind, RuntimeCallableRef, u64),
    /// A callable that reads its own argument tuple and keywords.
    Variadic(NameId, Kind, RuntimeCallableRef),
    Unhashable,
}

/// `entry` belongs to `classes` from CPython 3.`since` on. A later row replaces
/// an earlier one of the same name.
struct Row {
    since: i64,
    classes: &'static [Class],
    entry: Entry,
}
const fn row(since: i64, classes: &'static [Class], entry: Entry) -> Row {
    Row {
        since,
        classes,
        entry,
    }
}
const fn slot(name: NameId, callable: RuntimeCallableRef, arity: u64) -> Entry {
    Entry::Method(name, Kind::WrapperDescriptor, callable, arity)
}
const fn method(name: NameId, callable: RuntimeCallableRef, arity: u64) -> Entry {
    Entry::Method(name, Kind::MethodDescriptor, callable, arity)
}

const PARAMETERS: &[Class] = &[TypeVar, ParamSpec, TypeVarTuple];
const SCALAR_PARAMETERS: &[Class] = &[TypeVar, ParamSpec];
const COMPONENTS: &[Class] = &[Class::Args, Class::Kwargs];
const NAMED: &[Class] = &[TypeVar, ParamSpec, TypeVarTuple, Class::Alias];

/// The class surfaces of Objects/typevarobject.c, 3.12 to 3.15.
const SURFACE: &[Row] = &[
    row(
        12,
        &[
            TypeVar,
            ParamSpec,
            TypeVarTuple,
            Class::Args,
            Class::Kwargs,
            Class::Alias,
            Class::NoDefault,
        ],
        Entry::Variadic(NameId::DunderNew, Kind::Constructor, fn_ref!(typing_new)),
    ),
    row(
        12,
        &[
            TypeVar,
            ParamSpec,
            TypeVarTuple,
            Class::Args,
            Class::Kwargs,
            Class::Alias,
            Class::NoDefault,
            Class::Constant,
        ],
        slot(NameId::DunderRepr, fn_ref!(typing_repr), 1),
    ),
    row(
        12,
        &[
            TypeVar,
            ParamSpec,
            TypeVarTuple,
            Class::Alias,
            Class::NoDefault,
        ],
        method(NameId::DunderReduce, fn_ref!(typing_reduce), 1),
    ),
    row(
        12,
        &[TypeVar, ParamSpec, TypeVarTuple, Class::Args, Class::Kwargs],
        method(NameId::DunderMroEntries, fn_ref!(typing_mro_entries), 2),
    ),
    row(12, NAMED, Entry::Slot(Member::Name)),
    row(
        12,
        &[TypeVar, ParamSpec, Class::Alias],
        slot(NameId::DunderOr, fn_ref!(typing_or), 2),
    ),
    row(
        12,
        &[TypeVar, ParamSpec, Class::Alias],
        slot(NameId::DunderRor, fn_ref!(typing_ror), 2),
    ),
    // The parameters.
    row(12, &[TypeVar], Entry::Computed(Member::Bound)),
    row(12, &[ParamSpec], Entry::Slot(Member::Bound)),
    row(12, SCALAR_PARAMETERS, Entry::Slot(Member::Covariant)),
    row(12, SCALAR_PARAMETERS, Entry::Slot(Member::Contravariant)),
    row(12, SCALAR_PARAMETERS, Entry::Slot(Member::InferVariance)),
    row(15, &[TypeVarTuple], Entry::Slot(Member::Bound)),
    row(15, &[TypeVarTuple], Entry::Slot(Member::Covariant)),
    row(15, &[TypeVarTuple], Entry::Slot(Member::Contravariant)),
    row(15, &[TypeVarTuple], Entry::Slot(Member::InferVariance)),
    row(12, &[TypeVar], Entry::Computed(Member::Constraints)),
    row(12, &[ParamSpec], Entry::Computed(Member::Args)),
    row(12, &[ParamSpec], Entry::Computed(Member::Kwargs)),
    row(13, PARAMETERS, Entry::Computed(Member::Default)),
    row(14, &[TypeVar], Entry::Computed(Member::EvaluateBound)),
    row(14, &[TypeVar], Entry::Computed(Member::EvaluateConstraints)),
    row(14, PARAMETERS, Entry::Computed(Member::EvaluateDefault)),
    row(
        13,
        PARAMETERS,
        method(NameId::HasDefault, fn_ref!(typing_has_default), 1),
    ),
    row(
        12,
        PARAMETERS,
        method(NameId::DunderTypingSubst, fn_ref!(typing_subst), 2),
    ),
    row(
        12,
        &[ParamSpec, TypeVarTuple],
        method(NameId::DunderTypingPrepareSubst, fn_ref!(typing_prepare), 3),
    ),
    row(
        13,
        &[TypeVar],
        method(NameId::DunderTypingPrepareSubst, fn_ref!(typing_prepare), 3),
    ),
    row(
        12,
        &[TypeVarTuple],
        slot(NameId::DunderIter, fn_ref!(typing_iter), 1),
    ),
    // `P.args` and `P.kwargs`.
    row(12, COMPONENTS, Entry::Slot(Member::Origin)),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderEq, fn_ref!(typing_eq), 2),
    ),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderNe, fn_ref!(typing_ne), 2),
    ),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderLt, fn_ref!(typing_order), 2),
    ),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderLe, fn_ref!(typing_order), 2),
    ),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderGt, fn_ref!(typing_order), 2),
    ),
    row(
        12,
        COMPONENTS,
        slot(NameId::DunderGe, fn_ref!(typing_order), 2),
    ),
    row(12, COMPONENTS, Entry::Unhashable),
    // The type alias.
    row(12, &[Class::Alias], Entry::Computed(Member::TypeParams)),
    row(12, &[Class::Alias], Entry::Computed(Member::Parameters)),
    row(12, &[Class::Alias], Entry::Computed(Member::Value)),
    row(12, &[Class::Alias], Entry::Computed(Member::Module)),
    row(
        12,
        &[Class::Alias],
        slot(NameId::DunderGetitem, fn_ref!(typing_alias_subscript), 2),
    ),
    row(
        14,
        &[Class::Alias],
        slot(NameId::DunderIter, fn_ref!(typing_iter), 1),
    ),
    row(14, &[Class::Alias], Entry::Computed(Member::EvaluateValue)),
    row(15, &[Class::Alias], Entry::Slot(Member::Qualname)),
    row(15, &[Class::Alias], Entry::Writable(Member::Module)),
    // The constant evaluator and `Generic`.
    row(
        14,
        &[Class::Constant],
        Entry::Variadic(
            NameId::DunderCall,
            Kind::WrapperDescriptor,
            fn_ref!(typing_evaluate),
        ),
    ),
    row(
        12,
        &[Class::Generic],
        Entry::Variadic(
            NameId::DunderInitSubclass,
            Kind::ClassMethodDescriptor,
            fn_ref!(typing_generic_init),
        ),
    ),
    row(
        12,
        &[Class::Generic],
        Entry::Method(
            NameId::DunderClassGetitem,
            Kind::ClassMethodDescriptor,
            fn_ref!(typing_generic_getitem),
            2,
        ),
    ),
];

impl Entry {
    fn install(self, py: &PyToken<'_>, owner: u64, dict: *mut u8) -> bool {
        let member =
            |member, flavor, writable| install_member(py, owner, dict, member, flavor, writable);
        match self {
            Self::Slot(field) => member(field, NativeDescriptorFlavor::Member, false),
            Self::Computed(field) => member(field, NativeDescriptorFlavor::GetSet, false),
            Self::Writable(field) => member(field, NativeDescriptorFlavor::GetSet, true),
            Self::Method(name, kind, callable, arity) => configure_runtime_class_methods(
                py,
                owner,
                dict,
                &[Method::fixed(name, kind, callable, arity)],
            ),
            Self::Variadic(name, kind, callable) => {
                let spec = if kind == Kind::Constructor {
                    NativeCallableSpec::constructor(owner)
                } else {
                    NativeCallableSpec::declared(kind, owner, name)
                };
                let function = builtin_variadic_func_bits(py, spec, callable);
                set_class_method(py, dict, name, function)
            }
            Self::Unhashable => unsafe {
                dict_set_in_place(py, dict, NameId::DunderHash.bits(py), none())
            },
        }
    }
}

fn install_member(
    py: &PyToken<'_>,
    owner: u64,
    dict: *mut u8,
    member: Member,
    flavor: NativeDescriptorFlavor,
    writable: bool,
) -> bool {
    let name = match member {
        Member::Name => NameId::DunderName,
        Member::Module => NameId::DunderModule,
        Member::Bound => NameId::DunderBound,
        Member::Constraints => NameId::DunderConstraints,
        Member::Default => NameId::DunderDefault,
        Member::Covariant => NameId::DunderCovariant,
        Member::Contravariant => NameId::DunderContravariant,
        Member::InferVariance => NameId::DunderInferVariance,
        Member::EvaluateBound => NameId::EvaluateBound,
        Member::EvaluateConstraints => NameId::EvaluateConstraints,
        Member::EvaluateDefault => NameId::EvaluateDefault,
        Member::Args => NameId::Args,
        Member::Kwargs => NameId::Kwargs,
        Member::Origin => NameId::DunderOrigin,
        Member::Qualname => NameId::DunderQualname,
        Member::TypeParams => NameId::DunderTypeParams,
        Member::Parameters => NameId::DunderParameters,
        Member::Value => NameId::DunderValue,
        Member::EvaluateValue => NameId::EvaluateValue,
    }
    .bits(py);
    if name == 0 {
        return false;
    }
    let mut callbacks = [none(); 3];
    callbacks[0] = alloc_builtin_function(py, fn_ref!(typing_get), 2);
    if writable && !exception_pending(py) {
        callbacks[1] = alloc_builtin_function(py, fn_ref!(typing_set), 3);
        if !exception_pending(py) {
            callbacks[2] = alloc_builtin_function(py, fn_ref!(typing_delete), 2);
        }
    }
    let mut ok = false;
    if !exception_pending(py) && !callbacks.contains(&0) {
        let descriptor = alloc_native_descriptor(
            py,
            NativeDescriptorSpec {
                flavor,
                operation: NativeDescriptorSelector::Typing(member),
                owner,
                name,
                doc: none(),
                getter: callbacks[0],
                setter: callbacks[1],
                deleter: callbacks[2],
            },
        );
        ok = !exception_pending(py) && unsafe { dict_set_in_place(py, dict, name, descriptor) };
        dec_ref_bits(py, descriptor);
    }
    for value in callbacks {
        dec_ref_bits(py, value);
    }
    ok
}

pub(crate) fn molt_typing_types_attached_body(_py: &crate::PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let classes = [
            TypeVar,
            ParamSpec,
            TypeVarTuple,
            Class::Args,
            Class::Kwargs,
            Class::Alias,
            Class::Generic,
        ]
        .map(|kind| kind.class(py));
        if classes.contains(&0) || exception_pending(py) {
            return none();
        }
        let default = no_default(py);
        if default == 0 || exception_pending(py) {
            return none();
        }
        let [tv, ps, tvt, args, kwargs, alias, generic] = classes;
        tuple(
            py,
            &[
                tv,
                ps,
                tvt,
                args,
                kwargs,
                alias,
                generic,
                builtin_classes(py).union_type,
                default,
            ],
        )
    })
}
pub(crate) fn molt_typing_idfunc_attached_body(_py: &crate::PyToken<'_>, x_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, { retain(py, x_bits) })
}
/// A parameter with all its evaluators, as its declaration makes it. An absent
/// operand is the missing value. The syntax always infers the variance.
pub(crate) fn molt_type_parameter_attached_body(
    _py: &crate::PyToken<'_>,
    kind: u64,
    name: u64,
    evaluate_bound: u64,
    evaluate_constraints: u64,
    evaluate_default: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let kind = match to_i64(obj_from_bits(kind)).and_then(TypeParameterKind::from_abi) {
            Some(TypeParameterKind::TypeVar) => TypeVar,
            Some(TypeParameterKind::ParamSpec) => ParamSpec,
            Some(TypeParameterKind::TypeVarTuple) => TypeVarTuple,
            None => {
                return raise_exception(py, BuiltinExc::SystemError, "unknown type parameter kind");
            }
        };
        let missing = missing_bits(py);
        let no = MoltObject::from_bool(false).bits();
        publish(
            py,
            kind,
            Payload::Parameter(Parameter {
                name,
                covariant: no,
                contravariant: no,
                infer_variance: MoltObject::from_bool(true).bits(),
                bound: missing,
                constraints: missing,
                default_value: missing,
                evaluate_bound,
                evaluate_constraints,
                evaluate_default,
            }),
        )
    })
}
/// The alias of a `type` statement. Its module is the evaluator's at each read.
/// Its qualified name is a copy, and it exists from 3.15 on.
pub(crate) fn molt_type_alias_attached_body(
    _py: &crate::PyToken<'_>,
    name: u64,
    type_params: u64,
    evaluate_value: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let qualname = if runtime_target_minor(py) < 15 {
            Some(Owned::retain(py.core_token(), name))
        } else {
            get(py, evaluate_value, NameId::DunderQualname)
        };
        let Some(qualname) = qualname else {
            return none();
        };
        let missing = missing_bits(py);
        publish(
            py,
            Class::Alias,
            Payload::Alias(Alias {
                name,
                qualname: qualname.bits(),
                module: missing,
                type_params,
                value: missing,
                evaluate_value,
            }),
        )
    })
}
/// The implicit base of a generic class. It calls the current
/// `typing._GenericAlias` with the runtime's own `Generic`.
pub(crate) fn molt_generic_base_attached_body(_py: &crate::PyToken<'_>, params: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let Some(params) = unpack_parameters(py, params).and_then(|bits| owned(py, bits)) else {
            return none();
        };
        let generic = Class::Generic.class(py);
        if generic == 0 || exception_pending(py) {
            return none();
        }
        typing_call(
            py,
            NameId::PrivateGenericAlias,
            &[generic, params.bits()],
            none(),
        )
    })
}
include!("../../attached_exports_generated/builtins/types/typing.rs");

// The three payloads contain only boxed edges. Borrow inputs through allocation,
// acquire every edge once and publish only a fully initialized instance.
enum Payload {
    Parameter(Parameter),
    Alias(Alias),
    Single(Single),
}

fn publish(py: &PyToken<'_>, kind: Class, payload: Payload) -> u64 {
    let class = kind.class(py);
    if class == 0 || exception_pending(py) {
        return none();
    }
    macro_rules! allocate {
        ($ty:ty,$fields:ident) => {{
            let result =
                crate::object::builders::alloc_class_instance(py, <$ty>::INSTANCE_BYTES, class);
            let Some(ptr) = obj_from_bits(result).as_ptr() else {
                return none();
            };
            for edge in $fields.owned_values() {
                inc_ref_bits(py, edge);
            }
            unsafe {
                ptr.cast::<$ty>().write($fields);
                crate::object::gc::gc_publish_initialized(py, ptr);
            }
            result
        }};
    }
    match (kind, payload) {
        (TypeVar | ParamSpec | TypeVarTuple, Payload::Parameter(fields)) => {
            allocate!(Parameter, fields)
        }
        (Class::Alias, Payload::Alias(fields)) => allocate!(Alias, fields),
        (
            Class::Args | Class::Kwargs | Class::NoDefault | Class::Constant,
            Payload::Single(fields),
        ) => allocate!(Single, fields),
        _ => raise_exception(
            py,
            BuiltinExc::SystemError,
            "typing payload does not match its owner",
        ),
    }
}

fn single(py: &PyToken<'_>, kind: Class, value: u64) -> u64 {
    publish(py, kind, Payload::Single(Single { value }))
}
fn no_default(py: &PyToken<'_>) -> u64 {
    crate::init_atomic_bits(py, &types_state(py).typing_no_default, || {
        let bits = single(py, Class::NoDefault, none());
        if exception_pending(py) || bits == none() {
            0
        } else {
            bits
        }
    })
}
fn has_shape(ptr: *mut u8, shape: Shape) -> bool {
    unsafe { object_type_id(ptr) == TYPE_ID_OBJECT && crate::object::object_shape_id(ptr) == shape }
}
pub(crate) fn is_alias(ptr: *mut u8) -> bool {
    has_shape(ptr, Shape::TypesTypingAlias)
}

#[derive(Clone, Copy)]
enum Instance {
    Parameter(*mut Parameter),
    Alias(*mut Alias),
    Single(*mut Single),
}
fn instance(bits: u64) -> Option<Instance> {
    let ptr = obj_from_bits(bits).as_ptr()?;
    if unsafe { object_type_id(ptr) } != TYPE_ID_OBJECT {
        return None;
    }
    match crate::object::object_shape_id(ptr) {
        Shape::TypesTypingParameter => Some(Instance::Parameter(ptr.cast())),
        Shape::TypesTypingAlias => Some(Instance::Alias(ptr.cast())),
        Shape::TypesTypingSingle => Some(Instance::Single(ptr.cast())),
        _ => None,
    }
}
fn bad_receiver<T: crate::builtins::exceptions::ExceptionSentinel>(py: &PyToken<'_>) -> T {
    type_error(py, "invalid typing descriptor receiver")
}
pub(super) fn is_string(value: u64) -> bool {
    obj_from_bits(value)
        .as_ptr()
        .is_some_and(|ptr| unsafe { object_type_id(ptr) == TYPE_ID_STRING })
}
fn tuple_ptr(value: u64) -> Option<*mut u8> {
    obj_from_bits(value)
        .as_ptr()
        .filter(|&ptr| unsafe { object_type_id(ptr) == TYPE_ID_TUPLE })
}
pub(super) fn get<'a>(py: &'a PyToken<'_>, value: u64, name: NameId) -> Option<Owned<'a>> {
    let key = name.bits(py);
    if key == 0 {
        return None;
    }
    owned(
        py,
        crate::molt_getattr_builtin_attached_body(py, value, key, crate::missing_bits(py)),
    )
}
fn typing_attr<'a>(py: &'a PyToken<'_>, name: NameId) -> Option<Owned<'a>> {
    let module = owned(
        py,
        crate::builtins::module_table::ensure_root(py, molt_runtime_core::RuntimeRoot::Typing),
    )?;
    get(py, module.bits(), name)
}
fn typing_call(py: &PyToken<'_>, name: NameId, args: &[u64], kwargs: u64) -> u64 {
    let Some(f) = typing_attr(py, name) else {
        return none();
    };
    call_with_kwargs(py, f.bits(), args, kwargs)
}
fn type_check<'a>(py: &'a PyToken<'_>, value: u64, message: &str) -> Option<Owned<'a>> {
    // CPython answers None itself: the import of typing gets here.
    if value == none() {
        return Some(Owned::retain(
            py.core_token(),
            builtin_classes(py).none_type,
        ));
    }
    let message = owned(py, text(py, message))?;
    owned(
        py,
        typing_call(
            py,
            NameId::PrivateTypeCheck,
            &[value, message.bits()],
            none(),
        ),
    )
}

fn constructor_name(kind: Class) -> String {
    match kind {
        Class::Alias => "typealias".into(),
        _ => kind.name().as_str().to_ascii_lowercase(),
    }
}
fn check_name(py: &PyToken<'_>, label: &str, name: u64) -> bool {
    if is_string(name) {
        return true;
    }
    let given = crate::object::ops::argument_type_name(py, name);
    type_error(
        py,
        &format!("{label}() argument 'name' must be str, not {given}"),
    )
}

/// The constructor parameters in CPython's order, each with the first 3.x
/// release that takes it.
const CONSTRUCTOR: &[(i64, &[Class], NameId)] = &[
    (12, NAMED, NameId::Name),
    (12, SCALAR_PARAMETERS, NameId::Bound),
    (12, SCALAR_PARAMETERS, NameId::Covariant),
    (12, SCALAR_PARAMETERS, NameId::Contravariant),
    (12, SCALAR_PARAMETERS, NameId::InferVariance),
    (15, &[TypeVarTuple], NameId::Bound),
    (15, &[TypeVarTuple], NameId::Covariant),
    (15, &[TypeVarTuple], NameId::Contravariant),
    (15, &[TypeVarTuple], NameId::InferVariance),
    (13, PARAMETERS, NameId::Default),
    (12, &[Class::Alias], NameId::Value),
    (12, &[Class::Alias], NameId::TypeParams),
    (15, &[Class::Alias], NameId::Qualname),
];

/// The arguments of one constructor call, by parameter name.
struct Bound<'a> {
    names: Vec<NameId>,
    values: NamedBinding<'a, Vec<Option<u64>>>,
}
impl Bound<'_> {
    fn get(&self, name: NameId) -> Option<u64> {
        self.names
            .iter()
            .position(|&known| known == name)
            .and_then(|index| self.values[index])
    }
}

/// `positional` is the number of parameters that a position can fill. A
/// `TypeVar` takes any number: those after the name are its constraints.
fn bind_constructor<'a>(
    py: &'a PyToken<'_>,
    kind: Class,
    call: &NativeArguments<'_, '_>,
    label: &str,
    positional: usize,
) -> Option<Bound<'a>> {
    let minor = runtime_target_minor(py);
    let names: Vec<NameId> = CONSTRUCTOR
        .iter()
        .filter(|(since, classes, _)| *since <= minor && classes.contains(&kind))
        .map(|&(_, _, name)| name)
        .collect();
    let bits: Vec<u64> = names.iter().map(|name| name.bits(py)).collect();
    if bits.contains(&0) {
        return None;
    }
    let mut values = call.values();
    if kind == TypeVar {
        values = &values[..values.len().min(positional)];
    } else if values.len() > positional
        && values.len() + call.keyword_view().names().len() <= names.len()
    {
        return type_error(
            py,
            &molt_obj_model::argument_diagnostics::ArgumentDiagnostics {
                function: Some(label),
            }
            .positional_count("exactly", positional, values.len()),
        );
    }
    let slots = vec![None; names.len()];
    let values = bind_named_slots(
        py,
        label,
        values,
        call.keyword_view(),
        &bits,
        positional,
        slots,
    )?;
    Some(Bound { names, values })
}

fn parameter_new(
    py: &PyToken<'_>,
    kind: Class,
    call: &NativeArguments<'_, '_>,
    label: &str,
) -> Option<u64> {
    let args = call.values();
    let fields = bind_constructor(py, kind, call, label, 1)?;
    let name = fields.get(NameId::Name)?;
    if !check_name(py, label, name) {
        return None;
    }
    let mut variance = [0; 3];
    for (dest, name) in variance.iter_mut().zip([
        NameId::Covariant,
        NameId::Contravariant,
        NameId::InferVariance,
    ]) {
        let flag = fields
            .get(name)
            .is_some_and(|value| is_truthy(py, obj_from_bits(value)));
        if exception_pending(py) {
            return None;
        }
        *dest = MoltObject::from_bool(flag).bits();
    }
    let [covariant, contravariant, infer_variance] = variance;
    let yes = MoltObject::from_bool(true).bits();
    if covariant == yes && contravariant == yes {
        return raise_exception(
            py,
            BuiltinExc::ValueError,
            "Bivariant types are not supported.",
        );
    }
    if infer_variance == yes && (covariant == yes || contravariant == yes) {
        return raise_exception(
            py,
            BuiltinExc::ValueError,
            "Variance cannot be specified with infer_variance.",
        );
    }
    let bound = fields.get(NameId::Bound).unwrap_or_else(none);
    // Until 3.13, ParamSpec checks its bound too, None included.
    let checks = match kind {
        TypeVar => bound != none(),
        ParamSpec => runtime_target_minor(py) < 13,
        _ => false,
    };
    let checked = if checks {
        Some(type_check(py, bound, "Bound must be a type.")?)
    } else {
        None
    };
    let constraints = args.get(1..).unwrap_or_default();
    if constraints.len() == 1 {
        return type_error(py, "A single constraint is not allowed");
    }
    if !constraints.is_empty() && checked.is_some() {
        return type_error(py, "Constraints cannot be combined with bound=...");
    }
    let missing = missing_bits(py);
    let constraints = if constraints.is_empty() {
        None
    } else {
        Some(owned(py, tuple(py, constraints))?)
    };
    let module = owned(py, crate::builtins::frames::native_caller_module(py).ok()?)?;
    let default_value = fields
        .get(NameId::Default)
        .unwrap_or_else(|| no_default(py));
    let instance = owned(
        py,
        publish(
            py,
            kind,
            Payload::Parameter(Parameter {
                name,
                covariant,
                contravariant,
                infer_variance,
                bound: checked
                    .as_ref()
                    .map_or(if kind == TypeVar { missing } else { bound }, Owned::bits),
                constraints: constraints.as_ref().map_or(missing, Owned::bits),
                default_value,
                evaluate_bound: missing,
                evaluate_constraints: missing,
                evaluate_default: missing,
            }),
        ),
    )?;
    // The public constructors bind the caller's module in the managed dict.
    // Syntax-created parameters instead inherit the class module.
    let key = NameId::DunderModule.bits(py);
    if key == 0 {
        return None;
    }
    molt_set_attr_name_attached_body(py, instance.bits(), key, module.bits());
    (!exception_pending(py)).then(|| instance.into_bits())
}

/// Each entry is a type parameter, and none without a default follows one that
/// has it.
fn check_type_params(py: &PyToken<'_>, params: *mut u8) -> bool {
    let Some(params) = (unsafe { pin_tuple(py, params) }) else {
        return false;
    };
    let mut seen_default = false;
    for &param in params.iter() {
        let Some(Instance::Parameter(p)) = instance(param) else {
            return type_error(
                py,
                &format!(
                    "Expected a type param, got {}",
                    format_obj(py, obj_from_bits(param))
                ),
            );
        };
        let Some(default) = owned(py, parameter_field(py, p, Member::Default)) else {
            return false;
        };
        if default.bits() != no_default(py) {
            seen_default = true;
        } else if seen_default {
            return type_error(
                py,
                &format!(
                    "non-default type parameter '{}' follows default type parameter",
                    format_obj(py, obj_from_bits(param))
                ),
            );
        }
    }
    true
}

fn alias_new(py: &PyToken<'_>, call: &NativeArguments<'_, '_>, label: &str) -> Option<u64> {
    let fields = bind_constructor(py, Class::Alias, call, label, 2)?;
    let name = fields.get(NameId::Name)?;
    if !check_name(py, label, name) {
        return None;
    }
    let empty;
    let type_params = if let Some(value) = fields.get(NameId::TypeParams) {
        value
    } else {
        empty = owned(py, tuple(py, &[]))?;
        empty.bits()
    };
    let Some(ptr) = tuple_ptr(type_params) else {
        return type_error(py, "type_params must be a tuple");
    };
    if runtime_target_minor(py) >= 14 && !check_type_params(py, ptr) {
        return None;
    }
    let qualname = fields
        .get(NameId::Qualname)
        .filter(|v| *v != none())
        .unwrap_or(name);
    if !is_string(qualname) {
        return type_error(py, "qualname must be a string");
    }
    let module = owned(py, crate::builtins::frames::native_caller_module(py).ok()?)?;
    Some(publish(
        py,
        Class::Alias,
        Payload::Alias(Alias {
            name,
            qualname,
            module: module.bits(),
            type_params,
            value: fields.get(NameId::Value)?,
            evaluate_value: missing_bits(py),
        }),
    ))
}

fn construct(py: &PyToken<'_>, args: u64, kwargs: u64) -> Option<u64> {
    let call = NativeArguments::read(py, NameId::PrivateTyping.as_str(), args, kwargs)?;
    let receiver = call.receiver(py)?;
    let Some(kind) = Class::of(py, receiver) else {
        return bad_receiver(py);
    };
    call.new_receiver(py, kind.class(py))?;
    let label = constructor_name(kind);
    match kind {
        TypeVar | ParamSpec | TypeVarTuple => parameter_new(py, kind, &call, &label),
        Class::Alias => alias_new(py, &call, &label),
        Class::Args | Class::Kwargs => {
            let fields = bind_named_slots(
                py,
                &label,
                call.values(),
                call.keyword_view(),
                &[NameId::Origin.bits(py)],
                1,
                [None],
            )?;
            Some(single(py, kind, fields[0]?))
        }
        Class::NoDefault => {
            if !call.values().is_empty() || !call.keyword_view().is_empty() {
                return type_error(py, "NoDefaultType takes no arguments");
            }
            Some(retain(py, no_default(py)))
        }
        Class::Constant | Class::Generic => bad_receiver(py),
    }
}
pub(crate) extern "C" fn typing_new(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        construct(py, args, kwargs).unwrap_or_else(none)
    })
}

// missing_bits distinguishes an absent slot from every Python value, including
// +0.0 (zero bits), None and an explicit NoDefault. A deferred slot retains its
// callable even after caching a value. Do not hold a borrow over Python code.
// As in alias_parameters, PyToken/GilGuard serializes load-retain and exchange.
struct Evaluation {
    value: *mut u64,
    evaluator: u64,
}
impl Evaluation {
    fn function(&self, py: &PyToken<'_>) -> u64 {
        let missing = missing_bits(py);
        if self.evaluator != missing {
            return retain(py, self.evaluator);
        }
        let value = unsafe { self.value.read() };
        if value == missing {
            none()
        } else {
            single(py, Class::Constant, value)
        }
    }
    fn read(&self, py: &PyToken<'_>, absent: impl FnOnce() -> u64) -> u64 {
        let missing = missing_bits(py);
        let current = unsafe { self.value.read() };
        if current != missing {
            return retain(py, current);
        }
        if self.evaluator == missing {
            return absent();
        }
        let Some(result) = owned(py, unsafe { call_callable0(py, self.evaluator) }) else {
            return none();
        };
        // An exception leaves the slot empty and retryable. Reentrant success
        // may have published another value while the evaluator was running.
        let old = unsafe { self.value.replace(retain(py, result.bits())) };
        dec_ref_bits(py, old);
        result.into_bits()
    }
}
fn module_value(py: &PyToken<'_>, module: u64, evaluator: u64) -> u64 {
    if module != missing_bits(py) {
        return retain(py, module);
    }
    if evaluator != missing_bits(py) {
        return get(py, evaluator, NameId::DunderModule).map_or_else(none, Owned::into_bits);
    }
    none()
}
fn parameter_field(py: &PyToken<'_>, p: *mut Parameter, field: Member) -> u64 {
    unsafe {
        match field {
            Member::Name => retain(py, (*p).name),
            Member::Covariant => (*p).covariant,
            Member::Contravariant => (*p).contravariant,
            Member::InferVariance => (*p).infer_variance,
            Member::Bound | Member::EvaluateBound => {
                let slot = Evaluation {
                    value: &raw mut (*p).bound,
                    evaluator: (*p).evaluate_bound,
                };
                if field == Member::Bound {
                    slot.read(py, none)
                } else {
                    slot.function(py)
                }
            }
            Member::Default | Member::EvaluateDefault => {
                let slot = Evaluation {
                    value: &raw mut (*p).default_value,
                    evaluator: (*p).evaluate_default,
                };
                if field == Member::Default {
                    slot.read(py, || retain(py, no_default(py)))
                } else {
                    slot.function(py)
                }
            }
            Member::Constraints | Member::EvaluateConstraints => {
                let slot = Evaluation {
                    value: &raw mut (*p).constraints,
                    evaluator: (*p).evaluate_constraints,
                };
                if field == Member::Constraints {
                    slot.read(py, || tuple(py, &[]))
                } else {
                    slot.function(py)
                }
            }
            _ => bad_receiver(py),
        }
    }
}
fn unpack<'a>(py: &'a PyToken<'_>, value: u64) -> Option<Owned<'a>> {
    let unpack = typing_attr(py, NameId::Unpack)?;
    owned(py, molt_index_attached_body(py, unpack.bits(), value))
}
fn unpack_parameters(py: &PyToken<'_>, params: u64) -> Option<u64> {
    let values = unsafe { pin_tuple(py, tuple_ptr(params)?) }?;
    let variadic = |v| TypeVarTuple.matches(py, type_of_bits(py, v));
    if !values.iter().any(|&v| variadic(v)) {
        return Some(retain(py, params));
    }
    let mut out = molt_runtime_core::RuntimeValueCollection::<
        molt_runtime_core::ProtectedRuntimeReferenceRelease,
    >::new(py.core_token());
    if out.try_reserve(values.len()).is_err() {
        return raise_exception(
            py,
            BuiltinExc::MemoryError,
            "type parameter allocation failed",
        );
    }
    for &v in values.iter() {
        out.push(if variadic(v) {
            unpack(py, v)?
        } else {
            Owned::retain(py.core_token(), v)
        });
    }
    Some(tuple(py, out.as_bits_slice()))
}
fn alias_field(py: &PyToken<'_>, p: *mut Alias, field: Member) -> u64 {
    unsafe {
        match field {
            Member::Name => retain(py, (*p).name),
            Member::Qualname => retain(py, (*p).qualname),
            Member::Module => module_value(py, (*p).module, (*p).evaluate_value),
            Member::TypeParams => retain(py, (*p).type_params),
            Member::Parameters => unpack_parameters(py, (*p).type_params).unwrap_or_else(none),
            Member::Value | Member::EvaluateValue => {
                let slot = Evaluation {
                    value: &raw mut (*p).value,
                    evaluator: (*p).evaluate_value,
                };
                if field == Member::Value {
                    slot.read(py, || {
                        raise_exception(
                            py,
                            BuiltinExc::SystemError,
                            "type alias has no value or evaluator",
                        )
                    })
                } else {
                    slot.function(py)
                }
            }
            _ => bad_receiver(py),
        }
    }
}
pub(crate) extern "C" fn typing_get(context: u64, descriptor: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(NativeDescriptorSelector::Typing(field)) = obj_from_bits(descriptor)
            .as_ptr()
            .and_then(|p| unsafe { native_descriptor_operation(p) })
        else {
            return bad_receiver(py);
        };
        match instance(value) {
            Some(Instance::Parameter(p)) => match field {
                Member::Args => single(py, Class::Args, value),
                Member::Kwargs => single(py, Class::Kwargs, value),
                _ => parameter_field(py, p, field),
            },
            Some(Instance::Alias(p)) => alias_field(py, p, field),
            Some(Instance::Single(p)) if field == Member::Origin => {
                retain(py, unsafe { (*p).value })
            }
            _ => bad_receiver(py),
        }
    })
}
fn set_module(py: &PyToken<'_>, value: u64, module: u64) -> u64 {
    let Some(Instance::Alias(p)) = instance(value) else {
        return bad_receiver(py);
    };
    let slot = unsafe { &raw mut (*p).module };
    let old = unsafe { slot.replace(retain(py, module)) };
    dec_ref_bits(py, old);
    none()
}
pub(crate) extern "C" fn typing_set(
    context: u64,
    _descriptor: u64,
    value: u64,
    module: u64,
) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { set_module(py, value, module) })
}
pub(crate) extern "C" fn typing_delete(context: u64, _descriptor: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, { set_module(py, value, missing_bits(py)) })
}
pub(crate) extern "C" fn typing_has_default(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(Instance::Parameter(p)) = instance(value) else {
            return bad_receiver(py);
        };
        let missing = missing_bits(py);
        let has = unsafe {
            (*p).evaluate_default != missing
                || ((*p).default_value != missing && (*p).default_value != no_default(py))
        };
        MoltObject::from_bool(has).bits()
    })
}
pub(crate) extern "C" fn typing_evaluate(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) = NativeArguments::read(py, "constevaluator.__call__", args, kwargs) else {
            return none();
        };
        let Some(Instance::Single(p)) = call.receiver(py).and_then(instance) else {
            return bad_receiver(py);
        };
        if !call.keyword_view().is_empty() {
            return type_error(py, "constevaluator.__call__() takes no keyword arguments");
        }
        let [format] = call.values() else {
            return type_error(
                py,
                &format!(
                    "constevaluator.__call__() takes exactly 1 argument ({} given)",
                    call.values().len()
                ),
            );
        };
        let Some(index) = crate::builtins::numbers::number_index(py, *format) else {
            return none();
        };
        let Some(index) = owned(py, index) else {
            return none();
        };
        let Some(format) = crate::builtins::numbers::index_i64_integral_bits(index.bits()) else {
            return raise_exception(
                py,
                BuiltinExc::OverflowError,
                "Python int too large to convert to C long",
            );
        };
        if i32::try_from(format).is_err() {
            return raise_exception(
                py,
                BuiltinExc::OverflowError,
                if format < 0 {
                    "signed integer is less than minimum"
                } else {
                    "signed integer is greater than maximum"
                },
            );
        }
        let value = unsafe { (*p).value };
        // annotationlib.Format.STRING. Every other integer returns the constant.
        if format == 4 {
            format_typing_constant(py, value)
        } else {
            retain(py, value)
        }
    })
}

pub(crate) extern "C" fn typing_repr(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        match instance(value) {
            Some(Instance::Alias(p)) => retain(py, unsafe { (*p).qualname }),
            Some(Instance::Parameter(p)) => {
                let yes = MoltObject::from_bool(true).bits();
                let name = unsafe { (*p).name };
                // A TypeVarTuple has a variance from 3.15 on.
                let invariant = TypeVarTuple.matches(py, type_of_bits(py, value))
                    && runtime_target_minor(py) < 15;
                if invariant || unsafe { (*p).infer_variance } == yes {
                    return retain(py, name);
                }
                let prefix = if unsafe { (*p).covariant } == yes {
                    '+'
                } else if unsafe { (*p).contravariant } == yes {
                    '-'
                } else {
                    '~'
                };
                text(
                    py,
                    &format!("{prefix}{}", format_obj_str(py, obj_from_bits(name))),
                )
            }
            Some(Instance::Single(p)) => {
                let field = unsafe { (*p).value };
                match Class::of(py, type_of_bits(py, value)) {
                    Some(Class::NoDefault) => text(py, "typing.NoDefault"),
                    Some(Class::Constant) => text(
                        py,
                        &format!("<constevaluator {}>", format_obj(py, obj_from_bits(field))),
                    ),
                    Some(kind @ (Class::Args | Class::Kwargs)) => {
                        let origin = if ParamSpec.matches(py, type_of_bits(py, field)) {
                            let Some(Instance::Parameter(p)) = instance(field) else {
                                return bad_receiver(py);
                            };
                            format_obj_str(py, obj_from_bits(unsafe { (*p).name }))
                        } else {
                            format_obj(py, obj_from_bits(field))
                        };
                        let suffix = if kind == Class::Args {
                            NameId::Args
                        } else {
                            NameId::Kwargs
                        };
                        text(py, &format!("{origin}.{}", suffix.as_str()))
                    }
                    _ => bad_receiver(py),
                }
            }
            _ => bad_receiver(py),
        }
    })
}
pub(crate) extern "C" fn typing_reduce(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        match instance(value) {
            Some(Instance::Parameter(p)) => retain(py, unsafe { (*p).name }),
            Some(Instance::Alias(p)) => retain(py, unsafe { (*p).name }),
            Some(Instance::Single(_)) if Class::NoDefault.matches(py, type_of_bits(py, value)) => {
                retain(py, NameId::NoDefault.bits(py))
            }
            _ => bad_receiver(py),
        }
    })
}
fn compare_origin(
    py: &PyToken<'_>,
    left: u64,
    right: u64,
    compare: fn(&PyToken<'_>, u64, u64) -> u64,
) -> u64 {
    if type_of_bits(py, left) != type_of_bits(py, right) {
        return not_implemented_bits(py);
    }
    match (instance(left), instance(right)) {
        (Some(Instance::Single(a)), Some(Instance::Single(b))) => {
            compare(py, unsafe { (*a).value }, unsafe { (*b).value })
        }
        _ => bad_receiver(py),
    }
}
pub(crate) extern "C" fn typing_eq(context: u64, left: u64, right: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        compare_origin(py, left, right, molt_eq_attached_body)
    })
}
/// CPython's one comparison slot also publishes the four order methods.
pub(crate) extern "C" fn typing_order(context: u64, _left: u64, _right: u64) -> u64 {
    not_implemented_bits(unsafe { PyToken::from_attached_context(context) })
}
pub(crate) extern "C" fn typing_ne(context: u64, left: u64, right: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        compare_origin(py, left, right, molt_ne_attached_body)
    })
}
pub(crate) extern "C" fn typing_mro_entries(context: u64, value: u64, _bases: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(kind) = Class::of(py, type_of_bits(py, value)) else {
            return bad_receiver(py);
        };
        type_error(
            py,
            &format!("Cannot subclass an instance of {}", kind.name().as_str()),
        )
    })
}
pub(crate) extern "C" fn typing_iter(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(arg) = unpack(py, value) else {
            return none();
        };
        let Some(seq) = owned(py, tuple(py, &[arg.bits()])) else {
            return none();
        };
        molt_iter_attached_body(py, seq.bits())
    })
}
pub(crate) extern "C" fn typing_alias_subscript(context: u64, value: u64, key: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(Instance::Alias(p)) = instance(value) else {
            return bad_receiver(py);
        };
        let Some(ptr) = tuple_ptr(unsafe { (*p).type_params }) else {
            return bad_receiver(py);
        };
        let Some(params) = (unsafe { pin_tuple(py, ptr) }) else {
            return none();
        };
        if params.is_empty() {
            return type_error(py, "Only generic type aliases are subscriptable");
        }
        super::molt_generic_alias_new_attached_body(py, value, key)
    })
}
pub(crate) extern "C" fn typing_subst(context: u64, value: u64, arg: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let function = match Class::of(py, type_of_bits(py, value)) {
            Some(TypeVar) => NameId::PrivateTypevarSubst,
            Some(ParamSpec) => NameId::PrivateParamspecSubst,
            Some(TypeVarTuple) => {
                return type_error(py, "Substitution of bare TypeVarTuple is not supported");
            }
            _ => return bad_receiver(py),
        };
        typing_call(py, function, &[value, arg], none())
    })
}
fn prepare_typevar(py: &PyToken<'_>, value: u64, alias: u64, args: u64) -> Option<u64> {
    let params = get(py, alias, NameId::DunderParameters)?;
    let index = get(py, params.bits(), NameId::Index)?;
    let pos = owned(py, unsafe { call_callable1(py, index.bits(), value) })?;
    let n = owned(py, molt_len_attached_body(py, args))?;
    let i = crate::builtins::numbers::index_i64_integral_bits(pos.bits())?;
    let len = crate::builtins::numbers::index_i64_integral_bits(n.bits())?;
    if i < len {
        return Some(retain(py, args));
    }
    if i == len {
        let Some(Instance::Parameter(p)) = instance(value) else {
            return bad_receiver(py);
        };
        let default = owned(py, parameter_field(py, p, Member::Default))?;
        if default.bits() != no_default(py) {
            let extra = owned(py, tuple(py, &[default.bits()]))?;
            return Some(molt_add_attached_body(py, args, extra.bits()));
        }
    }
    type_error(
        py,
        &format!(
            "Too few arguments for {}; actual {len}, expected at least {}",
            format_obj_str(py, obj_from_bits(alias)),
            i + 1
        ),
    )
}
pub(crate) extern "C" fn typing_prepare(context: u64, value: u64, alias: u64, args: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let function = match Class::of(py, type_of_bits(py, value)) {
            Some(TypeVar) => return prepare_typevar(py, value, alias, args).unwrap_or_else(none),
            Some(ParamSpec) => NameId::PrivateParamspecPrepareSubst,
            Some(TypeVarTuple) => NameId::PrivateTypevartuplePrepareSubst,
            _ => return bad_receiver(py),
        };
        typing_call(py, function, &[value, alias, args], none())
    })
}
pub(crate) extern "C" fn typing_generic_getitem(context: u64, cls: u64, args: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        typing_call(py, NameId::PrivateGenericClassGetitem, &[cls, args], none())
    })
}
pub(crate) extern "C" fn typing_generic_init(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) =
            NativeArguments::read(py, NameId::DunderInitSubclass.as_str(), args, kwargs)
        else {
            return none();
        };
        typing_call(
            py,
            NameId::PrivateGenericInitSubclass,
            &call.positional,
            kwargs,
        )
    })
}

// Checked unions admit string forward references via typing._type_check.
// Both the operator and subscription share the runtime's flattening/dedup.
fn checked_union(py: &PyToken<'_>, args: &[u64]) -> Option<u64> {
    if args.is_empty() {
        return type_error(py, "Cannot take a Union of no types.");
    }
    let mut result: Option<Owned<'_>> = None;
    for &item in args {
        let item = if item == none() {
            builtin_classes(py).none_type
        } else {
            item
        };
        let arg = if crate::object::ops_arith::is_union_operand(py, obj_from_bits(item)) {
            Owned::retain(py.core_token(), item)
        } else {
            type_check(py, item, "Union[arg, ...]: each arg must be a type.")?
        };
        result = Some(match result {
            None => arg,
            Some(left) => owned(
                py,
                crate::object::ops_arith::build_union_type(
                    py,
                    obj_from_bits(left.bits()),
                    obj_from_bits(arg.bits()),
                ),
            )?,
        });
    }
    result.map(Owned::into_bits)
}
/// The `|` of a type parameter. Before 3.14 its result is an object of
/// `typing.Union`, not of the built-in union type.
fn parameter_union(py: &PyToken<'_>, left: u64, right: u64) -> u64 {
    if runtime_target_minor(py) < 14 {
        return typing_call(py, NameId::PrivateMakeUnion, &[left, right], none());
    }
    checked_union(py, &[left, right]).unwrap_or_else(none)
}
pub(crate) extern "C" fn typing_or(context: u64, left: u64, right: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if matches!(instance(left), Some(Instance::Alias(_))) {
            return crate::object::ops_arith::union_slot_result(py, left, right);
        }
        parameter_union(py, left, right)
    })
}
pub(crate) extern "C" fn typing_ror(context: u64, value: u64, other: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if matches!(instance(value), Some(Instance::Alias(_))) {
            return crate::object::ops_arith::union_slot_result(py, other, value);
        }
        parameter_union(py, other, value)
    })
}
pub(crate) extern "C" fn typing_union_getitem(context: u64, _class: u64, key: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if let Some(ptr) = tuple_ptr(key) {
            let Some(items) = (unsafe { pin_tuple(py, ptr) }) else {
                return none();
            };
            checked_union(py, &items).unwrap_or_else(none)
        } else {
            checked_union(py, &[key]).unwrap_or_else(none)
        }
    })
}
pub(crate) extern "C" fn typing_union_mro_entries(context: u64, value: u64, _bases: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        type_error(
            py,
            &format!("Cannot subclass {}", format_obj(py, obj_from_bits(value))),
        )
    })
}

// CPython _Py_subs_parameters. Native Union and GenericAlias share this
// protocol, including nested arguments, variadic packing and defaults.
// Type identity (not rich comparison) locates a parameter in the tuple.
type Values<'a> = molt_runtime_core::RuntimeValueCollection<
    'a,
    molt_runtime_core::ProtectedRuntimeReferenceRelease,
>;
fn push<'a>(py: &'a PyToken<'_>, values: &mut Values<'a>, item: Owned<'a>) -> Option<()> {
    if values.try_reserve(1).is_err() {
        return raise_exception(
            py,
            BuiltinExc::MemoryError,
            "type argument allocation failed",
        );
    }
    values.push(item);
    Some(())
}
fn append_tuple<'a>(py: &'a PyToken<'_>, out: &mut Values<'a>, ptr: *mut u8) -> Option<()> {
    let args = unsafe { pin_tuple(py, ptr) }?;
    for &arg in args.iter() {
        push(py, out, Owned::retain(py.core_token(), arg))?;
    }
    Some(())
}
fn optional<'a>(py: &'a PyToken<'_>, value: u64, key: NameId) -> Option<Option<Owned<'a>>> {
    let key = key.bits(py);
    if key == 0 {
        return None;
    }
    unsafe {
        crate::lookup_attribute(py, value, key)
            .into_result()
            .ok()
            .map(|result| result.map(|bits| Owned::from_owned_bits(py.core_token(), bits)))
    }
}
fn is_type(value: u64) -> bool {
    obj_from_bits(value)
        .as_ptr()
        .is_some_and(|p| unsafe { object_type_id(p) == TYPE_ID_TYPE })
}
fn packed<'a>(py: &'a PyToken<'_>, arg: u64) -> Option<Owned<'a>> {
    if tuple_ptr(arg).is_some() {
        Some(Owned::retain(py.core_token(), arg))
    } else {
        owned(py, tuple(py, &[arg]))
    }
}
fn prepare_arguments<'a>(
    py: &'a PyToken<'_>,
    receiver: u64,
    params: &[u64],
    key: u64,
) -> Option<Owned<'a>> {
    let supplied = packed(py, key)?;
    let entries = unsafe { pin_tuple(py, tuple_ptr(supplied.bits())?) }?;
    let mut flat = Values::new(py.core_token());
    for &entry in entries.iter() {
        if !is_type(entry)
            && let Some(parts) = optional(py, entry, NameId::DunderTypingUnpackedTupleArgs)?
            && let Some(ptr) = tuple_ptr(parts.bits())
        {
            let parts = unsafe { pin_tuple(py, ptr) }?;
            if parts.last().copied() != Some(ellipsis_bits(py)) {
                for &part in parts.iter() {
                    push(py, &mut flat, Owned::retain(py.core_token(), part))?;
                }
                continue;
            }
        }
        push(py, &mut flat, Owned::retain(py.core_token(), entry))?;
    }
    let mut args = owned(py, tuple(py, flat.as_bits_slice()))?;
    for &param in params {
        if let Some(prepare) = optional(py, param, NameId::DunderTypingPrepareSubst)?
            && prepare.bits() != none()
        {
            let result = owned(py, unsafe {
                call_callable2(py, prepare.bits(), receiver, args.bits())
            })?;
            args = packed(py, result.bits())?;
        }
    }
    Some(args)
}
struct Substitution<'a> {
    parameters: &'a [u64],
    supplied: &'a [u64],
}
impl Substitution<'_> {
    fn replacement(&self, param: u64) -> Option<u64> {
        self.parameters
            .iter()
            .position(|&other| other == param)
            .map(|pos| self.supplied[pos])
    }
    fn nested<'a>(&self, py: &'a PyToken<'_>, arg: u64) -> Option<Owned<'a>> {
        let Some(nested) = optional(py, arg, NameId::DunderParameters)? else {
            return Some(Owned::retain(py.core_token(), arg));
        };
        let Some(ptr) = tuple_ptr(nested.bits()) else {
            return Some(Owned::retain(py.core_token(), arg));
        };
        let params = unsafe { pin_tuple(py, ptr) }?;
        if params.is_empty() {
            return Some(Owned::retain(py.core_token(), arg));
        }
        let mut result = Values::new(py.core_token());
        for &param in params.iter() {
            let value = self.replacement(param).unwrap_or(param);
            if let Some(ptr) = tuple_ptr(value)
                && unsafe {
                    crate::builtins::attr::has_special_method(py, param, NameId::DunderIter)
                }
                .ok()?
            {
                append_tuple(py, &mut result, ptr)?;
            } else {
                push(py, &mut result, Owned::retain(py.core_token(), value))?;
            }
        }
        let key = owned(py, tuple(py, result.as_bits_slice()))?;
        owned(py, molt_index_attached_body(py, arg, key.bits()))
    }
    fn replace<'a>(&self, py: &'a PyToken<'_>, arguments: u64) -> Option<Owned<'a>> {
        let _recursion = crate::state::recursion::RecursionGuard::enter_with_message(
            py,
            "maximum recursion depth exceeded in type substitution",
        )?;
        let is_list = obj_from_bits(arguments)
            .as_ptr()
            .is_some_and(|p| unsafe { object_type_id(p) == TYPE_ID_LIST });
        let normalized = if is_list {
            Some(owned(py, unsafe { tuple_from_iter_bits(py, arguments) }?)?)
        } else {
            None
        };
        let ptr = tuple_ptr(normalized.as_ref().map_or(arguments, Owned::bits))?;
        let args = unsafe { pin_tuple(py, ptr) }?;
        let mut result = Values::new(py.core_token());
        for &arg in args.iter() {
            if is_type(arg) {
                push(py, &mut result, Owned::retain(py.core_token(), arg))?;
                continue;
            }
            if obj_from_bits(arg).as_ptr().is_some_and(|p| {
                matches!(unsafe { object_type_id(p) }, TYPE_ID_TUPLE | TYPE_ID_LIST)
            }) {
                push(py, &mut result, self.replace(py, arg)?)?;
                continue;
            }
            let unpack = optional(py, arg, NameId::DunderTypingIsUnpackedTypevartuple)?
                .is_some_and(|flag| is_truthy(py, obj_from_bits(flag.bits())));
            if exception_pending(py) {
                return None;
            }
            let value = if let Some(subst) = optional(py, arg, NameId::DunderTypingSubst)? {
                let Some(replacement) = self.replacement(arg) else {
                    return type_error(
                        py,
                        &format!(
                            "argument {} with __typing_subst__ was not found in __parameters__",
                            format_obj(py, obj_from_bits(arg))
                        ),
                    );
                };
                owned(py, unsafe { call_callable1(py, subst.bits(), replacement) })?
            } else {
                self.nested(py, arg)?
            };
            if unpack {
                let Some(ptr) = tuple_ptr(value.bits()) else {
                    return type_error(
                        py,
                        &format!(
                            "expected __typing_subst__ of {} objects to return a tuple, not {}",
                            type_name(py, obj_from_bits(arg)),
                            type_name(py, obj_from_bits(value.bits()))
                        ),
                    );
                };
                append_tuple(py, &mut result, ptr)?;
            } else {
                push(py, &mut result, value)?;
            }
        }
        owned(
            py,
            if is_list {
                allocated(alloc_list(py, result.as_bits_slice()))
            } else {
                tuple(py, result.as_bits_slice())
            },
        )
    }
}
fn specialize(py: &PyToken<'_>, receiver: u64, key: u64) -> Option<u64> {
    let params = get(py, receiver, NameId::DunderParameters)?;
    let params = unsafe { pin_tuple(py, tuple_ptr(params.bits())?) }?;
    if params.is_empty() {
        return type_error(
            py,
            &format!(
                "{} is not a generic class",
                format_obj(py, obj_from_bits(receiver))
            ),
        );
    }
    let supplied = prepare_arguments(py, receiver, &params, key)?;
    let supplied = unsafe { pin_tuple(py, tuple_ptr(supplied.bits())?) }?;
    if supplied.len() != params.len() {
        let which = if supplied.len() > params.len() {
            "many"
        } else {
            "few"
        };
        return type_error(
            py,
            &format!(
                "Too {which} arguments for {}; actual {}, expected {}",
                format_obj(py, obj_from_bits(receiver)),
                supplied.len(),
                params.len()
            ),
        );
    }
    let arguments = get(py, receiver, NameId::DunderArgs)?;
    let replacements = Substitution {
        parameters: &params,
        supplied: &supplied,
    }
    .replace(py, arguments.bits())?;
    if type_of_bits(py, receiver) == builtin_classes(py).union_type {
        let args = unsafe { pin_tuple(py, tuple_ptr(replacements.bits())?) }?;
        checked_union(py, &args)
    } else {
        let origin = get(py, receiver, NameId::DunderOrigin)?;
        Some(super::molt_generic_alias_new_attached_body(
            py,
            origin.bits(),
            replacements.bits(),
        ))
    }
}
pub(crate) extern "C" fn typing_specialize(context: u64, receiver: u64, key: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        specialize(py, receiver, key).unwrap_or_else(none)
    })
}
