//! The syntax tree node types of CPython's `_ast`.
//!
//! `AST` has the only native methods. Each other type is an ordinary heap type
//! that `type()` builds from one row of the pinned ASDL file, as `make_type`
//! does in Python/Python-ast.c.
use crate::builtins::classes::{class_fully_qualified_name, class_short_name, class_tp_name};
use crate::builtins::collections::attached;
use crate::builtins::exceptions::raise_exception_bytes;
use crate::builtins::functions::native_callable::NativeCallableKind as Kind;
use crate::builtins::native_arguments::NativeArguments;
use crate::builtins::type_ops::type_of_bits;
use crate::builtins::types::{
    ClassSemanticPolicy, NO_RUNTIME_ARGUMENT_NAMES, RuntimeClassLayout,
    RuntimeClassMethodSpec as Method, RuntimeMethodSignature, call_with_kwargs,
    configure_runtime_class_methods, init_cached_runtime_class_configured,
    molt_generic_alias_new_attached_body, molt_type_new_attached_body, types_state,
};
use crate::builtins::warnings_ext::emit_deprecation_warning;
use crate::c_api::{c_dict_storage, new_set_from_iterable};
use crate::object::class_storage::{
    ClassDeclaration, ClassSlotPolicy, class_declare, class_declares,
};
use crate::object::iterable::OwnedIterator;
use crate::object::ops::dict_read_backing_bits;
use crate::object::ops_arith::union_slot_result;
use crate::object::ops_compare::{CompareBoolOutcome, compare_object_eq_bool};
use crate::object::ops_dict::{DictSnapshotKind, dict_snapshot};
use crate::object::ops_format::{ReprGuard, string_obj_bytes};
use crate::object::ops_hash::HashContext;
use crate::object::ops_set::{
    SetContainsPolicy, molt_set_difference_update_attached_body, set_contains, set_snapshot,
    set_update_iterable,
};
use crate::object::ops_sys::runtime_target_minor;
use crate::object::seq_access::{PinnedSequenceSnapshot, pin_tuple};
use crate::object::sequence_index::{sequence_item_at_index, sequence_length};
use crate::*;
use molt_runtime_core::ProtectedRuntimeValue as Owned;
use std::sync::atomic::Ordering;

#[path = "ast_schema_generated.rs"]
mod schema;

/// The position of a node name in the generated name list.
#[derive(Clone, Copy, PartialEq, Eq)]
struct NodeId(u8);

#[derive(Clone, Copy)]
enum FieldKind {
    Str,
    Int,
    Object,
    Node(NodeId),
}

#[derive(Clone, Copy)]
enum Quantity {
    One,
    Optional,
    Sequence,
}

struct Field {
    name: &'static str,
    kind: FieldKind,
    quantity: Quantity,
}

const fn field(name: &'static str, kind: FieldKind, quantity: Quantity) -> Field {
    Field {
        name,
        kind,
        quantity,
    }
}

struct Node {
    id: NodeId,
    name: &'static str,
    base: Option<NodeId>,
    fields: &'static [Field],
    /// None when the type inherits `_attributes`.
    attributes: Option<&'static [Field]>,
    doc: &'static str,
    is_abstract: bool,
}

fn none() -> u64 {
    MoltObject::none().bits()
}

fn owned<'a>(py: &'a PyToken<'_>, bits: u64) -> Option<Owned<'a>> {
    let value = unsafe { Owned::from_owned_bits(py.core_token(), bits) };
    (!exception_pending(py)).then_some(value)
}

fn object<'a>(py: &'a PyToken<'_>, ptr: *mut u8) -> Option<Owned<'a>> {
    if ptr.is_null() {
        return None;
    }
    owned(py, MoltObject::from_ptr(ptr).bits())
}

fn text<'a>(py: &'a PyToken<'_>, value: &str) -> Option<Owned<'a>> {
    object(py, alloc_string(py, value.as_bytes()))
}

