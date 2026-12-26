//! The syntax tree node types of CPython's `_ast`.
//!
//! `AST` has the only native methods. Each other type is an ordinary heap type
//! that `type()` builds from one row of the pinned ASDL file, as `make_type`
//! does in Python/Python-ast.c.
use crate::builtins::classes::{class_fully_qualified_name, class_short_name, class_tp_name};
use crate::builtins::collections::attached;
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
use crate::object::class_storage::{
    ClassDeclaration, ClassSlotPolicy, class_declare, class_declares,
};
use crate::object::ops_arith::union_slot_result;
use crate::object::ops_dict::{DictSnapshotKind, dict_snapshot};
use crate::object::ops_format::{ReprGuard, string_obj_bytes};
use crate::object::ops_set::{SetContainsPolicy, set_contains, set_snapshot};
use crate::object::ops_sys::runtime_target_minor;
use crate::object::seq_access::{PinnedSequenceSnapshot, PinnedTuple, pin_tuple};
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

/// The items of a tuple, or of a tuple made from another iterable.
fn items<'a, 'py>(py: &'a PyToken<'py>, value: u64) -> Option<PinnedTuple<'a, 'py>> {
    let ptr = obj_from_bits(value).as_ptr();
    if let Some(ptr) = ptr.filter(|&ptr| unsafe { object_type_id(ptr) } == TYPE_ID_TUPLE) {
        return unsafe { pin_tuple(py, ptr) };
    }
    let copy = owned(py, unsafe { tuple_from_iter_bits(py, value) }?)?;
    unsafe { pin_tuple(py, obj_from_bits(copy.bits()).as_ptr()?) }
}

/// The value of `key` in a dict. An inner None says that it is absent.
fn entry(py: &PyToken<'_>, table: *mut u8, key: u64) -> Option<Option<u64>> {
    unsafe { dict_get_in_place(py, table, key) }.ok()
}

fn equal(py: &PyToken<'_>, left: u64, right: u64) -> Option<bool> {
    if left == right {
        return Some(true);
    }
    let result = owned(py, crate::molt_eq_attached_body(py, left, right))?;
    let equal = is_truthy(py, obj_from_bits(result.bits()));
    (!exception_pending(py)).then_some(equal)
}

/// The position of `name`. An inner None says that it is absent.
fn position(py: &PyToken<'_>, names: &[u64], name: u64) -> Option<Option<usize>> {
    for (index, &candidate) in names.iter().enumerate() {
        if equal(py, candidate, name)? {
            return Some(Some(index));
        }
    }
    Some(None)
}

fn is_instance_of(py: &PyToken<'_>, value: u64, class: u64) -> bool {
    issubclass_bits(type_of_bits(py, value), class)
}

