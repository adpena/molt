//! Declaring builtin rich-comparison storage contracts.
//!
//! Ordinary descriptors and exact-type/C-ABI fast paths enter this same typed
//! authority. Only child elements dispatch Python equality; the outer receiver
//! never re-enters the generic operator from its builtin descriptor.
use super::*;
use crate::BuiltinExc;
use crate::TypeNameForm;
use crate::builtins::functions::native_callable::{NativeCallableIdentity, NativeCallableKind};
use crate::builtins::numbers::{compare_bigint_float, int_subclass_value_bits_raw};
use crate::builtins::type_names::{class_type_name, object_type_name};
use crate::object::ops::as_float_extended;
use num_bigint::BigInt;

mod containers;
mod immutable;
mod memoryview;

// One declaring-owner map drives both directions, without a parallel ordinal
// registry. The C ABI carries the actual declaring class handle and operation.
macro_rules! comparison_families {
    ($( $family:ident => $owner:ident; )*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum BuiltinComparison { $( $family, )* }
        impl BuiltinComparison {
            pub(crate) fn owner(self, py: &PyToken<'_>) -> u64 {
                let classes = builtin_classes(py);
                match self { $( Self::$family => classes.$owner, )* }
            }
            pub(crate) fn from_owner(py: &PyToken<'_>, owner: u64) -> Option<Self> {
                let classes = builtin_classes(py);
                $( if owner == classes.$owner { return Some(Self::$family); } )*
                None
            }
        }
    };
}

comparison_families! {
    Int => int;
    Float => float;
    Complex => complex;
    Dict => dict;
    Frozendict => frozendict;
    Set => set;
    Frozenset => frozenset;
    Range => range;
    MemoryView => memoryview;
    Slice => slice;
    GenericAlias => generic_alias;
    Union => union_type;
    DictKeys => dict_keys;
    DictItems => dict_items;
    BuiltinFunction => builtin_function_or_method;
    MethodWrapper => method_wrapper;
}

fn physical_type(value: MoltObject) -> Option<u32> {
    value.as_ptr().map(|ptr| unsafe { object_type_id(ptr) })
}

fn integer_payload(value: MoltObject) -> Option<MoltObject> {
    let value = int_subclass_value_bits_raw(value.bits())
        .map(obj_from_bits)
        .unwrap_or(value);
    (value.is_int() || value.is_bool() || bigint_ptr_from_bits(value.bits()).is_some())
        .then_some(value)
}

fn integer_value(value: MoltObject) -> Option<BigInt> {
    let value = integer_payload(value)?;
    if value.is_int() {
        return Some(BigInt::from(value.as_int_unchecked()));
    }
    if let Some(value) = value.as_bool() {
        return Some(BigInt::from(u8::from(value)));
    }
    bigint_ptr_from_bits(value.bits()).map(|ptr| unsafe { bigint_ref(ptr).clone() })
}

fn float_value(value: MoltObject) -> Option<f64> {
    as_float_extended(value)
}

impl BuiltinComparison {
    fn accepts(self, py: &PyToken<'_>, value: MoltObject) -> bool {
        match self {
            Self::Int => integer_payload(value).is_some(),
            Self::Float => float_value(value).is_some(),
            Self::Complex => complex_ptr_from_bits(value.bits()).is_some(),
            Self::Dict => value.as_ptr().is_some_and(|ptr| unsafe {
                object_type_id(ptr) == TYPE_ID_DICT
                    || crate::object::layout::dict_subclass_storage_slot(ptr).is_some()
            }),
            Self::Frozendict => physical_type(value) == Some(TYPE_ID_FROZENDICT),
            Self::Set => physical_type(value) == Some(TYPE_ID_SET),
            Self::Frozenset => physical_type(value) == Some(TYPE_ID_FROZENSET),
            Self::Range => physical_type(value) == Some(TYPE_ID_RANGE),
            Self::MemoryView => physical_type(value) == Some(TYPE_ID_MEMORYVIEW),
            Self::Slice => physical_type(value) == Some(TYPE_ID_SLICE),
            Self::GenericAlias => physical_type(value) == Some(TYPE_ID_GENERIC_ALIAS),
            Self::Union => physical_type(value) == Some(TYPE_ID_UNION),
            Self::DictKeys => physical_type(value) == Some(TYPE_ID_DICT_KEYS_VIEW),
            Self::DictItems => physical_type(value) == Some(TYPE_ID_DICT_ITEMS_VIEW),
            Self::BuiltinFunction | Self::MethodWrapper => {
                native_callable(py, value).is_some_and(|(family, _)| family == self)
            }
        }
    }