fn bits_of(values: &[Owned<'_>]) -> Vec<u64> {
    values.iter().map(Owned::bits).collect()
}

/// Messages are bytes, so a lone surrogate in a name stays.
fn type_error<T>(py: &PyToken<'_>, message: &[&[u8]]) -> Option<T> {
    raise_exception_bytes(py, BuiltinExc::TypeError, &message.concat())
}

/// `getattr(value, name)`.
fn attribute<'a>(py: &'a PyToken<'_>, value: u64, name: NameId) -> Option<Owned<'a>> {
    owned(
        py,
        crate::molt_get_attr_name_attached_body(py, value, name.bits(py)),
    )
}

/// The attribute, or an inner None when it does not exist.
fn optional<'a>(py: &'a PyToken<'_>, value: u64, name: NameId) -> Option<Option<Owned<'a>>> {
    crate::builtins::attr::lookup_attribute(py, value, name.bits(py))
        .into_result()
        .ok()
        .map(|found| found.map(|bits| unsafe { Owned::from_owned_bits(py.core_token(), bits) }))
}

fn set_attribute(py: &PyToken<'_>, value: u64, name: u64, item: u64) -> Option<()> {
    let result = crate::molt_set_attr_name_attached_body(py, value, name, item);
    dec_ref_bits(py, result);
    (!exception_pending(py)).then_some(())
}

/// The type of `value` now. User code can give an object another type and
/// free the old one, so CPython reads the type again after each callback.
fn class_of<'a>(py: &'a PyToken<'_>, value: u64) -> Owned<'a> {
    Owned::retain(py.core_token(), type_of_bits(py, value))
}

/// `Py_TYPE(value)->tp_name`.
fn type_name(py: &PyToken<'_>, value: u64) -> Vec<u8> {
    class_tp_name(py, type_of_bits(py, value))
}

/// `_fields`, `_attributes` or a child list: any object. Each read asks the
/// object itself, in the order that CPython does.
struct Names<'a, 'py> {
    py: &'a PyToken<'py>,
    value: Owned<'a>,
}

impl<'a, 'py> Names<'a, 'py> {
    fn of(py: &'a PyToken<'py>, class: u64, name: NameId) -> Option<Self> {
        attribute(py, class, name).map(|value| Self { py, value })
    }

    /// An inner None says that the class has no such attribute.
    fn optional(py: &'a PyToken<'py>, class: u64, name: NameId) -> Option<Option<Self>> {
        Some(optional(py, class, name)?.map(|value| Self { py, value }))
    }

    fn len(&self) -> Option<usize> {
        usize::try_from(sequence_length(self.py, self.value.bits())?).ok()
    }

    fn get(&self, index: usize) -> Option<Owned<'a>> {
        let index = i64::try_from(index).ok()?;
        let bits = sequence_item_at_index(self.py, self.value.bits(), index);
        owned(self.py, bits)
    }

    fn contains(&self, name: u64) -> Option<bool> {
        let found = crate::molt_contains_attached_body(self.py, self.value.bits(), name);
        let found = owned(self.py, found)?;
        Some(is_truthy(self.py, obj_from_bits(found.bits())))
    }

    /// `PySequence_Index`, which iterates.
    fn index(&self, name: u64) -> Option<usize> {
        let mut names = OwnedIterator::new(self.py, self.value.bits())?;
        let mut index = 0;
        while let Some(candidate) = names.next().ok()? {
            let candidate = owned(self.py, candidate)?;
            let candidate = obj_from_bits(candidate.bits());
            match compare_object_eq_bool(self.py, candidate, obj_from_bits(name)) {
                CompareBoolOutcome::True => return Some(index),
                CompareBoolOutcome::Error => return None,
                CompareBoolOutcome::False | CompareBoolOutcome::NotComparable => {}
            }
            index += 1;
        }
        raise_exception(
            self.py,
            BuiltinExc::ValueError,
            "sequence.index(x): x not in sequence",
        )
    }
}

/// `PyDict_GetItemRef`: the borrowed value of `key`. An inner None says that
/// it is absent. An object that is not a dict is a `SystemError`.
fn entry(py: &PyToken<'_>, dict: u64, key: u64) -> Option<Option<u64>> {
    let table = c_dict_storage(py, dict_read_backing_bits(py, dict))?;
    unsafe { dict_get_in_place(py, table, key) }.ok()
}

/// `PyDict_Next`: the pairs of a dict. Another object has none.
fn entries<'a, 'py>(
    py: &'a PyToken<'py>,
    dict: u64,
) -> Option<Option<PinnedSequenceSnapshot<'a, 'py>>> {
    let Some(table) = dict_read_backing_bits(py, dict).ok()? else {
        return Some(None);
    };
    let table = obj_from_bits(table).as_ptr()?;
    unsafe { dict_snapshot(py, table, DictSnapshotKind::Entries) }.map(Some)
}

fn is_instance_of(py: &PyToken<'_>, value: u64, class: u64) -> bool {
    issubclass_bits(type_of_bits(py, value), class)
}

