//! The types of a template string: `string.templatelib.Template`,
//! `Interpolation` and the template's iterator. The runtime owns them, so a
//! template needs no Python module. The pinned library takes its two classes
//! from a template value.
//! Semantics: CPython v3.15.2 Objects/{templateobject,interpolationobject}.c.
use super::native_class::{
    self, Entry, Row, allocated, get, is_string, method, none, owned, retain, row, slot, text,
    tuple, type_error,
};
use super::native_descriptors::NativeDescriptorFlavor::{self, GetSet, Member as Stored};
use super::native_descriptors::{AttributeCallbacks, NativeAttribute};
use super::{
    ClassSemanticPolicy, NativeDescriptorSelector, RuntimeClassLayout,
    init_cached_runtime_class_configured, types_state,
};
use crate::TypeNameForm;
use crate::builtins::classes::class_fully_qualified_name;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::module_table::ensure_root;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::type_names::object_type_name;
use crate::builtins::type_ops::type_of_bits;
use crate::object::ops_arith::native_slots;
use crate::object::ops_format::{string_obj_bytes, with_string_bytes};
use crate::object::{
    ObjectShapeId as Shape, class_storage::ClassSlotPolicy, layout::native_descriptor_operation,
    seq_access::with_immutable_tuple_slice,
};
use crate::*;
use molt_codegen_abi::{
    InterpolationPayload, TemplateIteratorPayload, TemplateMember as Member, TemplatePayload,
};
use molt_runtime_core::{ProtectedRuntimeValue as Owned, RuntimeRoot};

/// CPython's `%T` for the type of `value`.
fn full_type_name(py: &PyToken<'_>, value: u64) -> String {
    String::from_utf8_lossy(&class_fully_qualified_name(py, type_of_bits(py, value))).into_owned()
}

/// A payload whose object shape identifies it.
trait Payload: Sized {
    const LAYOUT: (Shape, usize);
    fn pointer(value: u64) -> Option<*mut Self> {
        let ptr = obj_from_bits(value).as_ptr()?;
        (unsafe { object_type_id(ptr) } == TYPE_ID_OBJECT
            && crate::object::object_shape_id(ptr) == Self::LAYOUT.0)
            .then(|| ptr.cast())
    }
    fn read<'a>(value: u64) -> Option<&'a Self> {
        Self::pointer(value).map(|ptr| unsafe { &*ptr })
    }
    fn receive<'a>(py: &PyToken<'_>, value: u64) -> Option<&'a Self> {
        let payload = Self::read(value);
        if payload.is_none() {
            type_error::<()>(py, "invalid template string receiver");
        }
        payload
    }
}
impl Payload for TemplatePayload {
    const LAYOUT: (Shape, usize) = (Shape::TypesTemplate, Self::INSTANCE_BYTES);
}
impl Payload for InterpolationPayload {
    const LAYOUT: (Shape, usize) = (Shape::TypesInterpolation, Self::INSTANCE_BYTES);
}
impl Payload for TemplateIteratorPayload {
    const LAYOUT: (Shape, usize) = (Shape::TypesTemplateIterator, Self::INSTANCE_BYTES);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    Template,
    Interpolation,
    Iterator,
}
impl Class {
    fn class(self, py: &PyToken<'_>) -> u64 {
        let state = types_state(py);
        let (slot, name, (shape, bytes)) = match self {
            Self::Template => (
                &state.template_class,
                NameId::Template,
                TemplatePayload::LAYOUT,
            ),
            Self::Interpolation => (
                &state.interpolation_class,
                NameId::Interpolation,
                InterpolationPayload::LAYOUT,
            ),
            Self::Iterator => (
                &state.template_iterator_class,
                NameId::TemplateIter,
                TemplateIteratorPayload::LAYOUT,
            ),
        };
        let layout = RuntimeClassLayout {
            semantics: ClassSemanticPolicy::static_type(false),
            native_module: Some(RuntimeRoot::StringTemplatelib.name()),
            layout_size: bytes as i64,
            native_state: Some(shape),
            native_slots: Some(ClassSlotPolicy::default()),
        };
        init_cached_runtime_class_configured(py, slot, name.as_str(), layout, |owner, dict| {
            native_class::install(py, self, SURFACE, owner, dict)
        })
    }
}