    pub(crate) fn invoke(self, py: &PyToken<'_>, left: u64, right: u64, op: RichCompareOp) -> u64 {
        match self.invoke_value(py, left, right, op) {
            CompareValueOutcome::Value(bits) => bits,
            CompareValueOutcome::NotComparable => not_implemented_bits(py),
            CompareValueOutcome::Error => MoltObject::none().bits(),
        }
    }

    pub(crate) fn invoke_value(
        self,
        py: &PyToken<'_>,
        left: u64,
        right: u64,
        op: RichCompareOp,
    ) -> CompareValueOutcome {
        let left = obj_from_bits(left);
        if !self.accepts(py, left) {
            raise_exception::<()>(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "descriptor '{}' requires a '{}' object but received a '{}'",
                    rich_compare_name_id(op).as_str(),
                    class_type_name(py, TypeNameForm::TpName100, self.owner(py)),
                    object_type_name(py, TypeNameForm::TpName100, left.bits()),
                ),
            );
            return CompareValueOutcome::Error;
        }
        self.compare(py, left, obj_from_bits(right), op)
    }

    pub(crate) fn invoke_contains(self, py: &PyToken<'_>, view: u64, item: u64) -> u64 {
        if !matches!(self, Self::DictKeys | Self::DictItems)
            || !self.accepts(py, obj_from_bits(view))
        {
            return raise_exception(
                py,
                BuiltinExc::TypeError,
                &format!(
                    "descriptor '__contains__' requires a '{}' object but received a '{}'",
                    class_type_name(py, TypeNameForm::TpName100, self.owner(py)),
                    object_type_name(py, TypeNameForm::TpName100, view),
                ),
            );
        }
        match containers::view_contains(py, self, view, item) {
            Ok(found) if !exception_pending(py) => MoltObject::from_bool(found).bits(),
            Ok(_) => MoltObject::none().bits(),
            Err(molt_runtime_core::ErrorIndicatorSet) => MoltObject::none().bits(),
        }
    }

    pub(crate) fn compare(
        self,
        py: &PyToken<'_>,
        left: MoltObject,
        right: MoltObject,
        op: RichCompareOp,
    ) -> CompareValueOutcome {
        if !self.accepts(py, left) {
            return CompareValueOutcome::NotComparable;
        }
        let _left = Pin::borrow(py, left.bits());
        let _right = Pin::borrow(py, right.bits());
        match self {
            Self::Int | Self::Float | Self::Complex => numeric(self, left, right, op),
            Self::Dict | Self::Frozendict => containers::dict(py, left, right, op),
            Self::Set | Self::Frozenset | Self::DictKeys | Self::DictItems => {
                containers::set_like(py, self, left, right, op)
            }
            Self::Range => immutable::range(left, right, op),
            Self::Slice => immutable::slice(py, left, right, op),
            Self::GenericAlias => immutable::generic_alias(py, left, right, op),
            Self::Union => crate::builtins::types::union_type::compare(py, left, right, op),
            Self::MemoryView => memoryview::compare(py, left, right, op),
            Self::BuiltinFunction | Self::MethodWrapper => {
                let (left, right) = (native_callable(py, left), native_callable(py, right));
                let same_family = left.map(|(family, _)| family) == right.map(|(family, _)| family);
                if !op.is_equality() || !same_family {
                    return CompareValueOutcome::NotComparable;
                }
                equality(Ok(left == right), op)
            }
        }
    }
}

pub(crate) fn family_for_owner(py: &PyToken<'_>, owner: u64) -> Option<BuiltinComparison> {
    BuiltinComparison::from_owner(py, owner)
}

pub(crate) fn family_for_value(py: &PyToken<'_>, value: MoltObject) -> Option<BuiltinComparison> {
    use BuiltinComparison::*;
    if integer_payload(value).is_some() {
        return Some(Int);
    }
    if float_value(value).is_some() {
        return Some(Float);
    }
    match physical_type(value)? {
        TYPE_ID_COMPLEX => Some(Complex),
        TYPE_ID_DICT => Some(Dict),
        TYPE_ID_FROZENDICT => Some(Frozendict),
        TYPE_ID_OBJECT if Dict.accepts(py, value) => Some(Dict),
        TYPE_ID_SET => Some(Set),
        TYPE_ID_FROZENSET => Some(Frozenset),
        TYPE_ID_RANGE => Some(Range),
        TYPE_ID_MEMORYVIEW => Some(MemoryView),
        TYPE_ID_SLICE => Some(Slice),
        TYPE_ID_GENERIC_ALIAS => Some(GenericAlias),
        TYPE_ID_UNION => Some(Union),
        TYPE_ID_DICT_KEYS_VIEW => Some(DictKeys),
        TYPE_ID_DICT_ITEMS_VIEW => Some(DictItems),
        TYPE_ID_FUNCTION | TYPE_ID_BOUND_METHOD => {
            native_callable(py, value).map(|(family, _)| family)
        }
        _ => None,
    }
}