/// The `%T` spelling of the type of `value`.
fn qualified_type(py: &PyToken<'_>, value: u64) -> Vec<u8> {
    class_fully_qualified_name(py, type_of_bits(py, value))
}

/// The name of a node's type in a message: `%T` from 3.15, `tp_name` before.
fn owner_name(py: &PyToken<'_>, minor: i64, node: u64) -> Vec<u8> {
    if minor >= 15 {
        qualified_type(py, node)
    } else {
        type_name(py, node)
    }
}

fn plural(count: usize) -> &'static [u8] {
    if count == 1 { b"" } else { b"s" }
}

fn repr_text(py: &PyToken<'_>, value: u64) -> Option<Vec<u8>> {
    let text = owned(py, crate::molt_repr_builtin_attached_body(py, value))?;
    string_obj_bytes(obj_from_bits(text.bits()))
}

/// CPython's `'%U'`: the text between quotes, without escapes.
fn plain(py: &PyToken<'_>, value: u64) -> Option<Vec<u8>> {
    match string_obj_bytes(obj_from_bits(value)) {
        Some(text) => Some([b"'", text.as_slice(), b"'"].concat()),
        // CPython 3.15 reads a name of another type as a str, and can crash.
        None => repr_text(py, value),
    }
}

/// Names in a set, as CPython keeps them. The set decides their count, their
/// order and which name has no hash.
struct NameSet<'a, 'py> {
    py: &'a PyToken<'py>,
    set: Owned<'a>,
    storage: *mut u8,
}

impl<'a, 'py> NameSet<'a, 'py> {
    fn new(py: &'a PyToken<'py>, names: Option<&Names<'_, '_>>) -> Option<Self> {
        let set = new_set_from_iterable(names.map(|names| names.value.bits()), false);
        let storage = obj_from_bits(set).as_ptr()?;
        owned(py, set).map(|set| Self { py, set, storage })
    }

    fn extend(&self, names: &Names<'_, '_>) -> Option<()> {
        let names = names.value.bits();
        unsafe { set_update_iterable(self.py, self.storage, names, HashContext::SetElement) }.ok()
    }

    fn discard_all(&self, names: &Names<'_, '_>) -> Option<()> {
        let names = names.value.bits();
        molt_set_difference_update_attached_body(self.py, self.set.bits(), names);
        (!exception_pending(self.py)).then_some(())
    }

    fn add(&self, name: u64) -> Option<()> {
        unsafe { set_add_in_place(self.py, self.storage, name, HashContext::SetElement) }
            .then_some(())
    }

    /// Whether the set had `name`.
    fn discard(&self, name: u64) -> Option<bool> {
        unsafe { crate::object::ops::set_del_in_place(self.py, self.storage, name) }.ok()
    }

    fn contains(&self, name: u64) -> Option<bool> {
        set_contains(self.py, self.set.bits(), name, SetContainsPolicy::ExactKey).ok()
    }

    fn len(&self) -> usize {
        unsafe { set_len(self.storage) }
    }

    fn names(&self) -> Option<PinnedSequenceSnapshot<'a, 'py>> {
        unsafe { set_snapshot(self.py, self.storage) }
    }
}