const fn member(
    name: NameId,
    flavor: NativeDescriptorFlavor,
    field: Member,
    doc: &'static str,
) -> Entry {
    Entry::Field(NativeAttribute {
        name,
        flavor,
        operation: NativeDescriptorSelector::Template(field),
        doc: Some(doc),
        callbacks: AttributeCallbacks {
            getter: fn_ref!(template_get),
            writers: None,
        },
    })
}
const fn generic(doc: &'static str) -> Entry {
    Entry::Method(
        NameId::DunderClassGetitem,
        Kind::ClassMethodDescriptor,
        fn_ref!(molt_generic_alias_new),
        2,
        Some(doc),
    )
}
/// The parameters of `Interpolation`, which are its fields too.
const PARAMETERS: [NameId; 4] = [
    NameId::Value,
    NameId::Expression,
    NameId::Conversion,
    NameId::FormatSpec,
];
const TEMPLATE: &[Class] = &[Class::Template];
const INTERPOLATION: &[Class] = &[Class::Interpolation];
const ITERATOR: &[Class] = &[Class::Iterator];
const VALUES: &[Class] = &[Class::Template, Class::Interpolation];
const PARTS: &[Class] = &[Class::Template, Class::Iterator];

#[rustfmt::skip]
const SURFACE: &[Row<Class>] = &[
    row(14, TEMPLATE, Entry::Text(NameId::DunderDoc, "Template object")),
    row(14, INTERPOLATION, Entry::Text(NameId::DunderDoc, "Interpolation object")),
    row(14, ITERATOR, Entry::Text(NameId::DunderDoc, "Template iterator object")),
    row(14, TEMPLATE, Entry::Variadic(NameId::DunderNew, Kind::Constructor, fn_ref!(template_new))),
    row(14, INTERPOLATION, Entry::Variadic(NameId::DunderNew, Kind::Constructor, fn_ref!(interpolation_new))),
    row(14, VALUES, slot(NameId::DunderRepr, fn_ref!(template_repr), 1)),
    row(14, PARTS, slot(NameId::DunderIter, fn_ref!(template_iter), 1)),
    row(14, ITERATOR, slot(NameId::DunderNext, fn_ref!(template_iterator_next), 1)),
    row(14, TEMPLATE, slot(NameId::DunderAdd, fn_ref!(template_add), 2)),
    row(14, TEMPLATE, method(NameId::DunderReduce, fn_ref!(template_reduce), 1)),
    row(14, INTERPOLATION, Entry::Method(
        NameId::DunderReduce, Kind::MethodDescriptor, fn_ref!(interpolation_reduce), 1,
        Some("__reduce__() -> (cls, state)"),
    )),
    row(14, TEMPLATE, generic("Template supports [] for generic usage")),
    row(14, INTERPOLATION, generic("Interpolations are generic over the types of their values")),
    row(14, INTERPOLATION, Entry::Names(NameId::DunderMatchArgs, &PARAMETERS)),
    row(14, TEMPLATE, member(NameId::Strings, Stored, Member::Strings, "Strings")),
    row(14, TEMPLATE, member(NameId::Interpolations, Stored, Member::Interpolations, "Interpolations")),
    row(14, TEMPLATE, member(NameId::Values, GetSet, Member::Values, "Values of interpolations")),
    row(14, INTERPOLATION, member(NameId::Value, Stored, Member::Value, "Value")),
    row(14, INTERPOLATION, member(NameId::Expression, Stored, Member::Expression, "Expression")),
    row(14, INTERPOLATION, member(NameId::Conversion, Stored, Member::Conversion, "Conversion")),
    row(14, INTERPOLATION, member(NameId::FormatSpec, Stored, Member::FormatSpec, "Format specifier")),
];