/// `builtin_method` inherits both slots of `builtin_function_or_method`.
fn native_callable(
    py: &PyToken<'_>,
    value: MoltObject,
) -> Option<(BuiltinComparison, NativeCallableIdentity)> {
    let (kind, identity) = NativeCallableIdentity::of(py, value.bits())?;
    let family = if kind == NativeCallableKind::MethodWrapper {
        BuiltinComparison::MethodWrapper
    } else {
        BuiltinComparison::BuiltinFunction
    };
    Some((family, identity))
}

fn boolean(value: bool) -> CompareValueOutcome {
    CompareValueOutcome::Value(MoltObject::from_bool(value).bits())
}

fn equality(
    value: Result<bool, molt_runtime_core::ErrorIndicatorSet>,
    op: RichCompareOp,
) -> CompareValueOutcome {
    match value {
        Ok(value) => boolean(if op == RichCompareOp::Ne {
            !value
        } else {
            value
        }),
        Err(molt_runtime_core::ErrorIndicatorSet) => CompareValueOutcome::Error,
    }
}

fn element_equal(
    py: &PyToken<'_>,
    left: u64,
    right: u64,
) -> Result<bool, molt_runtime_core::ErrorIndicatorSet> {
    match compare_object_eq_bool(py, obj_from_bits(left), obj_from_bits(right)) {
        CompareBoolOutcome::True => Ok(true),
        CompareBoolOutcome::False => Ok(false),
        CompareBoolOutcome::Error | CompareBoolOutcome::NotComparable => {
            Err(molt_runtime_core::ErrorIndicatorSet)
        }
    }
}

struct Pin<'a, 'py> {
    py: &'a PyToken<'py>,
    bits: u64,
}
impl<'a, 'py> Pin<'a, 'py> {
    fn borrow(py: &'a PyToken<'py>, bits: u64) -> Self {
        inc_ref_bits(py, bits);
        Self { py, bits }
    }
    fn adopt(py: &'a PyToken<'py>, bits: u64) -> Self {
        Self { py, bits }
    }
}
impl Drop for Pin<'_, '_> {
    fn drop(&mut self) {
        dec_ref_bits(self.py, self.bits);
    }
}

fn numeric(
    family: BuiltinComparison,
    left: MoltObject,
    right: MoltObject,
    op: RichCompareOp,
) -> CompareValueOutcome {
    if family == BuiltinComparison::Complex {
        if !op.is_equality() {
            return CompareValueOutcome::NotComparable;
        }
        let lhs = unsafe { complex_parts(complex_ptr_from_bits(left.bits()).unwrap()) };
        let equal = if let Some(ptr) = complex_ptr_from_bits(right.bits()) {
            let rhs = unsafe { complex_parts(ptr) };
            lhs.re == rhs.re && lhs.im == rhs.im
        } else if let Some(rhs) = integer_value(right) {
            lhs.im == 0.0 && compare_bigint_float(&rhs, lhs.re) == Some(Ordering::Equal)
        } else if let Some(rhs) = float_value(right) {
            lhs.im == 0.0 && lhs.re == rhs
        } else {
            return CompareValueOutcome::NotComparable;
        };
        return equality(Ok(equal), op);
    }
    let order = if family == BuiltinComparison::Int {
        // int's declaring slot declines float/complex; reflection owns them.
        let Some(rhs) = integer_value(right) else {
            return CompareValueOutcome::NotComparable;
        };
        Some(integer_value(left).unwrap().cmp(&rhs))
    } else {
        let lhs = float_value(left).unwrap();
        if let Some(rhs) = float_value(right) {
            lhs.partial_cmp(&rhs)
        } else if let Some(rhs) = integer_value(right) {
            compare_bigint_float(&rhs, lhs).map(Ordering::reverse)
        } else {
            return CompareValueOutcome::NotComparable;
        }
    };
    boolean(op.test_partial(order))
}