/// The `AST` base type.
fn base_type(py: &PyToken<'_>) -> u64 {
    let layout = RuntimeClassLayout {
        semantics: ClassSemanticPolicy::heap(false, true),
        native_module: Some("ast"),
        layout_size: std::mem::size_of::<molt_codegen_abi::InstanceDictTail>() as i64,
        instance_shape: None,
        native_slots: Some(ClassSlotPolicy {
            allows_dict: true,
            allows_weakref: false,
            variable_sized: false,
        }),
    };
    init_cached_runtime_class_configured(
        py,
        &types_state(py).ast_base,
        "AST",
        layout,
        |owner, dict| {
            let variadic = |name, kind, callable| {
                Method::with_signature(
                    name,
                    kind,
                    callable,
                    2,
                    RuntimeMethodSignature::new(NO_RUNTIME_ARGUMENT_NAMES, true, true),
                )
            };
            let minor = runtime_target_minor(py);
            let attribute = |name, callable, arity| {
                Method::fixed(name, Kind::WrapperDescriptor, callable, arity)
            };
            let mut methods = vec![
                variadic(NameId::DunderNew, Kind::Constructor, fn_ref!(ast_new))
                    .with_owner_context(),
                // The type fills its own attribute slots with the generic
                // functions, so its namespace names them.
                attribute(
                    NameId::DunderGetattribute,
                    fn_ref!(molt_object_getattribute),
                    2,
                ),
                attribute(NameId::DunderSetattr, fn_ref!(molt_object_setattr), 3),
                attribute(NameId::DunderDelattr, fn_ref!(molt_object_delattr), 2),
                variadic(
                    NameId::DunderInit,
                    Kind::WrapperDescriptor,
                    fn_ref!(ast_init),
                ),
                Method::fixed(
                    NameId::DunderReduce,
                    Kind::MethodDescriptor,
                    fn_ref!(ast_reduce),
                    1,
                ),
            ];
            if minor >= 14 {
                methods.push(variadic(
                    NameId::DunderReplace,
                    Kind::MethodDescriptor,
                    fn_ref!(ast_replace),
                ));
                methods.push(Method::fixed(
                    NameId::DunderRepr,
                    Kind::WrapperDescriptor,
                    fn_ref!(ast_repr),
                    1,
                ));
            }
            let Some(empty) = object(py, alloc_tuple(py, &[])) else {
                return false;
            };
            declare_abstract(owner);
            configure_runtime_class_methods(py, owner, dict, &methods)
                && [
                    NameId::PrivateFields,
                    NameId::DunderMatchArgs,
                    NameId::PrivateAttributes,
                ]
                .into_iter()
                .all(|name| unsafe {
                    crate::object::ops::dict_set_in_place(py, dict, name.bits(py), empty.bits())
                })
        },
    )
}

/// Calls `type(name, (base,), namespace)` for one row.
fn build_type<'a>(py: &'a PyToken<'_>, node: &Node, base: u64) -> Option<Owned<'a>> {
    let names = |fields: &[Field]| {
        let names = fields
            .iter()
            .map(|field| text(py, field.name))
            .collect::<Option<Vec<_>>>()?;
        object(py, alloc_tuple(py, &bits_of(&names)))
    };
    let fields = names(node.fields)?;
    let module = text(py, "ast")?;
    let doc = text(py, node.doc)?;
    let mut pairs = vec![
        NameId::PrivateFields.bits(py),
        fields.bits(),
        NameId::DunderMatchArgs.bits(py),
        fields.bits(),
        NameId::DunderModule.bits(py),
        module.bits(),
        NameId::DunderDoc.bits(py),
        doc.bits(),
    ];
    let attributes = match node.attributes {
        None => None,
        Some(attributes) => Some(names(attributes)?),
    };
    if let Some(attributes) = &attributes {
        pairs.extend([NameId::PrivateAttributes.bits(py), attributes.bits()]);
    }
    // An optional value defaults to None on the type.
    let defaults = node
        .fields
        .iter()
        .chain(node.attributes.unwrap_or(&[]))
        .filter(|field| matches!(field.quantity, Quantity::Optional))
        .map(|field| text(py, field.name))
        .collect::<Option<Vec<_>>>()?;
    for name in &defaults {
        pairs.extend([name.bits(), none()]);
    }
    let namespace = object(py, alloc_dict_with_pairs(py, &pairs))?;
    let name = text(py, node.name)?;
    let bases = object(py, alloc_tuple(py, &[base]))?;
    owned(
        py,
        molt_type_new_attached_body(
            py,
            builtin_classes(py).type_obj,
            name.bits(),
            bases.bits(),
            namespace.bits(),
            none(),
        ),
    )
}

/// The type that `_field_types` gives for one field.
fn field_type<'a>(py: &'a PyToken<'_>, field: &Field, types: &[u64]) -> Option<Owned<'a>> {
    let builtins = builtin_classes(py);
    let class = match field.kind {
        FieldKind::Str => builtins.str,
        FieldKind::Int => builtins.int,
        FieldKind::Object => builtins.object,
        FieldKind::Node(NodeId(id)) => types[usize::from(id)],
    };
    match field.quantity {
        Quantity::One => Some(Owned::retain(py.core_token(), class)),
        Quantity::Optional => owned(py, union_slot_result(py, class, none())),
        Quantity::Sequence => owned(
            py,
            molt_generic_alias_new_attached_body(py, builtins.list, class),
        ),
    }
}