/// A new object of `class`. `edges` are the owned values of `payload`.
fn publish<T: Payload>(py: &PyToken<'_>, class: u64, edges: &[u64], payload: T) -> u64 {
    if class == 0 || exception_pending(py) {
        return none();
    }
    let result = crate::object::builders::alloc_class_instance(py, T::LAYOUT.1, class);
    let Some(ptr) = obj_from_bits(result).as_ptr() else {
        return none();
    };
    for &edge in edges {
        inc_ref_bits(py, edge);
    }
    unsafe {
        ptr.cast::<T>().write(payload);
        crate::object::gc::gc_publish_initialized(py, ptr);
    }
    result
}

/// The parts of one template, or of two that `+` joins. Two adjacent strings
/// are one string, and an empty string separates two interpolations.
#[derive(Default)]
struct Parts<'a> {
    strings: Vec<Owned<'a>>,
    interpolations: Vec<Owned<'a>>,
}
impl<'a> Parts<'a> {
    fn push(&mut self, py: &'a PyToken<'_>, value: u64) -> Option<()> {
        let open = self.strings.len() > self.interpolations.len();
        if !is_string(value) {
            if !open {
                self.strings.push(owned(py, text(py, ""))?);
            }
            self.interpolations
                .push(Owned::retain(py.core_token(), value));
        } else if let Some(last) = self.strings.last_mut().filter(|_| open) {
            // The physical `str` concatenation: no override runs.
            *last = owned(py, native_slots::sequence_add(py, last.bits(), value))?;
        } else {
            self.strings.push(Owned::retain(py.core_token(), value));
        }
        Some(())
    }
    fn push_template(&mut self, py: &'a PyToken<'_>, template: &TemplatePayload) -> Option<()> {
        (0..)
            .map_while(|index| part(template, index))
            .try_for_each(|part| self.push(py, part))
    }
    fn finish(mut self, py: &'a PyToken<'_>) -> Option<u64> {
        if self.strings.len() == self.interpolations.len() {
            self.strings.push(owned(py, text(py, ""))?);
        }
        let pack = |values: &[Owned<'_>]| {
            let bits: Vec<u64> = values.iter().map(Owned::bits).collect();
            owned(py, tuple(py, &bits))
        };
        let (strings, fields) = (pack(&self.strings)?, pack(&self.interpolations)?);
        let (strings, fields) = (strings.bits(), fields.bits());
        Some(molt_template_attached_body(py, strings, fields))
    }
}

fn item(values: u64, index: usize) -> Option<u64> {
    let ptr = obj_from_bits(values).as_ptr()?;
    unsafe { with_immutable_tuple_slice(ptr, |items| items.get(index).copied()) }.flatten()
}
/// Part `index` of the alternating strings and interpolations.
fn part(template: &TemplatePayload, index: usize) -> Option<u64> {
    let values = if index.is_multiple_of(2) {
        template.strings
    } else {
        template.interpolations
    };
    item(values, index / 2)
}

/// The value of a template string. The compiler gives the strings and the
/// interpolations of the literal, one more string than interpolations.
pub(crate) fn molt_template_attached_body(
    _py: &crate::PyToken<'_>,
    strings: u64,
    interpolations: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let payload = TemplatePayload {
            strings,
            interpolations,
        };
        let class = Class::Template.class(py);
        publish(py, class, &payload.owned_values(), payload)
    })
}
/// The value of one replacement field of a template string.
pub(crate) fn molt_interpolation_attached_body(
    _py: &crate::PyToken<'_>,
    value: u64,
    expression: u64,
    conversion: u64,
    format_spec: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, py, {
        let payload = InterpolationPayload {
            value,
            expression,
            conversion,
            format_spec,
        };
        let class = Class::Interpolation.class(py);
        publish(py, class, &payload.owned_values(), payload)
    })
}