/// The `%T` spelling of the type of `value`.
fn qualified_type(py: &PyToken<'_>, value: u64) -> Vec<u8> {
    class_fully_qualified_name(py, type_of_bits(py, value))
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

/// The storage of a `dict`, a `frozendict` or a subclass of `dict`. An inner
/// None says that `value` is none of them.
fn dict_table(py: &PyToken<'_>, value: u64) -> Option<Option<*mut u8>> {
    let storage = crate::object::ops::dict_read_backing_bits(py, value).ok()?;
    Some(storage.and_then(|bits| obj_from_bits(bits).as_ptr()))
}

/// What `PyDict_GetItemRef` does for an object that is not a dict.
fn not_a_dict<T>(py: &PyToken<'_>) -> Option<T> {
    raise_exception(
        py,
        BuiltinExc::SystemError,
        "bad argument to internal function",
    )
}

/// The names that still need a value. CPython keeps them in a set, which
/// decides their count, their order and which name has no hash.
struct Remaining<'a, 'py> {
    py: &'a PyToken<'py>,
    set: Owned<'a>,
    storage: *mut u8,
}

impl<'a, 'py> Remaining<'a, 'py> {
    fn new(py: &'a PyToken<'py>, names: &[u64]) -> Option<Self> {
        let storage = alloc_set_with_entries(py, names);
        object(py, storage).map(|set| Self { py, set, storage })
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
    let class = type_of_bits(py, node);
    if minor >= 15
        && is_abstract(class)
        && !emit_deprecation_warning(
            py,
            &format!(
                "Instantiating abstract AST node class {} is deprecated. \
                 This will become an error in Python 3.20",
                qualified_type(py, node)
            ),
        )
    {
        return None;
    }
    let fields = attribute(py, class, NameId::PrivateFields)?;
    let fields = items(py, fields.bits())?;
    // Python 3.12 does not look for the names that get no value.
    let remaining = if minor >= 13 {
        Some(Remaining::new(py, &fields)?)
    } else {
        None
    };
    let values = call.values();
    if values.len() > fields.len() {
        return type_error(
            py,
            &[
                &class_short_name(class),
                b" constructor takes at most ",
                fields.len().to_string().as_bytes(),
                b" positional argument",
                plural(fields.len()),
            ],
        );
    }
    for (&name, &value) in fields.iter().zip(values) {
        set_attribute(py, node, name, value)?;
        if let Some(remaining) = &remaining {
            remaining.discard(name)?;
        }
    }
    let mut attributes = None;
    for (key, value) in call.keyword_pairs() {
        if let Some(index) = position(py, &fields, key)? {
            let twice = match &remaining {
                Some(remaining) => !remaining.discard(key)?,
                None => index < values.len(),
            };
            if twice {
                let owner = if minor >= 15 {
                    qualified_type(py, node)
                } else {
                    class_tp_name(py, class)
                };
                let key = if minor >= 13 {
                    repr_text(py, key)?
                } else {
                    plain(py, key)?
                };
                return type_error(py, &[&owner, b" got multiple values for argument ", &key]);
            }
        } else if minor >= 13 {
            if attributes.is_none() {
                let names = attribute(py, class, NameId::PrivateAttributes)?;
                attributes = Some(items(py, names.bits())?);
            }
            if position(py, attributes.as_ref()?, key)?.is_none() {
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
    let key = repr_text(py, key)?;
    let unexpected = b".__init__ got an unexpected keyword argument ";
    if minor >= 15 {
        return type_error(py, &[&qualified_type(py, node), unexpected, &key]);
    }
    warn(
        py,
        &[
            &class_tp_name(py, type_of_bits(py, node)),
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
    fields: &[u64],
    remaining: &Remaining<'_, '_>,
) -> Option<()> {
    let class = type_of_bits(py, node);
    // A user's subclass can lack `_field_types`. Its absent fields stay absent.
    let Some(types) = optional(py, class, NameId::PrivateFieldTypes)? else {
        return Some(());
    };
    let Some(table) = dict_table(py, types.bits())? else {
        return not_a_dict(py);
    };
    let builtins = builtin_classes(py);
    let expr_context = node_type(py, schema::EXPR_CONTEXT)?;
    let in_set_order;
    let names = if minor >= 15 {
        fields
    } else {
        in_set_order = remaining.names()?;
        &in_set_order
    };
    let soon = b" This will become an error in Python 3.15.";
    for &name in names {
        if !remaining.contains(name)? {
            continue;
        }
        let Some(kind) = entry(py, table, name)? else {
            let name = repr_text(py, name)?;
            let absent = b" is missing from ";
            if minor >= 15 {
                let owner = qualified_type(py, node);
                return type_error(py, &[b"Field ", &name, absent, &owner, b"._field_types"]);
            }
            let owner = class_tp_name(py, class);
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
        } else if minor >= 15 {
            continue;
        } else {
            warn(
                py,
                &[
                    &class_tp_name(py, class),
                    b".__init__ missing 1 required positional argument: ",
                    &repr_text(py, name)?,
                    b".",
                    soon,
                ],
            )?;
        }
        remaining.discard(name)?;
    }
    let count = remaining.len();
    if minor < 15 || count == 0 {
        return Some(());
    }
    // The count is of the set, and the list is of `_fields`. A repeated name
    // gets the text that CPython gives it.
    let mut list = Vec::new();
    let mut written = 0;
    for &name in fields {
        if !remaining.contains(name)? {
            continue;
        }
        list.extend(plain(py, name)?);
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
    let class = type_of_bits(py, node);
    let Some(state) = optional(py, node, NameId::DunderDict)? else {
        let empty = object(py, alloc_tuple(py, &[]))?;
        return object(py, alloc_tuple(py, &[class, empty.bits()]));
    };
    // The call gets None for each leading field that is set, and the state
    // then sets the true values. A child in the call would recurse (gh-120108).
    let mut leading = 0;
    if runtime_target_minor(py) >= 13
        && let Some(fields) = optional(py, class, NameId::PrivateFields)?
    {
        let fields = items(py, fields.bits())?;
        let table = dict_table(py, state.bits())?;
        for &name in fields.iter() {
            let Some(table) = table else {
                return not_a_dict(py);
            };
            if entry(py, table, name)?.is_none() {
                break;
            }
            leading += 1;
        }
    }
    let arguments = object(py, alloc_tuple(py, &vec![none(); leading]))?;
    object(
        py,
        alloc_tuple(py, &[class, arguments.bits(), state.bits()]),
    )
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
    let class = type_of_bits(py, node);
    let state = optional(py, node, NameId::DunderDict)?;
    let table = match &state {
        Some(state) => dict_table(py, state.bits())?,
        None => None,
    };
    if runtime_target_minor(py) < 15 {
        check_replacement(py, class, table, call.keyword_pairs().map(|(key, _)| key))?;
    }
    let payload = object(py, alloc_dict_with_pairs(py, &[]))?;
    let target = obj_from_bits(payload.bits()).as_ptr()?;
    let set = |name: u64, value: u64| {
        unsafe { crate::object::ops::dict_set_in_place(py, target, name, value) }.then_some(())
    };
    for names in [NameId::PrivateFields, NameId::PrivateAttributes] {
        let Some(names) = optional(py, class, names)? else {
            continue;
        };
        let names = items(py, names.bits())?;
        for &name in names.iter().filter(|_| state.is_some()) {
            let Some(table) = table else {
                return not_a_dict(py);
            };
            let Some(value) = entry(py, table, name)? else {
                continue;
            };
            // The hash of a name can run code that changes the state.
            let value = Owned::retain(py.core_token(), value);
            set(name, value.bits())?;
        }
    }
    for (key, value) in call.keyword_pairs() {
        set(key, value)?;
    }
    owned(py, call_with_kwargs(py, class, &[], payload.bits()))
}

/// Python 3.14 checks the names itself. Python 3.15 leaves that to `__init__`.
fn check_replacement(
    py: &PyToken<'_>,
    class: u64,
    state: Option<*mut u8>,
    keywords: impl Iterator<Item = u64>,
) -> Option<()> {
    let names = |name: NameId| match optional(py, class, name)? {
        Some(names) => items(py, names.bits()).map(Some),
        None => Some(None),
    };
    let fields = names(NameId::PrivateFields)?;
    let attributes = names(NameId::PrivateAttributes)?;
    let attributes = attributes.as_deref().unwrap_or_default();
    let expected = [fields.as_deref().unwrap_or_default(), attributes].concat();
    let remaining = Remaining::new(py, &expected)?;
    let owner = class_tp_name(py, class);
    for key in keywords {
        if !remaining.discard(key)? {
            let unexpected = b".__replace__ got an unexpected keyword argument ";
            return type_error(py, &[&owner, unexpected, &repr_text(py, key)?, b"."]);
        }
    }
    let entries = |table: *mut u8| unsafe { dict_snapshot(py, table, DictSnapshotKind::Entries) };
    if let Some(state) = state {
        for &[name, _] in entries(state)?.as_chunks::<2>().0 {
            remaining.discard(name)?;
        }
    }
    for &name in attributes {
        remaining.discard(name)?;
    }
    // A field whose type holds None can stay absent.
    if let Some(types) = optional(py, class, NameId::PrivateFieldTypes)?
        && let Some(table) = dict_table(py, types.bits())?
    {
        for &[name, kind] in entries(table)?.as_chunks::<2>().0 {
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
            &owner,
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
    let class = type_of_bits(py, node);
    let mut text = class_tp_name(py, class);
    let guard = (depth > 0).then(|| ReprGuard::new(py, obj_from_bits(node).as_ptr().unwrap()));
    if exception_pending(py) {
        return None;
    }
    if !guard.as_ref().is_some_and(ReprGuard::active) {
        text.extend(b"(...)");
        return Some(text);
    }
    let fields = attribute(py, class, NameId::PrivateFields)?;
    text.push(b'(');
    for (index, &name) in items(py, fields.bits())?.iter().enumerate() {
        let value = owned(py, crate::molt_get_attr_name_attached_body(py, node, name))?;
        let builtins = builtin_classes(py);
        let value_text = if is_instance_of(py, value.bits(), builtins.list) {
            repr_children(py, value.bits(), depth, *b"[]")?
        } else if is_instance_of(py, value.bits(), builtins.tuple) {
            repr_children(py, value.bits(), depth, *b"()")?
        } else {
            repr_value(py, value.bits(), depth)?
        };
        if index > 0 {
            text.extend(b", ");
        }
        text.extend(string_obj_bytes(obj_from_bits(name))?);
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
    values: u64,
    depth: usize,
    [open, close]: [u8; 2],
) -> Option<Vec<u8>> {
    let children = items(py, values)?;
    let (first, last) = match &*children {
        [] => return repr_text(py, values),
        [only] => (*only, None),
        [first, .., last] => (*first, Some(*last)),
    };
    let mut text = vec![open];
    text.extend(repr_value(py, first, depth)?);
    if children.len() > 2 {
        text.extend(b", ...");
    }
    if let Some(last) = last {
        text.extend(b", ");
        text.extend(repr_value(py, last, depth)?);
    }
    text.push(close);
    Some(text)
}

include!("../attached_exports_generated/builtins/ast_nodes.rs");