fn build_types<'a>(py: &'a PyToken<'_>) -> Option<Owned<'a>> {
    let minor = runtime_target_minor(py);
    let base = base_type(py);
    if base == 0 || exception_pending(py) {
        return None;
    }
    let mut by_name = [0; schema::NODE_COUNT];
    let mut order = vec![Owned::retain(py.core_token(), base)];
    for node in schema::release(minor) {
        let parent = node
            .base
            .map_or(base, |NodeId(id)| by_name[usize::from(id)]);
        let class = build_type(py, node, parent)?;
        if node.is_abstract {
            declare_abstract(class.bits());
        }
        by_name[usize::from(node.id.0)] = class.bits();
        order.push(class);
    }
    if minor >= 13 {
        // A field can name a type that a later row declares.
        for node in schema::release(minor).filter(|node| !node.is_abstract) {
            let class = by_name[usize::from(node.id.0)];
            let mut entries = Vec::with_capacity(2 * node.fields.len());
            for field in node.fields {
                entries.push(text(py, field.name)?);
                entries.push(field_type(py, field, &by_name)?);
            }
            let types = object(py, alloc_dict_with_pairs(py, &bits_of(&entries)))?;
            for name in [NameId::PrivateFieldTypes, NameId::DunderAnnotations] {
                set_attribute(py, class, name.bits(py), types.bits())?;
            }
        }
    }
    object(py, alloc_tuple(py, &bits_of(&order)))
}

/// `AST` and then each node type, in the order of the ASDL file. The runtime
/// keeps one tuple.
fn node_types(py: &PyToken<'_>) -> u64 {
    crate::init_atomic_bits(py, &types_state(py).ast_node_types, || {
        build_types(py).map_or(0, Owned::into_bits)
    })
}

/// The type of one node in this release.
fn node_type(py: &PyToken<'_>, id: NodeId) -> Option<u64> {
    let index = schema::release(runtime_target_minor(py)).position(|node| node.id == id)?;
    let types = node_types(py);
    let types = unsafe { pin_tuple(py, obj_from_bits(types).as_ptr()?) }?;
    types.get(index + 1).copied()
}

/// Marks a type that the ASDL file only sums over. Its subclasses are concrete.
fn declare_abstract(class: u64) {
    if let Some(class) = obj_from_bits(class).as_ptr() {
        unsafe { class_declare(class, ClassDeclaration::AbstractSyntaxNode) };
    }
}

fn is_abstract(class: u64) -> bool {
    obj_from_bits(class)
        .as_ptr()
        .is_some_and(|class| unsafe { class_declares(class, ClassDeclaration::AbstractSyntaxNode) })
}

/// The one `Load()` that a missing `ctx` gets.
fn load(py: &PyToken<'_>) -> Option<u64> {
    let bits = crate::init_atomic_bits(py, &types_state(py).ast_load, || {
        node_type(py, schema::LOAD)
            .and_then(|class| owned(py, unsafe { call_callable0(py, class) }))
            .map_or(0, Owned::into_bits)
    });
    (bits != 0 && !exception_pending(py)).then_some(bits)
}

pub(crate) fn molt_ast_node_types_attached_body(py: &PyToken<'_>) -> u64 {
    crate::with_attached_entry_nopanic!(py, py, {
        crate::state::cache::retain_cached_result(py, node_types(py))
    })
}

pub(crate) fn molt_ast_is_abstract_attached_body(_py: &PyToken<'_>, cls: u64) -> u64 {
    MoltObject::from_bool(is_abstract(cls)).bits()
}

// `PyType_GenericNew`: `__init__` reads the arguments.
attached!(ast_new, py, (owner, args, kwargs), {
    NativeArguments::read(py, "__new__", args, kwargs)
        .and_then(|call| call.new_receiver(py, owner))
        .map_or_else(none, |class| molt_object_new_bound_attached_body(py, class))
});

attached!(ast_init, py, (args, kwargs), {
    let _ = init(py, args, kwargs);
    none()
});