pub(crate) extern "C" fn template_new(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) = NativeArguments::read(py, "Template", args, kwargs) else {
            return none();
        };
        if call.new_receiver(py, Class::Template.class(py)).is_none() {
            return none();
        }
        if !call.keyword_view().is_empty() {
            return type_error(py, "Template.__new__ only accepts *args arguments");
        }
        if let Some(&wrong) = call
            .values()
            .iter()
            .find(|&&value| !is_string(value) && InterpolationPayload::read(value).is_none())
        {
            let given = full_type_name(py, wrong);
            let expected = "need to be of type 'str' or 'Interpolation'";
            return type_error(
                py,
                &format!("Template.__new__ *args {expected}, got {given}"),
            );
        }
        let mut parts = Parts::default();
        call.values()
            .iter()
            .try_for_each(|&value| parts.push(py, value))
            .and_then(|()| parts.finish(py))
            .unwrap_or_else(none)
    })
}
pub(crate) extern "C" fn interpolation_new(context: u64, args: u64, kwargs: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(call) = NativeArguments::read(py, "Interpolation", args, kwargs) else {
            return none();
        };
        let class = Class::Interpolation.class(py);
        if call.new_receiver(py, class).is_none() {
            return none();
        }
        let names = PARAMETERS.map(NameId::as_str);
        let Some(bound) = call.named(py, "Interpolation", names, 1) else {
            return none();
        };
        let Some(empty) = owned(py, text(py, "")) else {
            return none();
        };
        let defaults = [none(), empty.bits(), none(), empty.bits()];
        let fields = std::array::from_fn(|index| bound[index].unwrap_or(defaults[index]));
        // The C converters run in this order. Only the conversion's own
        // converter names a class with its module.
        for index in 1..names.len() {
            let (name, value) = (names[index], fields[index]);
            let conversion = PARAMETERS[index] == NameId::Conversion;
            if conversion && value == none() {
                continue;
            }
            let known = |bytes: &[u8]| !conversion || matches!(bytes, b"s" | b"a" | b"r");
            let (kind, expected) = match unsafe { with_string_bytes(obj_from_bits(value), known) } {
                Some(true) => continue,
                Some(false) => (BuiltinExc::ValueError, "one of 's', 'a' or 'r'".to_owned()),
                None => {
                    let given = match conversion {
                        true => full_type_name(py, value),
                        false => object_type_name(py, TypeNameForm::BadArgument, value),
                    };
                    (BuiltinExc::TypeError, format!("str, not {given}"))
                }
            };
            let message = format!("Interpolation() argument '{name}' must be {expected}");
            return raise_exception(py, kind, &message);
        }
        let [value, expression, conversion, format_spec] = fields;
        molt_interpolation_attached_body(py, value, expression, conversion, format_spec)
    })
}

pub(crate) extern "C" fn template_get(context: u64, descriptor: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let field = obj_from_bits(descriptor)
            .as_ptr()
            .and_then(|ptr| unsafe { native_descriptor_operation(ptr) });
        let Some(NativeDescriptorSelector::Template(field)) = field else {
            return type_error(py, "invalid template string member");
        };
        let template = TemplatePayload::read(value);
        let interpolation = InterpolationPayload::read(value);
        let bits = match (field, template, interpolation) {
            (Member::Strings, Some(template), _) => template.strings,
            (Member::Interpolations, Some(template), _) => template.interpolations,
            (Member::Values, Some(template), _) => {
                let values: Vec<u64> = (0..)
                    .map_while(|index| item(template.interpolations, index))
                    .filter_map(InterpolationPayload::read)
                    .map(|interpolation| interpolation.value)
                    .collect();
                return tuple(py, &values);
            }
            (Member::Value, _, Some(interpolation)) => interpolation.value,
            (Member::Expression, _, Some(interpolation)) => interpolation.expression,
            (Member::Conversion, _, Some(interpolation)) => interpolation.conversion,
            (Member::FormatSpec, _, Some(interpolation)) => interpolation.format_spec,
            _ => return type_error(py, "invalid template string receiver"),
        };
        retain(py, bits)
    })
}