fn init(py: &PyToken<'_>, args: u64, kwargs: u64) -> Option<()> {
    let minor = runtime_target_minor(py);
    let call = NativeArguments::read(py, "AST", args, kwargs)?;
    let node = call.receiver(py)?;
    if minor >= 15 && is_abstract(type_of_bits(py, node)) {
        warn(
            py,
            &[
                b"Instantiating abstract AST node class ",
                &qualified_type(py, node),
                b" is deprecated. This will become an error in Python 3.20",
            ],
        )?;
    }
    let fields = Names::of(py, class_of(py, node).bits(), NameId::PrivateFields)?;
    let size = fields.len()?;
    // Python 3.12 does not look for the names that get no value.
    let remaining = if minor >= 13 {
        Some(NameSet::new(py, Some(&fields))?)
    } else {
        None
    };
    let values = call.values();
    if values.len() > size {
        return type_error(
            py,
            &[
                &class_short_name(type_of_bits(py, node)),
                b" constructor takes at most ",
                size.to_string().as_bytes(),
                b" positional argument",
                plural(size),
            ],
        );
    }
    for (index, &value) in values.iter().enumerate() {
        let name = fields.get(index)?;
        set_attribute(py, node, name.bits(), value)?;
        if let Some(remaining) = &remaining {
            remaining.discard(name.bits())?;
        }
    }
    let mut attributes = None;
    for (key, value) in call.keyword_pairs() {
        if fields.contains(key)? {
            let twice = match &remaining {
                Some(remaining) => !remaining.discard(key)?,
                None => fields.index(key)? < values.len(),
            };
            if twice {
                let owner = owner_name(py, minor, node);
                let key = if minor >= 13 {
                    repr_text(py, key)?
                } else {
                    plain(py, key)?
                };
                return type_error(py, &[&owner, b" got multiple values for argument ", &key]);
            }
        } else if minor >= 13 {
            if attributes.is_none() {
                let class = class_of(py, node);
                attributes = Some(Names::of(py, class.bits(), NameId::PrivateAttributes)?);
            }
            if !attributes.as_ref()?.contains(key)? {
                unexpected_keyword(py, minor, node, key)?;
            }
        }
        set_attribute(py, node, key, value)?;
    }
    match remaining {
        Some(remaining) if remaining.len() > 0 => complete(py, minor, node, &fields, &remaining),
        _ => Some(()),
    }
}

fn warn(py: &PyToken<'_>, message: &[&[u8]]) -> Option<()> {
    emit_deprecation_warning(py, message.concat()).then_some(())
}

fn unexpected_keyword(py: &PyToken<'_>, minor: i64, node: u64, key: u64) -> Option<()> {
    // The `repr` can change the type of the node. CPython has its name first.
    let owner = owner_name(py, minor, node);
    let key = repr_text(py, key)?;
    let unexpected = b".__init__ got an unexpected keyword argument ";
    if minor >= 15 {
        return type_error(py, &[&owner, unexpected, &key]);
    }
    warn(
        py,
        &[
            &owner,
            unexpected,
            &key,
            b". Support for arbitrary keyword arguments is deprecated and will be removed in \
              Python 3.15.",
        ],
    )
}

/// Gives each remaining field its default from `_field_types`.
fn complete(
    py: &PyToken<'_>,
    minor: i64,
    node: u64,
    fields: &Names<'_, '_>,
    remaining: &NameSet<'_, '_>,
) -> Option<()> {
    // A user's subclass can lack `_field_types`. Its absent fields stay absent.
    let Some(types) = optional(py, class_of(py, node).bits(), NameId::PrivateFieldTypes)? else {
        return Some(());
    };
    let builtins = builtin_classes(py);
    let expr_context = node_type(py, schema::EXPR_CONTEXT)?;
    let soon = b" This will become an error in Python 3.15.";
    // From 3.15 the absent names go into one error. Older versions warn for each.
    let missing = if minor >= 15 {
        Some(NameSet::new(py, None)?)
    } else {
        None
    };
    for &name in remaining.names()?.iter() {
        let Some(kind) = entry(py, types.bits(), name)? else {
            let absent = b" is missing from ";
            if minor >= 15 {
                let name = repr_text(py, name)?;
                let owner = qualified_type(py, node);
                return type_error(py, &[b"Field ", &name, absent, &owner, b"._field_types"]);
            }
            let owner = type_name(py, node);
            let name = repr_text(py, name)?;
            warn(
                py,
                &[b"Field ", &name, absent, &owner, b"._field_types.", soon],
            )?;
            continue;
        };
        let shape = type_of_bits(py, kind);
        if shape == builtins.union_type {
            // The type already holds the None default.
        } else if shape == builtins.generic_alias {
            let empty = object(py, alloc_list(py, &[]))?;
            set_attribute(py, node, name, empty.bits())?;
        } else if kind == expr_context {
            set_attribute(py, node, name, load(py)?)?;
        } else if let Some(missing) = &missing {
            missing.add(name)?;
        } else {
            warn(
                py,
                &[
                    &type_name(py, node),
                    b".__init__ missing 1 required positional argument: ",
                    &repr_text(py, name)?,
                    b".",
                    soon,
                ],
            )?;
        }
    }
    let Some(missing) = missing.filter(|missing| missing.len() > 0) else {
        return Some(());
    };
    let count = missing.len();
    // The count is of the set, and the list is of `_fields`. A repeated name
    // gets the text that CPython gives it.
    let mut list = Vec::new();
    let mut written = 0;
    for index in 0..fields.len()? {
        let name = fields.get(index)?;
        if !missing.contains(name.bits())? {
            continue;
        }
        list.extend(plain(py, name.bits())?);
        written += 1;
        let separator: &[u8] = if written == count {
            b""
        } else if count == 2 {
            b" and "
        } else if written + 1 == count {
            b", and "
        } else {
            b", "
        };
        list.extend(separator);
    }
    type_error(
        py,
        &[
            &qualified_type(py, node),
            b".__init__ missing ",
            count.to_string().as_bytes(),
            b" required positional argument",
            plural(count),
            b": ",
            &list,
        ],
    )
}

attached!(ast_reduce, py, (node), {
    reduce(py, node).map_or_else(none, Owned::into_bits)
});

fn reduce<'a>(py: &'a PyToken<'_>, node: u64) -> Option<Owned<'a>> {
    let result = |arguments: &[u64], state: Option<&Owned<'_>>| {
        let arguments = object(py, alloc_tuple(py, arguments))?;
        let class = class_of(py, node);
        let mut items = vec![class.bits(), arguments.bits()];
        items.extend(state.map(Owned::bits));
        object(py, alloc_tuple(py, &items))
    };
    let Some(state) = optional(py, node, NameId::DunderDict)? else {
        return result(&[], None);
    };
    // The call gets None for each leading field that is set, and the state
    // then sets the true values. A child in the call would recurse (gh-120108).
    let mut leading = 0;
    if runtime_target_minor(py) >= 13
        && let Some(fields) = Names::optional(py, class_of(py, node).bits(), NameId::PrivateFields)?
    {
        let size = fields.len()?;
        while leading < size && entry(py, state.bits(), fields.get(leading)?.bits())?.is_some() {
            leading += 1;
        }
    }
    result(&vec![none(); leading], Some(&state))
}

attached!(ast_replace, py, (args, kwargs), {
    replace(py, args, kwargs).map_or_else(none, Owned::into_bits)
});

fn replace<'a>(py: &'a PyToken<'_>, args: u64, kwargs: u64) -> Option<Owned<'a>> {
    let call = NativeArguments::read(py, "__replace__", args, kwargs)?;
    let node = call.receiver(py)?;
    if !call.values().is_empty() {
        return type_error(py, &[b"__replace__() takes no positional arguments"]);
    }
    let class = class_of(py, node);
    let fields = Names::optional(py, class.bits(), NameId::PrivateFields)?;
    let attributes = Names::optional(py, class.bits(), NameId::PrivateAttributes)?;
    let state = optional(py, node, NameId::DunderDict)?;
    if runtime_target_minor(py) < 15 {
        let keywords = call.keyword_pairs().map(|(key, _)| key);
        check_replacement(py, node, state.as_ref(), [&fields, &attributes], keywords)?;
    }
    let payload = object(py, alloc_dict_with_pairs(py, &[]))?;
    let target = DictUpdateTarget::Storage(payload.bits());
    if let Some(state) = &state {
        for names in [&fields, &attributes].into_iter().flatten() {
            for index in 0..names.len()? {
                let name = names.get(index)?;
                let Some(value) = entry(py, state.bits(), name.bits())? else {
                    continue;
                };
                // The hash of a name can run code that changes the state.
                let value = Owned::retain(py.core_token(), value);
                if !unsafe { target.insert(py, name.bits(), value.bits()) } {
                    return None;
                }
            }
        }
    }
    if !unsafe { dict_update_apply(py, target, kwargs) } {
        return None;
    }
    owned(py, call_with_kwargs(py, class.bits(), &[], payload.bits()))
}