/// `Template(strings=…, interpolations=…)` or `Interpolation(…, …, …, …)`.
pub(crate) extern "C" fn template_repr(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let (name, labels, fields) = if let Some(template) = TemplatePayload::read(value) {
            let labels = ["strings=", "interpolations="];
            (NameId::Template, labels, template.owned_values().to_vec())
        } else if let Some(interpolation) = InterpolationPayload::receive(py, value) {
            let fields = interpolation.owned_values().to_vec();
            (NameId::Interpolation, [""; 2], fields)
        } else {
            return none();
        };
        let mut shown = name.as_str().as_bytes().to_vec();
        for (index, field) in fields.into_iter().enumerate() {
            shown.extend(if index == 0 { "(" } else { ", " }.as_bytes());
            shown.extend(labels.get(index).unwrap_or(&"").as_bytes());
            let Some(text) = owned(py, molt_repr_from_obj_attached_body(py, field)) else {
                return none();
            };
            shown.extend(string_obj_bytes(obj_from_bits(text.bits())).unwrap_or_default());
        }
        shown.push(b')');
        allocated(alloc_string(py, &shown))
    })
}

/// `sq_concat`: both operands are templates, and no other type joins one.
pub(crate) extern "C" fn template_add(context: u64, left: u64, right: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(first) = TemplatePayload::receive(py, left) else {
            return none();
        };
        let Some(second) = TemplatePayload::read(right) else {
            let library = RuntimeRoot::StringTemplatelib.name();
            let given = full_type_name(py, right);
            let message = format!("(not \"{given}\") to {library}.Template");
            return type_error(
                py,
                &format!("can only concatenate {library}.Template {message}"),
            );
        };
        let mut parts = Parts::default();
        parts
            .push_template(py, first)
            .and_then(|()| parts.push_template(py, second))
            .and_then(|()| parts.finish(py))
            .unwrap_or_else(none)
    })
}

/// The library function rebuilds the template, as the pickle format needs a
/// name for it. This is the one read of the library from a template.
pub(crate) extern "C" fn template_reduce(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(template) = TemplatePayload::receive(py, value) else {
            return none();
        };
        let rebuild = owned(py, ensure_root(py, RuntimeRoot::StringTemplatelib))
            .and_then(|library| get(py, library.bits(), NameId::PrivateTemplateUnpickle));
        let Some(rebuild) = rebuild else {
            return none();
        };
        reduction(py, rebuild.bits(), &template.owned_values())
    })
}
pub(crate) extern "C" fn interpolation_reduce(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(interpolation) = InterpolationPayload::receive(py, value) else {
            return none();
        };
        let class = Class::Interpolation.class(py);
        reduction(py, class, &interpolation.owned_values())
    })
}
fn reduction(py: &PyToken<'_>, callable: u64, arguments: &[u64]) -> u64 {
    match owned(py, tuple(py, arguments)) {
        Some(arguments) => tuple(py, &[callable, arguments.bits()]),
        None => none(),
    }
}

/// `__iter__` of a template and of its iterator.
pub(crate) extern "C" fn template_iter(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        if TemplateIteratorPayload::read(value).is_some() {
            return retain(py, value);
        }
        if TemplatePayload::receive(py, value).is_none() {
            return none();
        }
        let payload = TemplateIteratorPayload {
            template: value,
            position: MoltObject::from_int(0).bits(),
        };
        publish(py, Class::Iterator.class(py), &[value], payload)
    })
}
/// The next part that is an interpolation or a string with text.
pub(crate) extern "C" fn template_iterator_next(context: u64, value: u64) -> u64 {
    let py = unsafe { PyToken::from_attached_context(context) };
    crate::with_attached_entry_nopanic!(py, py, {
        let Some(iterator) = TemplateIteratorPayload::pointer(value) else {
            return type_error(py, "invalid template string receiver");
        };
        if let Some(template) = TemplatePayload::read(unsafe { (*iterator).template }) {
            let position = unsafe { &raw mut (*iterator).position };
            let mut index = to_i64(obj_from_bits(unsafe { *position })).unwrap_or(0) as usize;
            while let Some(part) = part(template, index) {
                index += 1;
                unsafe { *position = MoltObject::from_int(index as i64).bits() };
                if unsafe { with_string_bytes(obj_from_bits(part), <[u8]>::is_empty) } != Some(true)
                {
                    return retain(py, part);
                }
            }
        }
        raise_exception(py, BuiltinExc::StopIteration, "")
    })
}

include!("../../attached_exports_generated/builtins/types/template.rs");