/// Python 3.14 checks the names itself. Python 3.15 leaves that to `__init__`.
fn check_replacement(
    py: &PyToken<'_>,
    node: u64,
    state: Option<&Owned<'_>>,
    [fields, attributes]: [&Option<Names<'_, '_>>; 2],
    keywords: impl Iterator<Item = u64>,
) -> Option<()> {
    let remaining = NameSet::new(py, fields.as_ref())?;
    if let Some(attributes) = attributes {
        remaining.extend(attributes)?;
    }
    for key in keywords {
        if !remaining.discard(key)? {
            let owner = type_name(py, node);
            let unexpected = b".__replace__ got an unexpected keyword argument ";
            return type_error(py, &[&owner, unexpected, &repr_text(py, key)?, b"."]);
        }
    }
    if let Some(state) = state {
        if let Some(entries) = entries(py, state.bits())? {
            for &[name, _] in entries.as_chunks::<2>().0 {
                remaining.discard(name)?;
            }
        }
        if let Some(attributes) = attributes {
            remaining.discard_all(attributes)?;
        }
    }
    // A field whose type holds None can stay absent.
    if let Some(types) = optional(py, class_of(py, node).bits(), NameId::PrivateFieldTypes)?
        && let Some(entries) = entries(py, types.bits())?
    {
        for &[name, kind] in entries.as_chunks::<2>().0 {
            if type_of_bits(py, kind) == builtin_classes(py).union_type {
                remaining.discard(name)?;
            }
        }
    }
    let mut missing = remaining
        .names()?
        .iter()
        .map(|&name| repr_text(py, name))
        .collect::<Option<Vec<_>>>()?;
    if missing.is_empty() {
        return Some(());
    }
    missing.sort();
    type_error(
        py,
        &[
            &type_name(py, node),
            b".__replace__ missing ",
            missing.len().to_string().as_bytes(),
            b" keyword argument",
            plural(missing.len()),
            b": ",
            &missing.join(&b", "[..]),
            b".",
        ],
    )
}

attached!(ast_repr, py, (node), {
    repr_node(py, node, 3)
        .and_then(|text| object(py, alloc_string(py, &text)))
        .map_or_else(none, Owned::into_bits)
});

fn repr_node(py: &PyToken<'_>, node: u64, depth: usize) -> Option<Vec<u8>> {
    let guard = (depth > 0).then(|| ReprGuard::new(py, obj_from_bits(node).as_ptr().unwrap()));
    if exception_pending(py) {
        return None;
    }
    if !guard.as_ref().is_some_and(ReprGuard::active) {
        return Some([type_name(py, node).as_slice(), b"(...)"].concat());
    }
    let fields = Names::of(py, class_of(py, node).bits(), NameId::PrivateFields)?;
    let size = fields.len()?;
    let mut text = type_name(py, node);
    text.push(b'(');
    for index in 0..size {
        let name = fields.get(index)?;
        let value = owned(
            py,
            crate::molt_get_attr_name_attached_body(py, node, name.bits()),
        )?;
        let builtins = builtin_classes(py);
        let value_text = if is_instance_of(py, value.bits(), builtins.list) {
            repr_children(py, value, depth, *b"[]")?
        } else if is_instance_of(py, value.bits(), builtins.tuple) {
            repr_children(py, value, depth, *b"()")?
        } else {
            repr_value(py, value.bits(), depth)?
        };
        if index > 0 {
            text.extend(b", ");
        }
        let name = owned(py, crate::molt_str_from_obj_attached_body(py, name.bits()))?;
        text.extend(string_obj_bytes(obj_from_bits(name.bits()))?);
        text.push(b'=');
        text.extend(value_text);
    }
    text.push(b')');
    Some(text)
}

fn repr_value(py: &PyToken<'_>, value: u64, depth: usize) -> Option<Vec<u8>> {
    if is_instance_of(py, value, types_state(py).ast_base.load(Ordering::Acquire)) {
        repr_node(py, value, depth - 1)
    } else {
        repr_text(py, value)
    }
}

/// The first and the last item, with an ellipsis between them.
fn repr_children(
    py: &PyToken<'_>,
    value: Owned<'_>,
    depth: usize,
    [open, close]: [u8; 2],
) -> Option<Vec<u8>> {
    let children = Names { py, value };
    let size = children.len()?;
    if size == 0 {
        return repr_text(py, children.value.bits());
    }
    let first = children.get(0)?;
    let last = if size > 1 {
        Some(children.get(size - 1)?)
    } else {
        None
    };
    let mut text = vec![open];
    text.extend(repr_value(py, first.bits(), depth)?);
    if size > 2 {
        text.extend(b", ...");
    }
    if let Some(last) = last {
        text.extend(b", ");
        text.extend(repr_value(py, last.bits(), depth)?);
    }
    text.push(close);
    Some(text)
}

include!("../attached_exports_generated/builtins/ast_nodes.rs");
